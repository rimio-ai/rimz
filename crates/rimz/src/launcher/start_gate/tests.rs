use super::*;
use crate::agents::{FolderTrust, HookInstallOptions, LaunchParams, account::AccountsCache};
use crate::config::MachineConfig;
use crate::harness::run::SupervisedRunRequest;
use crate::harness::workflow_run::{Admit, Room};
use crate::ids::{AgentKind, AgentSessionId, FireId, LoginName, TaskId, WorkflowRunId};
use crate::launcher::execute::{PreparedState, RunCompletion, SupervisedContext};
use crate::launcher::workflow_host::WorkflowRoom;
use crate::launcher::{
    CohortRequest, Interaction, LaunchContext, LaunchOverrides, LayoutLaunch, LayoutRequest,
    Notice, Preparation, RoomEntry, Selection, Starter, prepare_layout, prepare_supervised,
};
use crate::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Default)]
struct RecordingInteraction {
    notices: Vec<String>,
}

impl Interaction for RecordingInteraction {
    fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
        Ok(true)
    }

    fn unmanaged_checkout(&mut self, _: &str, _: &Path) -> anyhow::Result<bool> {
        Ok(true)
    }

    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
        if let Some(line) = notice.line() {
            self.notices.push(line);
        }
        Ok(())
    }
}

fn run_isolated(test_name: &str, env_key: &str, extra_env: &[(&str, &str)]) -> bool {
    if std::env::var_os(env_key).is_some() {
        return true;
    }
    let test_name = test_name.strip_prefix("rimz::").unwrap_or(test_name);
    let home = tempfile::tempdir().unwrap();
    let rimz_dir = home.path().join(".rimz");
    let bin_dir = home.path().join("bin");
    std::fs::create_dir_all(&rimz_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    for tool in ["claude", "codex", "agy", "tmux", "zellij"] {
        let script = bin_dir.join(tool);
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = match std::env::var_os("PATH") {
        Some(existing) => {
            let mut paths = vec![bin_dir];
            paths.extend(std::env::split_paths(&existing));
            std::env::join_paths(paths).unwrap()
        }
        None => bin_dir.into_os_string(),
    };
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", test_name, "--nocapture"])
        .env("HOME", home.path())
        .env("PATH", path)
        .env("XDG_STATE_HOME", home.path().join("xdg-state"))
        .env("XDG_CACHE_HOME", home.path().join("xdg-cache"))
        .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
        .env("CODEX_HOME", home.path().join(".codex"))
        .env("GEMINI_CLI_HOME", home.path().join(".gemini"))
        .env("RIMZ_HOME", &rimz_dir)
        .env("RIMZ_AGENTS_HOME", &rimz_dir)
        .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
        .env("ZELLIJ_SOCKET_DIR", home.path().join("zellij-sockets"))
        .env("TMUX_TMPDIR", home.path().join("tmux"))
        .env(env_key, "1");
    for key in [
        "RIMZ_AGENT_KIND",
        "RIMZ_AGENT_ID",
        "RIMZ_AGENT_NAME",
        "RIMZ_AGENT_PROFILE",
        "RIMZ_AGENT_ROLE",
        "RIMZ_LOOP_FIRE",
        "RIMZ_LOOP_TASK",
        "RIMZ_LOOP_BOOKED_BY",
        "RIMZ_LOOP_ON",
        "RIMZ_WORKFLOW_RUN",
        "RIMZ_ZELLIJ_BIN",
        "ZELLIJ",
        "ZELLIJ_PANE_ID",
        "ZELLIJ_SESSION_NAME",
        "ZELLIJ_SESSION_ID",
        "TMUX",
        "TMUX_PANE",
        "RIMZ_ROOM_ROOT",
    ] {
        cmd.env_remove(key);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let output = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated test {test_name} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    false
}

fn init_repo(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=RimZ Test",
            "-c",
            "user.email=rimz@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

struct TestRoom {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    workspace: crate::ResolvedWorkspace,
    store: crate::Store,
    rimz_home: PathBuf,
}

impl TestRoom {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let workspace = crate::workspace::WorkspaceResolver::resolve(&repo, None).unwrap();
        let state = crate::StatePaths::for_project_root(&repo).unwrap();
        std::fs::create_dir_all(&state.root).unwrap();
        crate::workspace::record::write(
            &state,
            &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
        )
        .unwrap();
        let runtime = crate::RuntimePaths::for_state(&state).unwrap();
        let store = crate::Store::open(state, runtime).unwrap();
        let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
        Self {
            _dir: dir,
            repo,
            workspace,
            store,
            rimz_home,
        }
    }

    fn write_config(&self, config_toml: &str) -> Arc<MachineConfig> {
        std::fs::write(self.rimz_home.join("config.toml"), config_toml).unwrap();
        Arc::new(MachineConfig::load().expect("test config must parse cleanly"))
    }

    fn setup_provider(&self, kind: &str, account: &str, machine: &MachineConfig) {
        let adapter = crate::agents::find_definition(kind).unwrap();
        let login = crate::agents::session_login(
            &AgentKind::new_unchecked(kind),
            Some(&account.parse::<LoginName>().unwrap()),
            &machine.accounts,
        )
        .unwrap();
        let env = login.env(&crate::agents::ambient_env());
        adapter
            .install_hooks(&env, HookInstallOptions::default())
            .unwrap();
        if let Some(FolderTrust::Undecided(gap)) =
            adapter.folder_trust(&self.repo, Some(&self.repo), &env)
        {
            crate::agents::grant_folder_trust(&gap).unwrap();
        }
    }

    fn write_script(&self, name: &str, body: &str) -> PathBuf {
        let path = self._dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn trust_dir(&self, kind: &str, account: &str, machine: &MachineConfig, dir: &Path) {
        let adapter = crate::agents::find_definition(kind).unwrap();
        let login = crate::agents::session_login(
            &AgentKind::new_unchecked(kind),
            Some(&account.parse::<LoginName>().unwrap()),
            &machine.accounts,
        )
        .unwrap();
        let env = login.env(&crate::agents::ambient_env());
        if let Some(FolderTrust::Undecided(gap)) = adapter.folder_trust(dir, Some(dir), &env) {
            crate::agents::grant_folder_trust(&gap).unwrap();
        }
    }

    fn install_tmux_shim(&self) {
        let bin_tmux = PathBuf::from(std::env::var_os("HOME").unwrap()).join("bin/tmux");
        let session = &self.workspace.session_name;
        let script = format!(
            "#!/bin/sh\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 -L|-S|-f) shift 2 ;;\n\
                 -u|-2|-8|-C|-CC|-l|-N|-v) shift ;;\n\
                 *) break ;;\n\
               esac\n\
             done\n\
             case \"$1\" in\n\
               -V) printf 'tmux 3.4\\n' ;;\n\
               list-sessions) printf '{session}\\n' ;;\n\
               has-session) exit 0 ;;\n\
               new-window) printf '@23 %%24\\n' ;;\n\
               split-window) printf '%%25\\n' ;;\n\
               list-panes) printf '%%24\\n' ;;\n\
               display-message)\n\
                 case \"$*\" in\n\
                   *'#{{window_width}}'*) printf '120\\n' ;;\n\
                   *'#{{version}}'*) printf '3.4\\n' ;;\n\
                   *'#{{session_name}} #{{window_id}}'*) printf '{session} @23\\n' ;;\n\
                   *'#{{window_id}}'*) printf '@23\\n' ;;\n\
                   *) printf 'ok\\n' ;;\n\
                 esac ;;\n\
               *) exit 0 ;;\n\
             esac\n"
        );
        std::fs::write(&bin_tmux, script).unwrap();
        std::fs::set_permissions(&bin_tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn seed_agent(
        &self,
        kind: &str,
        id: &str,
        name: &str,
        login: LaunchLogin,
        launch: LaunchParams,
    ) {
        self.seed_agent_at(kind, id, name, login, launch, &self.repo);
    }

    fn seed_agent_at(
        &self,
        kind: &str,
        id: &str,
        name: &str,
        login: LaunchLogin,
        mut launch: LaunchParams,
        cwd: &Path,
    ) {
        if let LaunchLogin::Pinned(account) = &login
            && !account.is_default()
        {
            launch.login = Some(account.clone());
        }
        let batch = self
            .store
            .begin_agent_launch_batch(
                &[AgentLaunchRequest {
                    kind: AgentKind::new_unchecked(kind),
                    login,
                    agent_id: AgentSessionId::from(id),
                    name: AgentLaunchName::Explicit(name.to_owned()),
                    launch,
                    run_id: None,
                    prompt: None,
                }],
                AgentLaunchScope {
                    session_name: self.workspace.session_name.clone(),
                    cwd: cwd.to_path_buf(),
                    branch: Some("main".to_owned()),
                    description: None,
                },
            )
            .unwrap();
        let _ = batch;
    }

    fn adopt_launch(&self, kind: &str, launch_id: &AgentSessionId, session_id: &str, cwd: &Path) {
        let mut obs = crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from(session_id)),
            crate::agents::LifecycleSignal::Registered,
        );
        let pid = std::process::id();
        obs.launch_id = Some(launch_id.clone());
        obs.agent_pid = Some(pid);
        obs.agent_process_start = crate::proc::process_start_token(pid);
        obs.pane_id = Some(crate::PaneId::from_parts(crate::ids::MuxName::Tmux, "%24"));
        obs.worktree_path = Some(cwd.to_string_lossy().into_owned());
        self.store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: &self.workspace.session_name,
                agent_kind: AgentKind::new_unchecked(kind),
                event_name: "SessionStart",
                observation: &obs,
                spawned_subagents: &[],
            })
            .unwrap();
    }

    fn layout_request(&self, machine: Arc<MachineConfig>, launch: LayoutLaunch) -> LayoutRequest {
        LayoutRequest {
            context: LaunchContext {
                workspace: self.workspace.clone(),
                store: self.store.clone(),
                machine,
                mux: Some(crate::ids::MuxName::Tmux),
                root: Some(self.repo.clone()),
                channel: None,
            },
            launch,
            cwd: None,
            allow_in_place: false,
            entry: RoomEntry::Live,
            starter: Starter::Human,
            automation: None,
            leader_run: None,
            embedded_workflow: None,
            account_amendments: Vec::new(),
        }
    }

    fn supervised_context(&self, machine: Arc<MachineConfig>) -> SupervisedContext {
        SupervisedContext {
            root: Some(self.repo.clone()),
            worktree_existing_command: None,
            machine,
            mux: Some(crate::ids::MuxName::Tmux),
            recovery: crate::room::AttendedRecovery::RequireExplicitReset,
            completion: RunCompletion::Detached,
        }
    }
}

fn queue_tickets() -> Vec<PathBuf> {
    let dir = crate::disk::paths::loop_throttle_queue_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !name.starts_with('.'))
        })
        .collect()
}

fn write_live_admitted_ticket(workspace_root: &Path) -> PathBuf {
    let dir = crate::disk::paths::loop_throttle_queue_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let now = crate::utils::time::unix_now_ms();
    let path = crate::disk::paths::loop_throttle_ticket_in(&dir, now);
    let pid = std::process::id();
    let start = crate::proc::process_start_token(pid);
    let ticket = serde_json::json!({
        "owner": { "pid": pid, "start": start },
        "task": "blocker",
        "root": workspace_root,
        "checkout": workspace_root,
        "enqueued_ms": now,
        "machine_gated": true,
        "agents": 1,
        "kinds": ["claude"],
        "state": "admitted",
    });
    std::fs::write(&path, serde_json::to_vec(&ticket).unwrap()).unwrap();
    path
}

fn mark_accounts_logged_out(runtime: &crate::RuntimePaths, keys: &[&str]) {
    let mut logins = BTreeMap::new();
    for key in keys {
        logins.insert(
            key.parse().unwrap(),
            crate::agents::account::ProviderRecord {
                consecutive_failures: 0,
                version_probed_at_ms: None,
                inputs_stamp: None,
                profile: None,
                probe_error: None,
                login: Some(crate::agents::account::RecordedLogin::LoggedOut),
                probed_at_ms: crate::utils::time::unix_now_ms(),
                ok: true,
                account: None,
                login_at_ms: None,
                stamps: Default::default(),
                live_credentials: Default::default(),
            },
        );
    }
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &AccountsCache { logins },
    )
    .unwrap();
}

#[test]
fn classify_start_covers_automated_signals_and_typed_fallback() {
    assert_eq!(
        classify_start(Starter::Workflow, false, false, false),
        StartClass::WorkflowStep
    );
    assert_eq!(
        classify_start(Starter::Workflow, true, true, true),
        StartClass::WorkflowStep
    );
    assert_eq!(
        classify_start(Starter::Agent, false, false, false),
        StartClass::Automated
    );
    assert_eq!(
        classify_start(Starter::Human, true, false, false),
        StartClass::Automated
    );
    assert_eq!(
        classify_start(Starter::Human, false, true, false),
        StartClass::Automated
    );
    assert_eq!(
        classify_start(Starter::Human, false, false, true),
        StartClass::Automated
    );
    assert_eq!(
        classify_start(Starter::Human, false, false, false),
        StartClass::Typed
    );
}

#[test]
fn agent_started_and_loop_fired_launches_take_a_turn_and_pass_task_fire() {
    let name = concat!(
        module_path!(),
        "::agent_started_and_loop_fired_launches_take_a_turn_and_pass_task_fire"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_AUTOMATED", &[]) {
        return;
    }

    let room = TestRoom::new();
    let log = room._dir.path().join("hook.log");
    let hook = room.write_script(
        "record-env.sh",
        &format!(
            "printf 'origin=%s kind=%s account=%s agents=%s task=%s fire=%s\\n' \
             \"$RIMZ_START_ORIGIN\" \"$RIMZ_START_KIND\" \"$RIMZ_START_ACCOUNT\" \
             \"$RIMZ_START_AGENTS\" \"$RIMZ_START_TASK\" \"$RIMZ_LOOP_FIRE\" >> {}",
            log.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let fire = FireId::new(&TaskId::new());
    let mut interaction = RecordingInteraction::default();
    let prepared = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                loop_task: Some("nightly".into()),
                loop_fire: Some(fire.clone()),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap();
    assert_eq!(
        queue_tickets().len(),
        1,
        "loop-fired layout launch must hold an admitted ticket until reported or dropped"
    );
    drop(prepared);
    assert!(
        queue_tickets().is_empty(),
        "dropping an unreported prepared launch must release its ticket"
    );

    let mut sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.loop_task = Some("nightly".into());
    sup_req.loop_fire = Some(fire.clone());
    let prepared_sup = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut interaction,
    )
    .unwrap();
    assert_eq!(
        queue_tickets().len(),
        1,
        "loop-fired supervised launch must hold an admitted ticket"
    );
    let Preparation::Prepared(prepared_sup) = prepared_sup else {
        panic!("expected prepared supervised launch");
    };
    let PreparedState::Ready(fresh) = prepared_sup.state else {
        panic!("expected ready supervised launch");
    };
    assert!(
        fresh.throttle_turn.is_some(),
        "supervised launch must carry its granted throttle turn into FreshLaunch"
    );
    drop(fresh);
    drop(prepared_sup.leader_run);
    assert!(queue_tickets().is_empty());

    let logged = std::fs::read_to_string(&log).unwrap();
    let expected =
        format!("origin=automated kind=claude account=default agents=1 task=nightly fire={fire}");
    assert_eq!(
        logged.lines().collect::<Vec<_>>(),
        vec![expected.as_str(), expected.as_str()],
        "check hook must receive automated origin, task, and fire: {logged}"
    );
}

#[test]
fn agent_caller_takes_a_turn_inherits_caller_loop_task_fire_and_respects_automation_cap() {
    let name = concat!(
        module_path!(),
        "::agent_caller_takes_a_turn_inherits_caller_loop_task_fire_and_respects_automation_cap"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_CALLER",
        &[("RIMZ_AGENT_KIND", "claude"), ("RIMZ_AGENT_ID", "caller-1")],
    ) {
        return;
    }

    let room = TestRoom::new();
    let log = room._dir.path().join("hook.log");
    let hook = room.write_script(
        "record-env.sh",
        &format!(
            "printf 'origin=%s task=%s fire=%s\\n' \
             \"$RIMZ_START_ORIGIN\" \"$RIMZ_START_TASK\" \"$RIMZ_LOOP_FIRE\" >> {}",
            log.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nmax-parallel-automation = 1\nwait-timeout = \"1s\"\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let fire = FireId::new(&TaskId::new());
    room.seed_agent(
        "claude",
        "caller-1",
        "caller",
        LaunchLogin::RoomDefault,
        LaunchParams {
            loop_task: Some("sweep".to_owned()),
            loop_fire: Some(fire.clone()),
            ..Default::default()
        },
    );
    room.seed_agent(
        "claude",
        "auto-1",
        "auto",
        LaunchLogin::RoomDefault,
        LaunchParams {
            automation: Some(crate::agents::Automation::Loop),
            ..Default::default()
        },
    );

    let mut interaction = RecordingInteraction::default();
    let prepared = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap();
    assert_eq!(queue_tickets().len(), 1);
    drop(prepared);
    assert!(queue_tickets().is_empty());

    let sub_req = SupervisedRunRequest::subagent("claude".into(), "check".into());
    let prepared_sub = prepare_supervised(
        &sub_req,
        room.supervised_context(machine.clone()),
        None,
        &mut interaction,
    )
    .unwrap();
    assert_eq!(queue_tickets().len(), 1);
    drop(prepared_sub);

    let logged = std::fs::read_to_string(&log).unwrap();
    let expected = format!("origin=automated task=sweep fire={fire}");
    assert_eq!(
        logged.lines().collect::<Vec<_>>(),
        vec![expected.as_str(), expected.as_str()],
        "agent-started launches must pass automated origin and caller's loop task/fire: {logged}"
    );

    let loop_fire = FireId::new(&TaskId::new());
    let held_err = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                loop_task: Some("nightly".into()),
                loop_fire: Some(loop_fire.clone()),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("loop-fired layout launch must be held when max-parallel-automation is full");
    assert!(
        format!("{held_err:#}").contains("automated agents open"),
        "expected automation_cap hold for loop-fired layout launch: {held_err:#}"
    );

    let oversized_err = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                spec: Some("claude,claude".into()),
                loop_task: Some("nightly".into()),
                loop_fire: Some(loop_fire.clone()),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("2-seat loop-fired layout launch must fail Oversized against max-parallel-automation");
    assert!(
        format!("{oversized_err:#}").contains("max-parallel-automation"),
        "expected Oversized naming max-parallel-automation: {oversized_err:#}"
    );

    let machine_roomy = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nmax-parallel-automation = 2\nwait-timeout = \"1s\"\n",
        hook.display().to_string()
    ));
    let Preparation::Prepared(prepared_loop) = prepare_layout(
        room.layout_request(
            machine_roomy,
            LayoutLaunch {
                spec: Some("claude".into()),
                loop_task: Some("nightly".into()),
                loop_fire: Some(loop_fire),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap() else {
        panic!("expected prepared loop-fired layout");
    };
    let PreparedState::Layout(loop_layout) = prepared_loop.state else {
        panic!("expected layout state");
    };
    assert_eq!(
        loop_layout
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .automation,
        Some(crate::agents::Automation::Loop),
        "loop-fired layout cell must carry Automation::Loop"
    );
    drop(loop_layout);
    assert!(queue_tickets().is_empty());
}

#[test]
fn typed_launch_never_waits_ignores_75_and_fails_on_check_error() {
    let name = concat!(
        module_path!(),
        "::typed_launch_never_waits_ignores_75_and_fails_on_check_error"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_TYPED", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine_plain =
        room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine_plain);

    let blocker = write_live_admitted_ticket(&room.repo);

    let mut interaction = RecordingInteraction::default();
    let _ = prepare_layout(
        room.layout_request(
            machine_plain.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap();
    let sub_req = SupervisedRunRequest::subagent("claude".into(), "work".into());
    let _ = prepare_supervised(
        &sub_req,
        room.supervised_context(machine_plain),
        None,
        &mut interaction,
    )
    .unwrap();
    assert_eq!(
        queue_tickets(),
        vec![blocker.clone()],
        "typed launches must take no ticket"
    );

    let typed_log = room.repo.join("typed-75.log");
    let check_75 = room.write_script(
        "check-75.sh",
        &format!(
            "echo \"origin=$RIMZ_START_ORIGIN\" >> {}\nexit 75",
            typed_log.display()
        ),
    );
    let machine_75 = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n",
        check_75.display().to_string()
    ));
    let mut layout_notices = RecordingInteraction::default();
    let _ = prepare_layout(
        room.layout_request(
            machine_75.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut layout_notices,
    )
    .unwrap();
    assert!(
        layout_notices
            .notices
            .iter()
            .any(|line| line.contains("no capacity (your check)")
                && line.contains("launching anyway")),
        "typed exit-75 layout launch must emit a notice: {:?}",
        layout_notices.notices
    );

    let mut sup_notices = RecordingInteraction::default();
    let _ = prepare_supervised(
        &sub_req,
        room.supervised_context(machine_75),
        None,
        &mut sup_notices,
    )
    .unwrap();
    assert!(
        sup_notices
            .notices
            .iter()
            .any(|line| line.contains("no capacity (your check)")
                && line.contains("launching anyway")),
        "typed exit-75 supervised launch must emit a notice: {:?}",
        sup_notices.notices
    );
    assert_eq!(
        std::fs::read_to_string(&typed_log)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["origin=typed", "origin=typed"]
    );
    assert_eq!(queue_tickets(), vec![blocker]);

    let check_fail = room.write_script("check-fail.sh", "echo broken >&2\nexit 1");
    let machine_fail = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n",
        check_fail.display().to_string()
    ));
    let err_layout = prepare_layout(
        room.layout_request(
            machine_fail.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("failing check must refuse typed layout launch");
    assert!(
        format!("{err_layout:#}").contains("[throttle] check"),
        "unexpected layout check error: {err_layout:#}"
    );

    let err_sup = prepare_supervised(
        &sub_req,
        room.supervised_context(machine_fail),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("failing check must refuse typed supervised launch");
    assert!(
        format!("{err_sup:#}").contains("[throttle] check"),
        "unexpected supervised check error: {err_sup:#}"
    );
}

#[test]
fn held_automated_launch_times_out_naming_hold_before_side_effects() {
    let name = concat!(
        module_path!(),
        "::held_automated_launch_times_out_naming_hold_before_side_effects"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_TIMEOUT", &[]) {
        return;
    }

    let room = TestRoom::new();
    let hold_script = room.write_script("hold.sh", "echo 'window low' >&2\nexit 75");
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nwait-timeout = \"1s\"\n",
        hold_script.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let fire = FireId::new(&TaskId::new());
    let mut layout_interaction = RecordingInteraction::default();
    let err_layout = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                cohort: CohortRequest {
                    worktree: Some("wt-should-not-exist".into()),
                    ..Default::default()
                },
                loop_task: Some("nightly".into()),
                loop_fire: Some(fire.clone()),
                ..Default::default()
            },
        ),
        &mut layout_interaction,
    )
    .err()
    .expect("held automated layout launch must fail at wait-timeout");
    let msg = format!("{err_layout:#}");
    assert!(
        msg.contains("start held for") && msg.contains("no capacity (your check)"),
        "timeout error must name the hold: {msg}"
    );
    assert!(
        layout_interaction
            .notices
            .iter()
            .any(|line| line.contains("no capacity (your check)")),
        "hold change must be reported through Interaction: {:?}",
        layout_interaction.notices
    );

    let mut sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.worktree = Some("wt-sup-should-not-exist".into());
    sup_req.loop_task = Some("nightly".into());
    sup_req.loop_fire = Some(fire);
    let mut sup_interaction = RecordingInteraction::default();
    let err_sup = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut sup_interaction,
    )
    .err()
    .expect("held automated supervised launch must fail at wait-timeout");
    let sup_msg = format!("{err_sup:#}");
    assert!(
        sup_msg.contains("start held for") && sup_msg.contains("no capacity (your check)"),
        "supervised timeout error must name the hold: {sup_msg}"
    );
    assert!(
        sup_interaction
            .notices
            .iter()
            .any(|line| line.contains("no capacity (your check)")),
        "supervised hold change must be reported through Interaction: {:?}",
        sup_interaction.notices
    );

    for wt in ["wt-should-not-exist", "wt-sup-should-not-exist"] {
        let path =
            crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, wt).unwrap();
        assert!(!path.exists(), "worktree {wt} must not exist before gate");
    }
    assert!(
        room.store.snapshot_cached().unwrap().agents.is_empty(),
        "no store row may be appended when gate times out"
    );
    assert!(
        queue_tickets().is_empty(),
        "timed-out wait leaves no ticket"
    );
}

#[test]
fn check_amendment_moves_single_kind_layout_supervised_and_workflow_onto_answered_account() {
    let name = concat!(
        module_path!(),
        "::check_amendment_moves_single_kind_layout_supervised_and_workflow_onto_answered_account"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_AMEND_SINGLE", &[]) {
        return;
    }

    let room = TestRoom::new();
    let work_home = room._dir.path().join("claude-work");
    let personal_home = room._dir.path().join("claude-personal");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(&personal_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/worker.md"),
        "---\ndescription: Worker\ntier: senior\n---\nWork.\n",
    )
    .unwrap();
    let count_file = room._dir.path().join("hook-count");
    let hook = room.write_script(
        "amend.sh",
        &format!(
            "echo hit >> {}\n\
             if [ \"$RIMZ_START_ACCOUNT\" = \"personal\" ]; then\n\
               echo account=default\n\
             else\n\
               echo account=work\n\
             fi",
            count_file.display()
        ),
    );
    let config_toml = format!(
        "[throttle]\ncheck = {:?}\n\n\
         [tiers]\nrouting = \"fallback\"\n\n\
         [accounts.claude.work]\nhome = {:?}\n\n\
         [accounts.claude.personal]\nhome = {:?}\n",
        hook.display().to_string(),
        work_home.display().to_string(),
        personal_home.display().to_string()
    );
    let machine = room.write_config(&config_toml);
    room.setup_provider("claude", "work", &machine);
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    mark_accounts_logged_out(room.store.runtime_paths(), &["claude@default"]);

    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("worker".into()),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap() else {
        panic!("expected prepared layout");
    };
    let PreparedState::Layout(layout) = prepared.state else {
        panic!("expected layout state");
    };
    let cell = layout.layout.agent_cells().next().unwrap();
    assert_eq!(
        cell.kind.as_str(),
        "claude",
        "amended launch must keep first-pick provider without availability fallback"
    );
    assert_eq!(
        cell.launch.login.as_ref().map(LoginName::as_str),
        Some("work")
    );
    assert_eq!(
        layout.preflighted_logins,
        vec!["work".parse::<LoginName>().unwrap()]
    );

    let Preparation::Prepared(prepared_override) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("worker".into()),
                overrides: LaunchOverrides {
                    login: Some("personal".parse().unwrap()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap() else {
        panic!("expected prepared layout");
    };
    let PreparedState::Layout(layout_override) = prepared_override.state else {
        panic!("expected layout state");
    };
    let cell_override = layout_override.layout.agent_cells().next().unwrap();
    assert_eq!(cell_override.kind.as_str(), "claude");
    assert_eq!(
        cell_override.launch.login.as_ref().map(LoginName::as_str),
        Some("default")
    );
    assert_eq!(
        layout_override.preflighted_logins,
        vec![LoginName::default()]
    );

    let sup_req = SupervisedRunRequest::new(
        "worker".into(),
        "do work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    let Preparation::Prepared(prepared_sup) = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut interaction,
    )
    .unwrap() else {
        panic!("expected prepared supervised launch");
    };
    let PreparedState::Ready(fresh_sup) = prepared_sup.state else {
        panic!("expected ready supervised launch");
    };
    let sup_cell = fresh_sup.layout.agent_cells().next().unwrap();
    assert_eq!(
        sup_cell.kind.as_str(),
        "claude",
        "amended supervised launch must keep first-pick provider without availability fallback"
    );
    assert_eq!(
        sup_cell.launch.login.as_ref().map(LoginName::as_str),
        Some("work")
    );
    assert_eq!(fresh_sup.logins, vec!["work".parse::<LoginName>().unwrap()]);

    let _ = std::fs::remove_file(&count_file);
    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);
    let step_obj = serde_json::json!({ "profile": "worker", "prompt": "step work" });
    assert_eq!(
        wf_room.admit(
            crate::harness::block::BlockName::Agent,
            &step_obj,
            &room.repo,
            false,
            None,
        ),
        Admit::Go
    );
    let hits_after_admit = std::fs::read_to_string(&count_file)
        .unwrap()
        .lines()
        .count();
    assert_eq!(
        hits_after_admit, 1,
        "WorkflowRoom::admit must run check once"
    );
    assert_eq!(queue_tickets().len(), 1);
    let pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 1,
        attempt: 1,
    };
    let open_req = wf_room
        .build_open_request_for_test(
            crate::harness::block::BlockName::Agent,
            &step_obj,
            &room.repo,
            &pin,
            None,
        )
        .unwrap();
    let Preparation::Prepared(wf_prepared) =
        prepare_layout(open_req, &mut RecordingInteraction::default()).unwrap()
    else {
        panic!("expected prepared workflow step launch");
    };
    let hits_after_open = std::fs::read_to_string(&count_file)
        .unwrap()
        .lines()
        .count();
    assert_eq!(
        hits_after_open, 1,
        "Starter::Workflow must not invoke [throttle] check a second time in the kernel"
    );
    let PreparedState::Ready(wf_fresh) = wf_prepared.state else {
        panic!("expected ready workflow agent step launch");
    };
    let wf_cell = wf_fresh.layout.agent_cells().next().unwrap();
    assert_eq!(
        wf_cell.kind.as_str(),
        "claude",
        "amended workflow step must keep first-pick provider without availability fallback"
    );
    assert_eq!(
        wf_cell.launch.login.as_ref().map(LoginName::as_str),
        Some("work")
    );
    assert_eq!(wf_fresh.logins, vec!["work".parse::<LoginName>().unwrap()]);
    assert!(
        wf_fresh.throttle_turn.is_some(),
        "workflow step must keep its admitted throttle turn"
    );
    drop(wf_fresh);
    drop(wf_prepared.leader_run);
    drop(wf_room);
    assert!(queue_tickets().is_empty());
}

#[test]
fn check_amendment_moves_one_group_of_two_kind_team_and_typed_account_still_refuses() {
    let name = concat!(
        module_path!(),
        "::check_amendment_moves_one_group_of_two_kind_team_and_typed_account_still_refuses"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_AMEND_TEAM", &[]) {
        return;
    }

    let room = TestRoom::new();
    let work_home = room._dir.path().join("claude-work");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead.md"),
        "---\ndescription: Lead\ntier: senior\n---\nLead.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/builder.md"),
        "---\ndescription: Builder\ntier: junior\n---\nBuild.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo.md"),
        "---\ndescription: Two-kind team\nstages: [Build]\nroles:\n  - profile: lead\n    role: lead\n    owns: [Build]\n  - profile: builder\n    role: builder\nleader: lead\nlayout: lead,builder\n---\nDuo.\n",
    )
    .unwrap();

    let count_file = room._dir.path().join("team-hook-count");
    let hook = room.write_script(
        "team-amend.sh",
        &format!(
            "echo \"$RIMZ_START_KIND\" >> {}\n\
             if [ \"$RIMZ_START_KIND\" = \"claude\" ]; then\n\
               echo account=work\n\
             fi",
            count_file.display()
        ),
    );
    let config_toml = format!(
        "[throttle]\ncheck = {:?}\n\n\
         [tiers]\nrouting = \"fallback\"\nsenior = [\"opus\", \"astra\"]\njunior = [\"sol\", \"neon\"]\n\n\
         [accounts.claude.work]\nhome = {:?}\n",
        hook.display().to_string(),
        work_home.display().to_string()
    );
    let machine = room.write_config(&config_toml);
    room.setup_provider("claude", "work", &machine);
    room.setup_provider("antigravity", "default", &machine);
    mark_accounts_logged_out(
        room.store.runtime_paths(),
        &["claude@default", "codex@default"],
    );

    let err = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("duo".into()),
                overrides: LaunchOverrides {
                    login: Some("work".parse().unwrap()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("typed --account on a multi-provider team must refuse");
    assert!(
        format!("{err:#}").contains("--account names one provider's account"),
        "unexpected error: {err:#}"
    );
    assert!(
        !count_file.exists(),
        "refused multi-provider --account must fail before running [throttle] check"
    );

    let mut team_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("duo".into()),
                ..Default::default()
            },
        ),
        &mut team_interaction,
    )
    .unwrap() else {
        panic!("expected prepared team layout");
    };
    let PreparedState::Layout(layout) = prepared.state else {
        panic!("expected layout state");
    };
    let cells: Vec<_> = layout.layout.agent_cells().collect();
    assert_eq!(cells.len(), 2);
    assert_eq!(
        cells[0].kind.as_str(),
        "claude",
        "amended claude group must stay on claude with no availability fallback"
    );
    assert_eq!(
        cells[0].launch.login.as_ref().map(LoginName::as_str),
        Some("work")
    );
    assert_eq!(
        cells[0].launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp {
            from: Some(LoginName::default()),
        })
    );
    assert_eq!(
        cells[1].kind.as_str(),
        "antigravity",
        "unamended codex group must route with normal availability fallback to antigravity"
    );
    assert_eq!(cells[1].launch.login, None);
    assert_eq!(cells[1].launch.account_amendment, None);
    assert_eq!(
        layout.preflighted_logins,
        vec!["work".parse::<LoginName>().unwrap(), LoginName::default()]
    );
    let amendment_notices: Vec<_> = team_interaction
        .notices
        .iter()
        .filter(|line| line.contains("start check moved"))
        .collect();
    assert_eq!(
        amendment_notices,
        vec![&"rimz: start check moved claude account default → work".to_owned()],
        "all notices: {:?}",
        team_interaction.notices
    );
}

#[test]
fn non_fresh_command_only_and_workflow_shell_launches_follow_gate_rules() {
    let name = concat!(
        module_path!(),
        "::non_fresh_command_only_and_workflow_shell_launches_follow_gate_rules"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_BOUNDARIES", &[]) {
        return;
    }

    let room = TestRoom::new();
    let count_file = room._dir.path().join("boundary-count");
    let failing_hook = room.write_script(
        "fail.sh",
        &format!("echo hit >> {}\nexit 1", count_file.display()),
    );
    let machine_fail = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nwait-timeout = \"1s\"\n",
        failing_hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine_fail);

    for selection in [Selection::Picker, Selection::Cohort] {
        let _ = prepare_layout(
            room.layout_request(
                machine_fail.clone(),
                LayoutLaunch {
                    spec: Some("claude".into()),
                    selection,
                    ..Default::default()
                },
            ),
            &mut RecordingInteraction::default(),
        )
        .unwrap();
    }
    assert!(
        !count_file.exists(),
        "Selection::Picker and Selection::Cohort must not invoke the start gate"
    );

    let blocker = write_live_admitted_ticket(&room.repo);
    let machine_cmd = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n",
        failing_hook.display().to_string()
    ));
    let _ = prepare_layout(
        room.layout_request(
            machine_cmd,
            LayoutLaunch {
                spec: Some("term".into()),
                loop_fire: Some(FireId::new(&TaskId::new())),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap();
    assert!(
        !count_file.exists(),
        "command-only layout must not call [throttle] check"
    );
    assert_eq!(queue_tickets(), vec![blocker]);
}

#[test]
fn workflow_shell_step_command_is_automated_and_takes_a_turn() {
    let name = concat!(
        module_path!(),
        "::workflow_shell_step_command_is_automated_and_takes_a_turn"
    );
    let wf_id = "wf_0190b8172c0070008000000000000077";
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_WF_SHELL",
        &[("RIMZ_WORKFLOW_RUN", wf_id)],
    ) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("");
    room.setup_provider("claude", "default", &machine);

    let run_id = WorkflowRunId::parse(wf_id).unwrap();
    let paths = room.store.paths().workflow_run(&run_id);
    std::fs::create_dir_all(&paths.home).unwrap();
    let record = crate::store::workflow_run::Record::sample(run_id, &room.repo);
    std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();

    let prepared = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap();
    assert_eq!(
        queue_tickets().len(),
        1,
        "a workflow shell step command must be classified automated and hold an admitted ticket"
    );
    drop(prepared);
    assert!(queue_tickets().is_empty());
}

#[test]
fn verify_retry_reuses_turn_and_never_queues_again() {
    let name = concat!(
        module_path!(),
        "::verify_retry_reuses_turn_and_never_queues_again"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_RETRY", &[]) {
        return;
    }

    let room = TestRoom::new();
    let count_file = room._dir.path().join("retry-hook-count");
    let hook = room.write_script("count.sh", &format!("echo hit >> {}", count_file.display()));
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let mut sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "initial work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.loop_task = Some("nightly".into());
    sup_req.loop_fire = Some(FireId::new(&TaskId::new()));
    let Preparation::Prepared(prepared) = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut RecordingInteraction::default(),
    )
    .unwrap() else {
        panic!("expected prepared supervised launch");
    };
    let PreparedState::Ready(mut fresh) = prepared.state else {
        panic!("expected ready supervised launch");
    };
    assert!(fresh.throttle_turn.is_some());
    assert_eq!(
        std::fs::read_to_string(&count_file)
            .unwrap()
            .lines()
            .count(),
        1
    );
    let room_ctx = Arc::new(
        crate::room::RoomContext::from_resolved(
            &room.workspace,
            machine.clone(),
            crate::ids::MuxName::Tmux,
            crate::room::RoomSizing::OrdinaryTab,
        )
        .unwrap(),
    );
    fresh.room = Some(room_ctx);
    let backend = crate::launcher::test_backend::Backend::default();
    let crate::launcher::LaunchOutcome::Opened(opened) =
        crate::launcher::execute::open_fresh_for_test(
            *fresh,
            prepared.leader_run,
            &mut RecordingInteraction::default(),
            &backend,
        )
        .unwrap()
    else {
        panic!("initial launch did not open");
    };
    let run = opened.run.expect("opened supervised run");

    let _blocker = write_live_admitted_ticket(&room.repo);
    let run_id = run.record.run_id.clone();
    let retry = run.retry("retry work".into(), run_id);
    let PreparedState::Ready(retry_fresh) = retry.state else {
        panic!("retry must stay ready");
    };
    assert!(retry_fresh.throttle_turn.is_some());
    let crate::launcher::LaunchOutcome::Opened(_) = crate::launcher::execute::open_fresh_for_test(
        *retry_fresh,
        retry.leader_run,
        &mut RecordingInteraction::default(),
        &backend,
    )
    .unwrap() else {
        panic!("retry launch did not open");
    };
    assert_eq!(
        std::fs::read_to_string(&count_file)
            .unwrap()
            .lines()
            .count(),
        1,
        "verify retry must not call the start gate or [throttle] check again"
    );
}

#[test]
fn subagent_parent_account_amended_to_default_and_workflow_team_step_amended() {
    let name = concat!(
        module_path!(),
        "::subagent_parent_account_amended_to_default_and_workflow_team_step_amended"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_SUBAGENT_AND_WF_TEAM",
        &[("RIMZ_AGENT_KIND", "claude"), ("RIMZ_AGENT_ID", "parent-1")],
    ) {
        return;
    }

    let room = TestRoom::new();
    let personal_home = room._dir.path().join("claude-personal");
    let work_home = room._dir.path().join("claude-work");
    std::fs::create_dir_all(&personal_home).unwrap();
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead.md"),
        "---\ndescription: Lead\ntier: senior\n---\nLead.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/builder.md"),
        "---\ndescription: Builder\ntier: junior\n---\nBuild.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Build]\nroles:\n  - profile: lead\n    role: lead\n    owns: [Build]\n  - profile: builder\n    role: builder\nleader: lead\nlayout: lead,builder\n---\nDuo.\n",
    )
    .unwrap();

    let count_file = room._dir.path().join("sub-team-hook-count");
    let hook = room.write_script(
        "amend-sub-team.sh",
        &format!(
            "echo \"$RIMZ_START_KIND:$RIMZ_START_ACCOUNT\" >> {}\n\
             if [ \"$RIMZ_START_ACCOUNT\" = \"personal\" ]; then\n\
               echo account=default\n\
             elif [ \"$RIMZ_START_KIND\" = \"claude\" ]; then\n\
               echo account=work\n\
             fi",
            count_file.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n\n\
         [tiers]\nrouting = \"fallback\"\nsenior = [\"opus\", \"astra\"]\njunior = [\"sol\", \"neon\"]\n\n\
         [accounts.claude.personal]\nhome = {:?}\n\n\
         [accounts.claude.work]\nhome = {:?}\n",
        hook.display().to_string(),
        personal_home.display().to_string(),
        work_home.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "personal", &machine);
    room.setup_provider("claude", "work", &machine);
    room.setup_provider("antigravity", "default", &machine);
    mark_accounts_logged_out(
        room.store.runtime_paths(),
        &["claude@default", "codex@default"],
    );

    room.seed_agent(
        "claude",
        "parent-1",
        "parent",
        LaunchLogin::Pinned("personal".parse().unwrap()),
        LaunchParams::default(),
    );
    let sub_req = SupervisedRunRequest::subagent("claude".into(), "subtask".into());
    let mut sub_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared_sub) = prepare_supervised(
        &sub_req,
        room.supervised_context(machine.clone()),
        None,
        &mut sub_interaction,
    )
    .unwrap() else {
        panic!("expected prepared subagent launch");
    };
    let PreparedState::Ready(fresh_sub) = prepared_sub.state else {
        panic!("expected ready subagent launch");
    };
    assert_eq!(fresh_sub.logins, vec![LoginName::default()]);
    let sub_cell = fresh_sub.layout.agent_cells().next().unwrap();
    assert_eq!(
        sub_cell.launch.login.as_ref().map(LoginName::as_str),
        Some("default")
    );
    assert_eq!(
        sub_cell.launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp {
            from: Some("personal".parse().unwrap()),
        })
    );
    let sub_amendment_notices: Vec<_> = sub_interaction
        .notices
        .iter()
        .filter(|line| line.contains("start check moved"))
        .collect();
    assert_eq!(
        sub_amendment_notices,
        vec![&"rimz: start check moved claude account personal → default".to_owned()],
        "all notices: {:?}",
        sub_interaction.notices
    );
    drop(fresh_sub);
    drop(prepared_sub.leader_run);
    assert!(queue_tickets().is_empty());

    let _ = std::fs::remove_file(&count_file);
    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);
    let team_obj = serde_json::json!({
        "team": "duo",
        "worktree": "duo-wt",
        "prompt": "ship it"
    });
    assert_eq!(
        wf_room.admit(
            crate::harness::block::BlockName::Team,
            &team_obj,
            &room.repo,
            false,
            None,
        ),
        Admit::Go
    );
    let hits_after_admit = std::fs::read_to_string(&count_file)
        .unwrap()
        .lines()
        .count();
    assert_eq!(
        hits_after_admit, 2,
        "two-kind team admit must run check once per (kind, account) group"
    );
    let pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 2,
        attempt: 1,
    };
    let open_req = wf_room
        .build_open_request_for_test(
            crate::harness::block::BlockName::Team,
            &team_obj,
            &room.repo,
            &pin,
            None,
        )
        .unwrap();
    let mut wf_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared_team) =
        prepare_layout(open_req, &mut wf_interaction).unwrap()
    else {
        panic!("expected prepared workflow team step");
    };
    let hits_after_open = std::fs::read_to_string(&count_file)
        .unwrap()
        .lines()
        .count();
    assert_eq!(
        hits_after_open, 2,
        "Starter::Workflow team step must not run [throttle] check again in prepare_layout"
    );
    let PreparedState::Layout(wf_team) = prepared_team.state else {
        panic!("expected layout state for workflow team step");
    };
    let cells: Vec<_> = wf_team.layout.agent_cells().collect();
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0].kind.as_str(), "claude");
    assert_eq!(
        cells[0].launch.login.as_ref().map(LoginName::as_str),
        Some("work")
    );
    assert_eq!(
        cells[0].launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp {
            from: Some(LoginName::default()),
        })
    );
    assert_eq!(cells[1].kind.as_str(), "antigravity");
    assert_eq!(cells[1].launch.account_amendment, None);
    let wf_amendment_notices: Vec<_> = wf_interaction
        .notices
        .iter()
        .filter(|line| line.contains("start check moved"))
        .collect();
    assert_eq!(
        wf_amendment_notices,
        vec![&"rimz: start check moved claude account default → work".to_owned()],
        "all notices: {:?}",
        wf_interaction.notices
    );
    assert_eq!(
        wf_team.preflighted_logins,
        vec!["work".parse::<LoginName>().unwrap(), LoginName::default()]
    );
    assert!(wf_team.throttle_turn.is_some());
    drop(wf_team);
    drop(prepared_team.leader_run);
    drop(wf_room);
    assert!(queue_tickets().is_empty());
}

fn open_prepared_layout_for_test(
    room: &TestRoom,
    prepared: Preparation,
    backend: &dyn crate::mux::MuxBackend,
) -> Result<crate::launcher::LaunchOutcome> {
    let Preparation::Prepared(prepared) = prepared else {
        panic!("expected Preparation::Prepared");
    };
    let PreparedState::Layout(layout) = prepared.state else {
        panic!("expected PreparedState::Layout");
    };
    let room_ctx = Arc::new(
        crate::room::RoomContext::from_resolved(
            &room.workspace,
            layout.request.context.machine.clone(),
            crate::ids::MuxName::Tmux,
            crate::room::RoomSizing::OrdinaryTab,
        )
        .unwrap(),
    );
    let launch = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &layout.request.context.machine.agents.worktree,
        None,
        None,
        crate::worktree::LaunchBase::Configured,
    )
    .unwrap();
    let fresh = crate::launcher::execute::FreshLaunch {
        context: layout.request.context,
        layout: layout.layout,
        launch,
        checkout: None,
        name: layout.request.launch.name,
        generated_name: None,
        team: None,
        lane: crate::ids::Lane::own(
            crate::ids::LaneHome::Trunk,
            room.repo.to_string_lossy().into_owned(),
        ),
        logins: layout.preflighted_logins,
        managed_launches: Vec::new(),
        ancestry: layout.ancestry,
        focus: layout.focus,
        prompt: layout.request.launch.prompt,
        prompt_index: layout.prompt_agent_index,
        leader_index: layout.receipt_leader_index,
        placement: crate::launcher::Placement::NewTab,
        pick_session: false,
        reminder_section: None,
        loop_task: layout.request.launch.loop_task,
        loop_booked_by: layout.request.launch.loop_booked_by,
        loop_on: layout.request.launch.loop_on,
        loop_fire: layout.request.launch.loop_fire,
        description: None,
        report: None,
        report_to: layout.request.launch.report_to,
        cleanup_worktree: false,
        force_new_tab: false,
        agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
        room: Some(room_ctx),
        recovery: crate::room::AttendedRecovery::RequireExplicitReset,
        entry: RoomEntry::Live,
        soft_name: false,
        throttle_turn: layout.throttle_turn,
        fallback_assist: None,
        call: None,
        history: layout.history,
    };
    crate::launcher::execute::open_fresh_for_test(
        fresh,
        prepared.leader_run,
        &mut RecordingInteraction::default(),
        backend,
    )
}

#[test]
fn account_amendment_stamps_launch_record_writes_assist_once_and_notifies() {
    let name = concat!(
        module_path!(),
        "::account_amendment_stamps_launch_record_writes_assist_once_and_notifies"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_ACCOUNTABILITY", &[]) {
        return;
    }

    let room = TestRoom::new();
    let work_home = room._dir.path().join("claude-work");
    let personal_home = room._dir.path().join("claude-personal");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(&personal_home).unwrap();
    let mode_file = room._dir.path().join("hook-mode");
    let hook = room.write_script(
        "amend-mode.sh",
        &format!(
            "mode=$(cat {0} 2>/dev/null || true)\n\
             case \"$mode\" in\n\
               to-work) echo account=work ;;\n\
               to-default) echo account=default ;;\n\
               noop) ;;\n\
             esac",
            mode_file.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n\n\
         [accounts.claude.work]\nhome = {:?}\n\n\
         [accounts.claude.personal]\nhome = {:?}\n",
        hook.display().to_string(),
        work_home.display().to_string(),
        personal_home.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "work", &machine);
    room.setup_provider("claude", "personal", &machine);
    let backend = crate::launcher::test_backend::Backend::default();
    let logs = crate::disk::paths::logs_dir();
    let read_amendment_assists = || {
        crate::harness::assist_log::recent(&logs, None)
            .into_iter()
            .filter_map(|record| match record.assist {
                crate::harness::assist_log::Assist::AccountAmendment {
                    kind,
                    agent_id,
                    label,
                    profile,
                    from,
                    to,
                } => Some((kind, agent_id, label, profile, from, to)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let read_launch_events = || -> Vec<serde_json::Value> {
        room.store
            .read_events()
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.kind() {
                crate::store::event::EventKind::AgentLaunch(payload) => {
                    Some(serde_json::to_value(payload).unwrap())
                }
                _ => None,
            })
            .collect()
    };

    std::fs::write(&mode_file, "to-work").unwrap();
    let mut layout_interaction = RecordingInteraction::default();
    let prepared = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut layout_interaction,
    )
    .unwrap();
    assert_eq!(
        layout_interaction
            .notices
            .iter()
            .filter(|line| line.contains("start check moved"))
            .collect::<Vec<_>>(),
        vec![&"rimz: start check moved claude account default → work".to_owned()]
    );
    assert!(
        read_amendment_assists().is_empty(),
        "no assist may be written before placement succeeds"
    );
    let crate::launcher::LaunchOutcome::Opened(opened_layout) =
        open_prepared_layout_for_test(&room, prepared, &backend).unwrap()
    else {
        panic!("expected opened layout launch");
    };
    assert_eq!(
        opened_layout.identities[0].launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp {
            from: Some(LoginName::default()),
        })
    );
    assert_eq!(
        read_launch_events().last().unwrap()["account_amendment"],
        serde_json::json!({"from": "default"})
    );
    let assists = read_amendment_assists();
    assert_eq!(assists.len(), 1, "{assists:?}");
    assert_eq!(assists[0].0.as_str(), "claude");
    assert_eq!(assists[0].1, opened_layout.identities[0].agent_id);
    assert_eq!(
        assists[0].2.as_deref(),
        Some(opened_layout.identities[0].name.as_str())
    );
    assert_eq!(assists[0].3, None);
    assert_eq!(assists[0].4, Some(LoginName::default()));
    assert_eq!(assists[0].5.as_str(), "work");

    std::fs::write(&mode_file, "noop").unwrap();
    let mut plain_interaction = RecordingInteraction::default();
    let prepared_plain = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut plain_interaction,
    )
    .unwrap();
    assert!(
        !plain_interaction
            .notices
            .iter()
            .any(|line| line.contains("start check moved")),
        "unamended launch must emit no amendment notice: {:?}",
        plain_interaction.notices
    );
    let crate::launcher::LaunchOutcome::Opened(opened_plain) =
        open_prepared_layout_for_test(&room, prepared_plain, &backend).unwrap()
    else {
        panic!("expected opened unamended layout");
    };
    assert_eq!(opened_plain.identities[0].launch.account_amendment, None);
    assert!(
        read_launch_events()
            .last()
            .unwrap()
            .get("account_amendment")
            .is_none()
    );
    assert_eq!(read_amendment_assists().len(), 1);

    std::fs::write(&mode_file, "to-default").unwrap();
    let mut sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "run task".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.login = LaunchLogin::Pinned("personal".parse().unwrap());
    let mut sup_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared_sup) = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut sup_interaction,
    )
    .unwrap() else {
        panic!("expected prepared supervised launch");
    };
    assert_eq!(
        sup_interaction
            .notices
            .iter()
            .filter(|line| line.contains("start check moved"))
            .collect::<Vec<_>>(),
        vec![&"rimz: start check moved claude account personal → default".to_owned()]
    );
    let PreparedState::Ready(mut fresh_sup) = prepared_sup.state else {
        panic!("expected ready supervised launch");
    };
    let room_ctx = Arc::new(
        crate::room::RoomContext::from_resolved(
            &room.workspace,
            machine.clone(),
            crate::ids::MuxName::Tmux,
            crate::room::RoomSizing::OrdinaryTab,
        )
        .unwrap(),
    );
    fresh_sup.room = Some(room_ctx.clone());
    let crate::launcher::LaunchOutcome::Opened(opened_sup) =
        crate::launcher::execute::open_fresh_for_test(
            *fresh_sup,
            prepared_sup.leader_run,
            &mut RecordingInteraction::default(),
            &backend,
        )
        .unwrap()
    else {
        panic!("expected opened supervised launch");
    };
    assert_eq!(
        opened_sup.identities[0].launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp {
            from: Some("personal".parse().unwrap()),
        })
    );
    assert_eq!(opened_sup.identities[0].launch.login, None);
    assert_eq!(
        read_launch_events().last().unwrap()["account_amendment"],
        serde_json::json!({"from": "personal"})
    );
    let assists = read_amendment_assists();
    assert_eq!(assists.len(), 2, "{assists:?}");
    assert_eq!(assists[1].1, opened_sup.identities[0].agent_id);
    assert_eq!(
        assists[1].4.as_ref().map(LoginName::as_str),
        Some("personal")
    );
    assert_eq!(assists[1].5.as_str(), "default");

    let run = opened_sup.run.expect("opened supervised run");
    let run_id = run.record.run_id.clone();
    let retry = run.retry("retry task".into(), run_id);
    let PreparedState::Ready(retry_fresh) = retry.state else {
        panic!("retry must stay ready");
    };
    let crate::launcher::LaunchOutcome::Opened(_) = crate::launcher::execute::open_fresh_for_test(
        *retry_fresh,
        retry.leader_run,
        &mut RecordingInteraction::default(),
        &backend,
    )
    .unwrap() else {
        panic!("expected opened retry");
    };
    assert_eq!(
        read_amendment_assists().len(),
        2,
        "verify retry must not write a duplicate account_amendment assist"
    );

    std::fs::write(&mode_file, "to-work").unwrap();
    let prepared_fail = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap();
    let failing_backend = crate::launcher::test_backend::Backend::default();
    *failing_backend.tab_error.lock().unwrap() = Some(crate::mux::MuxErr::Command {
        program: "fake".to_owned(),
        args: "new-window".to_owned(),
        stderr: "boom".to_owned(),
    });
    assert!(open_prepared_layout_for_test(&room, prepared_fail, &failing_backend).is_err());
    assert_eq!(
        read_amendment_assists().len(),
        2,
        "failed placement must not record an account_amendment assist"
    );

    let mut record = crate::workspace::record::read(&room.store.paths().workspace_record).unwrap();
    record.pins.insert(
        AgentKind::new_unchecked("claude"),
        "ghost".parse::<LoginName>().unwrap(),
    );
    crate::workspace::record::write(room.store.paths(), &record).unwrap();

    let mut unresolved_layout_interaction = RecordingInteraction::default();
    let prepared_unresolved = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                ..Default::default()
            },
        ),
        &mut unresolved_layout_interaction,
    )
    .unwrap();
    assert_eq!(
        unresolved_layout_interaction
            .notices
            .iter()
            .filter(|line| line.contains("start check moved"))
            .collect::<Vec<_>>(),
        vec![&"rimz: start check moved claude account (unresolved) → work".to_owned()]
    );
    let crate::launcher::LaunchOutcome::Opened(opened_unresolved) =
        open_prepared_layout_for_test(&room, prepared_unresolved, &backend).unwrap()
    else {
        panic!("expected opened unresolved layout");
    };
    assert_eq!(
        opened_unresolved.identities[0].launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp { from: None })
    );
    assert_eq!(
        read_launch_events().last().unwrap()["account_amendment"],
        serde_json::json!({})
    );
    let assists = read_amendment_assists();
    assert_eq!(assists.len(), 3, "{assists:?}");
    assert_eq!(assists[2].4, None);
    assert_eq!(assists[2].5.as_str(), "work");

    let unresolved_sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "unresolved task".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    let mut unresolved_sup_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared_unresolved_sup) = prepare_supervised(
        &unresolved_sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut unresolved_sup_interaction,
    )
    .unwrap() else {
        panic!("expected prepared unresolved supervised launch");
    };
    assert_eq!(
        unresolved_sup_interaction
            .notices
            .iter()
            .filter(|line| line.contains("start check moved"))
            .collect::<Vec<_>>(),
        vec![&"rimz: start check moved claude account (unresolved) → work".to_owned()]
    );
    let PreparedState::Ready(mut fresh_unresolved_sup) = prepared_unresolved_sup.state else {
        panic!("expected ready unresolved supervised launch");
    };
    fresh_unresolved_sup.room = Some(room_ctx);
    let crate::launcher::LaunchOutcome::Opened(opened_unresolved_sup) =
        crate::launcher::execute::open_fresh_for_test(
            *fresh_unresolved_sup,
            prepared_unresolved_sup.leader_run,
            &mut RecordingInteraction::default(),
            &backend,
        )
        .unwrap()
    else {
        panic!("expected opened unresolved supervised launch");
    };
    assert_eq!(
        opened_unresolved_sup.identities[0].launch.account_amendment,
        Some(crate::agents::AccountAmendmentStamp { from: None })
    );
    let assists = read_amendment_assists();
    assert_eq!(assists.len(), 4, "{assists:?}");
    assert_eq!(assists[3].4, None);
    assert_eq!(assists[3].5.as_str(), "work");
}

struct WaitingSignalInteraction {
    waiting: Arc<std::sync::atomic::AtomicBool>,
    notices: Vec<String>,
}

impl Interaction for WaitingSignalInteraction {
    fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
        Ok(true)
    }

    fn unmanaged_checkout(&mut self, _: &str, _: &Path) -> anyhow::Result<bool> {
        Ok(true)
    }

    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
        if let Some(line) = notice.line() {
            if line.contains("waiting to start: queued:") {
                self.waiting
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.notices.push(line);
        }
        Ok(())
    }
}

#[test]
fn waiting_automated_team_launch_reads_fresh_room_state_and_refuses_team_hold() {
    let name = concat!(
        module_path!(),
        "::waiting_automated_team_launch_reads_fresh_room_state_and_refuses_team_hold"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_FRESH_STATE", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/alpha.md"),
        "---\ndescription: Alpha\nmodel: sonnet\n---\nAlpha.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/beta.md"),
        "---\ndescription: Beta\nmodel: sonnet\n---\nBeta.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/team-a.md"),
        "---\ndescription: Team A\nstages: [Build]\nroles:\n  - profile: alpha\n    role: lead\n    owns: [Build]\nleader: lead\nlayout: lead\n---\nTeam A.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/team-b.md"),
        "---\ndescription: Team B\nstages: [Build]\nroles:\n  - profile: beta\n    role: lead\n    owns: [Build]\nleader: lead\nlayout: lead\n---\nTeam B.\n",
    )
    .unwrap();
    let machine = room.write_config("[throttle]\nwait-timeout = \"20s\"\n");
    room.setup_provider("claude", "default", &machine);

    let fire_a = FireId::new(&TaskId::new());
    let Preparation::Prepared(prepared_a) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("team-a".into()),
                cohort: CohortRequest {
                    worktree: Some("shared".into()),
                    ..Default::default()
                },
                loop_task: Some("task-a".into()),
                loop_fire: Some(fire_a),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap() else {
        panic!("expected prepared team-a launch");
    };

    let b_waiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let b_waiting_thread = Arc::clone(&b_waiting);
    let req_b = room.layout_request(
        machine.clone(),
        LayoutLaunch {
            spec: Some("team-b".into()),
            cohort: CohortRequest {
                worktree: Some("shared".into()),
                ..Default::default()
            },
            loop_task: Some("task-b".into()),
            loop_fire: Some(FireId::new(&TaskId::new())),
            ..Default::default()
        },
    );
    let thread_b = std::thread::spawn(move || {
        let mut interaction_b = WaitingSignalInteraction {
            waiting: b_waiting_thread,
            notices: Vec::new(),
        };
        let prepared_b = prepare_layout(req_b, &mut interaction_b)?;
        match prepared_b {
            Preparation::Prepared(prepared) => {
                crate::launcher::execute(*prepared, &mut interaction_b)
            }
            Preparation::Handled(outcome) => Ok(outcome),
        }
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !b_waiting.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "team-b never entered the start queue behind team-a"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let crate::launcher::LaunchOutcome::Opened(opened_a) =
        crate::launcher::execute(*prepared_a, &mut RecordingInteraction::default()).unwrap()
    else {
        panic!("expected team-a to open");
    };
    room.adopt_launch(
        "claude",
        &opened_a.identities[0].agent_id,
        "provider-team-a-1",
        &opened_a.cwd,
    );

    let err_b = thread_b
        .join()
        .unwrap()
        .err()
        .expect("waiting team-b launch must refuse with team-hold error after team-a opens");
    let msg_b = format!("{err_b:#}");
    assert!(
        msg_b.contains("already holds team `team-a`"),
        "expected team-hold error naming team-a, got: {msg_b}"
    );
    assert!(
        queue_tickets().is_empty(),
        "refused team-b launch must release its ticket"
    );

    let blocker = write_live_admitted_ticket(&room.repo);
    let sup_waiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sup_waiting_thread = Arc::clone(&sup_waiting);
    let mut sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "do work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.worktree = Some("busy-chan".into());
    sup_req.loop_task = Some("sup-task".into());
    sup_req.loop_fire = Some(FireId::new(&TaskId::new()));
    let sup_ctx = room.supervised_context(machine);
    let thread_sup = std::thread::spawn(move || {
        let mut interaction = WaitingSignalInteraction {
            waiting: sup_waiting_thread,
            notices: Vec::new(),
        };
        prepare_supervised(&sup_req, sup_ctx, None, &mut interaction)
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !sup_waiting.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "supervised launch never entered start queue"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    room.seed_agent(
        "claude",
        "chan-holder-1",
        "holder",
        LaunchLogin::RoomDefault,
        LaunchParams {
            lane: Some(
                crate::ids::Lane::own(
                    crate::ids::LaneHome::Trunk,
                    room.repo.to_string_lossy().into_owned(),
                )
                .named(crate::ids::LaneName::dashed("busy-chan")),
            ),
            ..Default::default()
        },
    );
    let _ = std::fs::remove_file(&blocker);

    let err_sup = thread_sup
        .join()
        .unwrap()
        .err()
        .expect("waiting supervised launch must recheck worktree name on fresh projection");
    let msg_sup = format!("{err_sup:#}");
    assert!(
        msg_sup.contains("channel `busy-chan` is held by live agents"),
        "expected fresh worktree-name refusal, got: {msg_sup}"
    );
}

#[test]
fn workflow_step_rejudges_headroom_on_amended_account_and_drops_turn_cleanly() {
    let name = concat!(
        module_path!(),
        "::workflow_step_rejudges_headroom_on_amended_account_and_drops_turn_cleanly"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_WF_HEADROOM", &[]) {
        return;
    }

    let room = TestRoom::new();
    let backup_home = room._dir.path().join("claude-backup");
    std::fs::create_dir_all(&backup_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/guarded.md"),
        "---\ndescription: Guarded\ntier: senior\nheadroom: \"5h.left >= 20\"\n---\nWork.\n",
    )
    .unwrap();
    let mode_file = room._dir.path().join("wf-headroom-mode");
    let hook = room.write_script(
        "wf-headroom.sh",
        &format!(
            "if [ \"$(cat {0} 2>/dev/null)\" = \"backup\" ]; then\n\
               echo account=backup\n\
             fi",
            mode_file.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nstagger = \"30s\"\n\n\
         [accounts.claude.backup]\nhome = {:?}\n",
        hook.display().to_string(),
        backup_home.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "backup", &machine);

    let now = jiff::Timestamp::now();
    let make_entry = |used_pct: u8| crate::agents::RateLimitCacheEntry {
        limits: crate::agents::AgentRateLimits {
            windows: vec![crate::agents::RateLimitWindow {
                used_percentage: Some(used_pct),
                resets_at: Some(now + jiff::SignedDuration::from_secs(3600)),
                duration_mins: Some(300),
                ..crate::agents::RateLimitWindow::default()
            }],
        },
        ..Default::default()
    };
    let entries = BTreeMap::from([
        (
            crate::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
            make_entry(10),
        ),
        (
            crate::ids::LoginKey::new(
                AgentKind::new_unchecked("claude"),
                "backup".parse::<LoginName>().unwrap(),
            )
            .into(),
            make_entry(95),
        ),
    ]);
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::RateLimitsCache::shared_path(room.store.runtime_paths()),
        &crate::agents::RateLimitsCache {
            entries,
            ..Default::default()
        },
    )
    .unwrap();

    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);
    let step_obj = serde_json::json!({ "profile": "guarded", "prompt": "work" });

    std::fs::write(&mode_file, "backup").unwrap();
    let decision = wf_room.admit(
        crate::harness::block::BlockName::Agent,
        &step_obj,
        &room.repo,
        false,
        None,
    );
    match decision {
        Admit::Hold(reason, None) => assert!(
            reason.contains("headroom") && reason.contains("5h.left >= 20"),
            "unexpected headroom hold text: {reason}"
        ),
        other => panic!("expected headroom hold on amended backup account, got: {other:?}"),
    }
    assert!(
        queue_tickets().is_empty(),
        "dropped turn on post-amendment headroom hold must remove queue ticket"
    );
    assert!(
        !crate::disk::paths::loop_throttle_start_stamps().exists(),
        "dropped turn must not write stagger stamp"
    );

    std::fs::write(&mode_file, "default").unwrap();
    assert_eq!(
        wf_room.admit(
            crate::harness::block::BlockName::Agent,
            &step_obj,
            &room.repo,
            false,
            None,
        ),
        Admit::Go,
        "follow-up admit on default must not be held by stagger after dropped turn"
    );
    drop(wf_room);
    assert!(queue_tickets().is_empty());
}

#[test]
fn reconcile_only_cohort_launch_skips_start_gate_when_capacity_is_full() {
    let name = concat!(
        module_path!(),
        "::reconcile_only_cohort_launch_skips_start_gate_when_capacity_is_full"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_RECONCILE_SKIP", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead.md"),
        "---\ndescription: Lead\nmodel: sonnet\n---\nLead.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/builder.md"),
        "---\ndescription: Builder\nmodel: sonnet\n---\nBuild.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Build]\nroles:\n  - profile: lead\n    role: lead\n    owns: [Build]\n  - profile: builder\n    role: builder\nleader: lead\nlayout: lead,builder\n---\nDuo.\n",
    )
    .unwrap();
    let count_file = room._dir.path().join("reconcile-hook-count");
    let hook = room.write_script(
        "fail.sh",
        &format!("echo hit >> {}\nexit 75", count_file.display()),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nmax-parallel-agents = 2\nwait-timeout = \"1s\"\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let wt = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &machine.agents.worktree,
        Some("wt-live"),
        None,
        crate::worktree::LaunchBase::Team,
    )
    .unwrap();
    room.trust_dir("claude", "default", &machine, &wt.cwd);
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt.cwd.to_string_lossy().into_owned(),
    );
    room.seed_agent_at(
        "claude",
        "launch_duo-lead-1",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("lead".to_owned()),
            profile: Some("lead".to_owned()),
            lane: Some(lane.clone()),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_duo-lead-1"),
        "provider-duo-lead-1",
        &wt.cwd,
    );
    room.seed_agent_at(
        "claude",
        "launch_duo-builder-1",
        "builder",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("builder".to_owned()),
            profile: Some("builder".to_owned()),
            lane: Some(lane),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_duo-builder-1"),
        "provider-duo-builder-1",
        &wt.cwd,
    );
    let blocker = write_live_admitted_ticket(&room.repo);

    let mut req = room.layout_request(
        machine.clone(),
        LayoutLaunch {
            spec: Some("duo".into()),
            prompt: Some("continue work".into()),
            cohort: CohortRequest {
                worktree: Some("wt-live".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    req.starter = Starter::Agent;
    let Preparation::Prepared(prepared) = prepare_layout(req, &mut RecordingInteraction::default())
        .expect("reconcile-only launch must bypass full start gate")
    else {
        panic!("expected prepared layout");
    };
    assert!(
        !count_file.exists(),
        "reconcile-only launch must not invoke [throttle] check"
    );
    assert_eq!(
        queue_tickets(),
        vec![blocker.clone()],
        "reconcile-only launch must not take a queue ticket"
    );
    let outcome = crate::launcher::execute(*prepared, &mut RecordingInteraction::default())
        .expect("reconcile-only execute must deliver prompt to live cohort");
    assert!(
        matches!(
            outcome,
            crate::launcher::LaunchOutcome::Existing {
                prompt_delivered: true
            }
        ),
        "expected Existing with prompt delivered"
    );
    assert_eq!(queue_tickets(), vec![blocker]);

    let wt_missing_role = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &machine.agents.worktree,
        Some("wt-readd"),
        None,
        crate::worktree::LaunchBase::Team,
    )
    .unwrap();
    room.trust_dir("claude", "default", &machine, &wt_missing_role.cwd);
    room.seed_agent_at(
        "claude",
        "launch_duo-lead-only",
        "lead-only",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("lead".to_owned()),
            profile: Some("lead".to_owned()),
            lane: Some(crate::ids::Lane::own(
                crate::ids::LaneHome::Worktree,
                wt_missing_role.cwd.to_string_lossy().into_owned(),
            )),
            ..Default::default()
        },
        &wt_missing_role.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_duo-lead-only"),
        "provider-duo-lead-only",
        &wt_missing_role.cwd,
    );
    let mut readd_req = room.layout_request(
        machine,
        LayoutLaunch {
            spec: Some("duo.builder".into()),
            cohort: CohortRequest {
                worktree: Some("wt-readd".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    readd_req.starter = Starter::Agent;
    let readd_err = prepare_layout(readd_req, &mut RecordingInteraction::default())
        .err()
        .expect("single-role re-add opens a fresh seat and must still be gated");
    assert!(
        format!("{readd_err:#}").contains("start held for"),
        "expected re-add to wait on full start gate, got: {readd_err:#}"
    );
}

#[test]
fn existing_worktree_target_feeds_check_cwd_worktree_env_and_disk_floor() {
    let name = concat!(
        module_path!(),
        "::existing_worktree_target_feeds_check_cwd_worktree_env_and_disk_floor"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_EXISTING_WT", &[]) {
        return;
    }

    let room = TestRoom::new();
    let log = room._dir.path().join("checkout.log");
    let hook = room.write_script(
        "record-checkout.sh",
        &format!(
            "printf 'pwd=%s wt=%s\\n' \"$(pwd -P)\" \"$RIMZ_WORKTREE_PATH\" >> {}",
            log.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let wt = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &machine.agents.worktree,
        Some("existing-wt"),
        None,
        crate::worktree::LaunchBase::Configured,
    )
    .unwrap();
    room.trust_dir("claude", "default", &machine, &wt.cwd);
    let canonical_wt = std::fs::canonicalize(&wt.cwd).unwrap();

    let _ = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("claude".into()),
                cohort: CohortRequest {
                    worktree: Some("existing-wt".into()),
                    existing: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap();

    let mut sup_req = SupervisedRunRequest::new(
        "claude".into(),
        "work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.worktree = Some("existing-wt".into());
    sup_req.existing = true;
    let _ = prepare_supervised(
        &sup_req,
        room.supervised_context(machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .unwrap();

    let logged = std::fs::read_to_string(&log).unwrap();
    let expected = format!(
        "pwd={} wt={}",
        canonical_wt.display(),
        canonical_wt.display()
    );
    assert_eq!(
        logged.lines().collect::<Vec<_>>(),
        vec![expected.as_str(), expected.as_str()],
        "existing worktree target must feed check cwd and RIMZ_WORKTREE_PATH: {logged}"
    );
}

#[test]
fn production_execute_reports_layout_turn_and_writes_stagger_stamp() {
    let name = concat!(
        module_path!(),
        "::production_execute_reports_layout_turn_and_writes_stagger_stamp"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_PROD_EXECUTE", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    let machine = room.write_config("[throttle]\nstagger = \"30s\"\n");
    room.setup_provider("claude", "default", &machine);

    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                spec: Some("claude".into()),
                loop_task: Some("nightly".into()),
                loop_fire: Some(FireId::new(&TaskId::new())),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap() else {
        panic!("expected prepared layout");
    };
    let tickets_before = queue_tickets();
    assert_eq!(tickets_before.len(), 1);
    let ticket_before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&tickets_before[0]).unwrap()).unwrap();
    assert_eq!(ticket_before["state"], "admitted");
    assert!(!crate::disk::paths::loop_throttle_start_stamps().exists());

    let crate::launcher::LaunchOutcome::Opened(opened) =
        crate::launcher::execute(*prepared, &mut RecordingInteraction::default()).unwrap()
    else {
        panic!("expected opened layout from production execute");
    };
    let tickets_after = queue_tickets();
    assert_eq!(
        tickets_after.len(),
        1,
        "reported launch must keep its launched ticket until provider reports"
    );
    let ticket_after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&tickets_after[0]).unwrap()).unwrap();
    assert_eq!(ticket_after["state"], "launched");
    assert_eq!(
        ticket_after["agent"],
        opened.identities[0].agent_id.as_str()
    );
    assert!(
        crate::disk::paths::loop_throttle_start_stamps().exists(),
        "production execute must stamp stagger when reporting the turn"
    );
}

#[test]
fn echo_account_answer_pins_group_without_fallback_stamp_notice_or_assist() {
    let name = concat!(
        module_path!(),
        "::echo_account_answer_pins_group_without_fallback_stamp_notice_or_assist"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_ECHO_PINS", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/worker.md"),
        "---\ndescription: Worker\ntier: senior\n---\nWork.\n",
    )
    .unwrap();
    let hook = room.write_script("echo-asked.sh", "echo account=default");
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n\n[tiers]\nrouting = \"fallback\"\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    mark_accounts_logged_out(room.store.runtime_paths(), &["claude@default"]);

    let mut layout_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("worker".into()),
                ..Default::default()
            },
        ),
        &mut layout_interaction,
    )
    .unwrap() else {
        panic!("expected prepared layout");
    };
    assert!(
        !layout_interaction
            .notices
            .iter()
            .any(|line| line.contains("start check moved")),
        "echo answer must emit no amendment notice: {:?}",
        layout_interaction.notices
    );
    let crate::launcher::LaunchOutcome::Opened(opened) =
        crate::launcher::execute(*prepared, &mut RecordingInteraction::default()).unwrap()
    else {
        panic!("expected opened layout");
    };
    assert_eq!(
        opened.identities[0].kind.as_str(),
        "claude",
        "echo answer must pin first-pick provider with no tier availability fallback"
    );
    assert_eq!(
        opened.identities[0].launch.account_amendment, None,
        "echo answer must not stamp account_amendment on launch record"
    );
    let assists: Vec<_> = crate::harness::assist_log::recent(&crate::disk::paths::logs_dir(), None)
        .into_iter()
        .filter(|record| {
            matches!(
                record.assist,
                crate::harness::assist_log::Assist::AccountAmendment { .. }
            )
        })
        .collect();
    assert!(
        assists.is_empty(),
        "echo answer must record no account_amendment assist: {assists:?}"
    );

    let sup_req = SupervisedRunRequest::new(
        "worker".into(),
        "do work".into(),
        None,
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    let mut sup_interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared_sup) = prepare_supervised(
        &sup_req,
        room.supervised_context(machine),
        None,
        &mut sup_interaction,
    )
    .unwrap() else {
        panic!("expected prepared supervised launch");
    };
    let PreparedState::Ready(fresh_sup) = prepared_sup.state else {
        panic!("expected ready supervised launch");
    };
    let sup_cell = fresh_sup.layout.agent_cells().next().unwrap();
    assert_eq!(
        sup_cell.kind.as_str(),
        "claude",
        "echo answer on supervised launch must pin without tier fallback"
    );
    assert_eq!(
        sup_cell.launch.account_amendment, None,
        "echo answer on supervised launch must not stamp account_amendment"
    );
    assert!(
        !sup_interaction
            .notices
            .iter()
            .any(|line| line.contains("start check moved")),
        "echo answer on supervised launch must emit no notice: {:?}",
        sup_interaction.notices
    );
}

#[test]
fn fire_env_readd_launch_agrees_before_and_after_start_gate() {
    let name = concat!(
        module_path!(),
        "::fire_env_readd_launch_agrees_before_and_after_start_gate"
    );
    let spawned_fire = FireId::new(&TaskId::new());
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_FIRE_ENV_READD",
        &[
            ("RIMZ_LOOP_FIRE", spawned_fire.as_str()),
            ("RIMZ_LOOP_TASK", "nightly"),
        ],
    ) {
        return;
    }

    let fire_env =
        crate::harness::loop_task::read_fire_env().expect("RIMZ_LOOP_FIRE must be set in child");
    assert_eq!(fire_env.task, "nightly");

    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead.md"),
        "---\ndescription: Lead\nmodel: sonnet\n---\nLead.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/builder.md"),
        "---\ndescription: Builder\nmodel: sonnet\n---\nBuild.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Build]\nroles:\n  - profile: lead\n    role: lead\n    owns: [Build]\n  - profile: builder\n    role: builder\nleader: lead\nlayout: lead,builder\n---\nDuo.\n",
    )
    .unwrap();

    let mode_file = room._dir.path().join("fire-env-hook-mode");
    let log_file = room._dir.path().join("fire-env-hook.log");
    let hook = room.write_script(
        "fire-env-readd-hook.sh",
        &format!(
            "printf 'origin=%s task=%s fire=%s\\n' \"$RIMZ_START_ORIGIN\" \"$RIMZ_START_TASK\" \"$RIMZ_LOOP_FIRE\" >> {}\n\
             if [ \"$(cat {} 2>/dev/null)\" = \"hold\" ]; then exit 75; fi",
            log_file.display(),
            mode_file.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\nwait-timeout = \"1s\"\n",
        hook.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);

    let seed_lead_only = |wt_name: &str, agent_name: &str, launch_id: &str, adopted_id: &str| {
        let wt = crate::worktree::resolve_launch_checkout(
            &room.workspace,
            &machine.agents.worktree,
            Some(wt_name),
            None,
            crate::worktree::LaunchBase::Team,
        )
        .unwrap();
        room.trust_dir("claude", "default", &machine, &wt.cwd);
        room.seed_agent_at(
            "claude",
            launch_id,
            agent_name,
            LaunchLogin::RoomDefault,
            LaunchParams {
                team: Some("duo".to_owned()),
                role: Some("lead".to_owned()),
                profile: Some("lead".to_owned()),
                lane: Some(crate::ids::Lane::own(
                    crate::ids::LaneHome::Worktree,
                    wt.cwd.to_string_lossy().into_owned(),
                )),
                ..Default::default()
            },
            &wt.cwd,
        );
        room.adopt_launch(
            "claude",
            &AgentSessionId::from(launch_id),
            adopted_id,
            &wt.cwd,
        );
    };

    seed_lead_only(
        "wt-fire-env",
        "lead-env",
        "launch_duo-lead-env",
        "provider-duo-lead-env",
    );
    std::fs::write(&mode_file, "hold").unwrap();
    let blocker = write_live_admitted_ticket(&room.repo);

    let held = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("duo.builder".into()),
                cohort: CohortRequest {
                    worktree: Some("wt-fire-env".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("fire_env-only single-role re-add opens a seat and must enter the start gate");
    assert!(
        format!("{held:#}").contains("start held for"),
        "expected start gate hold for fire_env re-add, got: {held:#}"
    );

    let _ = std::fs::remove_file(&blocker);
    let _ = std::fs::remove_file(&log_file);
    std::fs::write(&mode_file, "allow").unwrap();

    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                spec: Some("duo.builder".into()),
                cohort: CohortRequest {
                    worktree: Some("wt-fire-env".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("fire_env-only re-add must prepare once gate allows") else {
        panic!("expected prepared layout");
    };
    assert_eq!(queue_tickets().len(), 1, "re-add must hold a throttle turn");
    let expected_log = format!("origin=automated task=nightly fire={}", fire_env.fire);
    assert_eq!(
        std::fs::read_to_string(&log_file)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![expected_log.as_str()]
    );

    let mut readd_interaction = RecordingInteraction::default();
    let crate::launcher::LaunchOutcome::Opened(opened) =
        crate::launcher::execute(*prepared, &mut readd_interaction)
            .expect("fire_env-only re-add must open the missing seat")
    else {
        panic!("expected opened re-added seat");
    };
    assert!(
        readd_interaction.notices.iter().any(|line| line.contains(
            "duo#wt-fire-env is already running without its builder seat; starting a fresh one"
        )),
        "expected re-add notice, got: {:?}",
        readd_interaction.notices
    );
    let tickets_after = queue_tickets();
    assert_eq!(tickets_after.len(), 1);
    let ticket_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&tickets_after[0]).unwrap()).unwrap();
    assert_eq!(ticket_json["state"], "launched");
    assert_eq!(ticket_json["agent"], opened.identities[0].agent_id.as_str());
    for path in tickets_after {
        let _ = std::fs::remove_file(path);
    }

    seed_lead_only(
        "wt-fire-stamped",
        "lead-stamped",
        "launch_duo-lead-stamped",
        "provider-duo-lead-stamped",
    );
    std::fs::write(&mode_file, "hold").unwrap();
    let _ = std::fs::remove_file(&log_file);
    let blocker = write_live_admitted_ticket(&room.repo);

    let Preparation::Prepared(prepared_stamped) = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                spec: Some("duo.builder".into()),
                cohort: CohortRequest {
                    worktree: Some("wt-fire-stamped".into()),
                    ..Default::default()
                },
                loop_fire: Some(fire_env.fire),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("loop_fire-stamped single-role launch disallows re-add and skips the start gate") else {
        panic!("expected prepared layout");
    };
    assert!(
        !log_file.exists(),
        "loop_fire-stamped reconcile-only launch must not call [throttle] check"
    );
    assert_eq!(
        queue_tickets(),
        vec![blocker.clone()],
        "loop_fire-stamped reconcile-only launch must not take a queue ticket"
    );
    let outcome = crate::launcher::execute(*prepared_stamped, &mut RecordingInteraction::default())
        .expect("loop_fire-stamped reconcile-only execute must reconcile without opening a seat");
    assert!(
        matches!(
            outcome,
            crate::launcher::LaunchOutcome::Existing {
                prompt_delivered: false
            }
        ),
        "expected Existing without opening a fresh seat"
    );
    assert_eq!(queue_tickets(), vec![blocker]);
}

#[test]
fn repo_caller_bare_subagent_forecasts_repo_cell_kind_and_survives_amendment() {
    let name = concat!(
        module_path!(),
        "::repo_caller_bare_subagent_forecasts_repo_cell_kind_and_survives_amendment"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_REPO_SUBAGENT_FORECAST",
        &[
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_ID", "parent-repo"),
        ],
    ) {
        return;
    }

    let room = TestRoom::new();
    let work_home = room._dir.path().join("claude-work");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("subagents")).unwrap();
    std::fs::write(
        room.rimz_home.join("subagents/scout.md"),
        "---\ndescription: Machine scout\nharness: codex\n---\nMachine scout.\n",
    )
    .unwrap();
    std::fs::create_dir_all(room.repo.join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(room.repo.join(".rimz/subagents")).unwrap();
    std::fs::write(
        room.repo.join(".rimz/agents/lead.md"),
        "---\ndescription: Repo lead\nharness: claude\n---\nRepo lead.\n",
    )
    .unwrap();
    std::fs::write(
        room.repo.join(".rimz/subagents/scout.md"),
        "---\ndescription: Repo scout\nharness: claude\n---\nRepo scout.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&room.repo, &room.rimz_home).unwrap();

    let log_file = room._dir.path().join("repo-subagent-forecast.log");
    let hook = room.write_script(
        "repo-subagent-forecast.sh",
        &format!(
            "echo \"$RIMZ_START_KIND:$RIMZ_START_ACCOUNT\" >> {}\n\
             if [ \"$RIMZ_START_KIND\" = \"claude\" ]; then\n\
               echo account=work\n\
             fi",
            log_file.display()
        ),
    );
    let machine = room.write_config(&format!(
        "[throttle]\ncheck = {:?}\n\n\
         [accounts.claude.work]\nhome = {:?}\n",
        hook.display().to_string(),
        work_home.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "work", &machine);
    room.setup_provider("codex", "default", &machine);

    room.seed_agent(
        "claude",
        "parent-repo",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            profile: Some("~lead".to_owned()),
            ..Default::default()
        },
    );

    let sub_req = SupervisedRunRequest::subagent("scout".into(), "inspect".into());
    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared_sub) = prepare_supervised(
        &sub_req,
        room.supervised_context(machine),
        None,
        &mut interaction,
    )
    .unwrap() else {
        panic!("expected prepared subagent launch");
    };
    let PreparedState::Ready(fresh_sub) = prepared_sub.state else {
        panic!("expected ready subagent launch");
    };
    let forecasted: Vec<String> = std::fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(forecasted, vec!["claude:default"]);
    let sub_cell = fresh_sub.layout.agent_cells().next().unwrap();
    assert_eq!(sub_cell.kind.as_str(), "claude");
    assert_eq!(sub_cell.launch.profile.as_deref(), Some("~scout"));
    assert_eq!(
        sub_cell.launch.login.as_ref().map(LoginName::as_str),
        Some("work")
    );
    drop(fresh_sub);
    drop(prepared_sub.leader_run);
    assert!(queue_tickets().is_empty());
}

#[test]
fn teams_scene_resolves_team_ahead_of_repo_agent_and_refuses_non_teams() {
    let room = TestRoom::new();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::create_dir_all(room.repo.join(".rimz/agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/claude_dev.md"),
        "---\ndescription: Claude dev\nharness: claude\n---\nClaude dev.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/forge.md"),
        "---\ndescription: Home forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: claude_dev\n    owns: [Build]\n  - role: helper\n    profile: claude_dev\n---\nHome forge.\n",
    )
    .unwrap();
    std::fs::write(
        room.repo.join(".rimz/agents/forge.md"),
        "---\ndescription: Repo forge agent\nharness: codex\n---\nRepo forge agent.\n",
    )
    .unwrap();
    std::fs::write(
        room.repo.join(".rimz/agents/solo.md"),
        "---\ndescription: Repo solo agent\nharness: claude\n---\nRepo solo agent.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&room.repo, &room.rimz_home).unwrap();

    let machine = room.write_config("");
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    std::fs::create_dir_all(PathBuf::from(std::env::var_os("HOME").unwrap()).join("bin")).unwrap();
    room.install_tmux_shim();

    let team_req = room.layout_request(
        Arc::clone(&machine),
        LayoutLaunch {
            spec: Some("forge".to_owned()),
            prompt: Some("build it".to_owned()),
            teams_scene: true,
            ..LayoutLaunch::default()
        },
    );
    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_layout(team_req, &mut interaction).unwrap()
    else {
        panic!("expected prepared team launch");
    };
    let PreparedState::Layout(prepared_layout) = prepared.state else {
        panic!("expected prepared team layout");
    };
    assert_eq!(
        prepared_layout.team_name.as_deref(),
        Some("forge"),
        "teams_scene launch must resolve home team forge rather than repo agent ~forge"
    );
    let seat_kinds: Vec<&str> = prepared_layout
        .layout
        .agent_cells()
        .map(|cell| cell.kind.as_str())
        .collect();
    assert_eq!(seat_kinds, vec!["claude", "claude"]);
    drop(prepared_layout);

    let mut non_team_req = room.layout_request(
        Arc::clone(&machine),
        LayoutLaunch {
            spec: Some("solo".to_owned()),
            prompt: Some("run solo".to_owned()),
            teams_scene: true,
            ..LayoutLaunch::default()
        },
    );
    non_team_req.starter = Starter::Workflow;
    non_team_req.leader_run = Some(crate::launcher::LeaderRun {
        resume: None,
        reminder_section: None,
        lifecycle: crate::store::run::RunLifecycle::Session,
        keep: false,
        report_to: crate::store::run::ReportTo::Nobody,
        timeout: None,
        retry_of: None,
        cleanup: false,
        subagent: false,
        warn: Vec::new(),
        grace: None,
        loop_task: None,
        loop_fire: None,
        loop_on: None,
        loop_booked_by: Vec::new(),
        workflow_step: Some(crate::harness::workflow_run::Pin {
            run: WorkflowRunId::new(),
            step: 1,
            attempt: 1,
        }),
        throttle_turn: None,
        reader: None,
        response_receipt: false,
        launched_at: None,
        completion: crate::launcher::RunCompletion::Detached,
    });
    let err = match prepare_layout(non_team_req, &mut RecordingInteraction::default()) {
        Ok(_) => panic!("teams_scene launch of non-team solo agent must fail"),
        Err(err) => err.to_string(),
    };
    assert!(
        err.contains("unknown team `solo`"),
        "expected unknown team refusal for non-team spec, got: {err}"
    );
}
