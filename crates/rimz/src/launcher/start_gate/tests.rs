use super::*;
use crate::agents::{FolderTrust, HookInstallOptions, LaunchParams, account::AccountsCache};
use crate::config::MachineConfig;
use crate::harness::run::SupervisedRunRequest;
use crate::harness::seat::{LaunchKnobs, LaunchOverrides};
use crate::harness::workflow_run::{Admit, Launched, Room};
use crate::ids::{AgentKind, AgentSessionId, FireId, LoginName, TaskId, WorkflowRunId};
use crate::launcher::execute::{PreparedState, RunCompletion, SupervisedContext};
use crate::launcher::workflow_host::WorkflowRoom;
use crate::launcher::{
    CohortRequest, Interaction, LaunchContext, LayoutAsk, LayoutLaunch, LayoutRequest, Notice,
    Preparation, RoomEntry, Starter, prepare_layout, prepare_supervised,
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
        "RIMZ_LOOP_BOOKED_TIER",
        "RIMZ_LOOP_ON",
        "RIMZ_WORKFLOW_RUN",
        "RIMZ_WORKFLOW_STEP",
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

    fn write_middleware(&self, stem: &str, source: &str) -> PathBuf {
        let dir = self.rimz_home.join("middleware");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{stem}.js"));
        std::fs::write(&path, source).unwrap();
        path
    }

    fn write_duo_team(&self) {
        std::fs::create_dir_all(self.rimz_home.join("agents")).unwrap();
        std::fs::create_dir_all(self.rimz_home.join("teams")).unwrap();
        std::fs::write(
            self.rimz_home.join("agents/lead_prof.md"),
            "---\ndescription: Lead\nmodel: sonnet\n---\nLead.\n",
        )
        .unwrap();
        std::fs::write(
            self.rimz_home.join("agents/worker_prof.md"),
            "---\ndescription: Worker\nmodel: gpt-5.4\n---\nWorker.\n",
        )
        .unwrap();
        std::fs::write(
            self.rimz_home.join("teams/duo.md"),
            "---\ndescription: Two-kind team\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\n  - role: worker\n    profile: worker_prof\n    owns: [Build]\nleader: lead\n---\nDuo.\n",
        )
        .unwrap();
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
        if kind == "codex"
            && let Some(path) = adapter.model_config_path(&env)
        {
            crate::agents::trust_hook_config_for_test(&path, &[]).unwrap();
        }
        if let Some(FolderTrust::Undecided(gap)) =
            adapter.folder_trust(&self.repo, Some(&self.repo), &env)
        {
            crate::agents::grant_folder_trust(&gap).unwrap();
        }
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
        let repo = self.repo.display();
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
                   *'#{{pane_current_path}}'*) printf '{repo}\\n' ;;\n\
                   *'#{{window_width}}'*) printf '120\\n' ;;\n\
                   *'#{{pane_width}}'*|*'#{{pane_height}}'*) printf '80\\n' ;;\n\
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
            workflow_scope: crate::harness::workflow_run::StepScope::Doorway,
            skip_capacity: false,
            workflow_base: None,
            prior_middleware_hold: None,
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

#[track_caller]
fn read_only_ticket() -> serde_json::Value {
    let tickets = queue_tickets();
    assert_eq!(tickets.len(), 1, "expected 1 queue ticket, got {tickets:?}");
    serde_json::from_slice(&std::fs::read(&tickets[0]).unwrap()).unwrap()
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
    assert!(should_gate(StartClass::Automated));
    assert!(!should_gate(StartClass::Typed));
    assert!(should_gate(StartClass::WorkflowStep));
}

#[test]
fn agent_started_and_loop_fired_launches_take_a_turn_and_pass_task() {
    let name = concat!(
        module_path!(),
        "::agent_started_and_loop_fired_launches_take_a_turn_and_pass_task"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_AUTOMATED", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("");
    room.setup_provider("claude", "default", &machine);

    let fire = FireId::new(&TaskId::new());
    let mut interaction = RecordingInteraction::default();
    let prepared = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                loop_task: Some("nightly".into()),
                loop_fire: Some(fire.clone()),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap();
    let layout_ticket = read_only_ticket();
    assert_eq!(layout_ticket["kinds"], serde_json::json!(["claude"]));
    assert_eq!(layout_ticket["agents"], 1);
    assert_eq!(layout_ticket["task"], "nightly");
    drop(prepared);
    assert!(
        queue_tickets().is_empty(),
        "dropping an unreported prepared launch must release its ticket"
    );

    let mut sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.loop_task = Some("nightly".into());
    sup_req.loop_fire = Some(fire);
    let prepared_sup = prepare_supervised(
        &sup_req,
        room.supervised_context(machine),
        None,
        &mut interaction,
    )
    .unwrap();
    let sup_ticket = read_only_ticket();
    assert_eq!(sup_ticket["kinds"], serde_json::json!(["claude"]));
    assert_eq!(sup_ticket["agents"], 1);
    assert_eq!(sup_ticket["task"], "nightly");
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
}

#[test]
fn agent_caller_takes_a_turn_inherits_caller_loop_task_and_respects_automation_cap() {
    let name = concat!(
        module_path!(),
        "::agent_caller_takes_a_turn_inherits_caller_loop_task_and_respects_automation_cap"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_CALLER",
        &[("RIMZ_AGENT_KIND", "claude"), ("RIMZ_AGENT_ID", "caller-1")],
    ) {
        return;
    }

    let room = TestRoom::new();
    let machine =
        room.write_config("[throttle]\nmax-parallel-automation = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);

    let fire = FireId::new(&TaskId::new());
    room.seed_agent(
        "claude",
        "caller-1",
        "caller",
        LaunchLogin::RoomDefault,
        LaunchParams {
            loop_task: Some("sweep".to_owned()),
            loop_fire: Some(fire),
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
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap();
    assert_eq!(read_only_ticket()["task"], "sweep");
    drop(prepared);
    assert!(queue_tickets().is_empty());

    let sub_req = SupervisedRunRequest::subagent(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "check".into(),
    );
    let prepared_sub = prepare_supervised(
        &sub_req,
        room.supervised_context(machine.clone()),
        None,
        &mut interaction,
    )
    .unwrap();
    assert_eq!(read_only_ticket()["task"], "sweep");
    drop(prepared_sub);
    assert!(queue_tickets().is_empty());

    let loop_fire = FireId::new(&TaskId::new());
    let held_err = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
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
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude,claude"),
                    LaunchKnobs::default(),
                ),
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

    let machine_roomy =
        room.write_config("[throttle]\nmax-parallel-automation = 2\nwait-timeout = \"1s\"\n");
    let Preparation::Prepared(prepared_loop) = prepare_layout(
        room.layout_request(
            machine_roomy,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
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
fn held_automated_launch_times_out_naming_hold_before_side_effects() {
    let name = concat!(
        module_path!(),
        "::held_automated_launch_times_out_naming_hold_before_side_effects"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_TIMEOUT", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);
    room.seed_agent(
        "claude",
        "busy-1",
        "busy",
        LaunchLogin::RoomDefault,
        LaunchParams::default(),
    );

    let fire = FireId::new(&TaskId::new());
    let mut layout_interaction = RecordingInteraction::default();
    let err_layout = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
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
        msg.contains("start held for") && msg.contains("1 of 1 agents open"),
        "timeout error must name the hold: {msg}"
    );
    assert!(
        layout_interaction
            .notices
            .iter()
            .any(|line| line.contains("1 of 1 agents open")),
        "hold change must be reported through Interaction: {:?}",
        layout_interaction.notices
    );

    let mut sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "work".into(),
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
        sup_msg.contains("start held for") && sup_msg.contains("1 of 1 agents open"),
        "supervised timeout error must name the hold: {sup_msg}"
    );
    assert!(
        sup_interaction
            .notices
            .iter()
            .any(|line| line.contains("1 of 1 agents open")),
        "supervised hold change must be reported through Interaction: {:?}",
        sup_interaction.notices
    );

    for wt in ["wt-should-not-exist", "wt-sup-should-not-exist"] {
        let path =
            crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, wt).unwrap();
        assert!(!path.exists(), "worktree {wt} must not exist before gate");
    }
    assert_eq!(
        room.store.snapshot_cached().unwrap().agents.len(),
        1,
        "no new store row may be appended when gate times out"
    );
    assert!(
        queue_tickets().is_empty(),
        "timed-out wait leaves no ticket"
    );
}

#[test]
fn multi_provider_account_refuses_before_gate_and_workflow_team_step_gates_once() {
    let name = concat!(
        module_path!(),
        "::multi_provider_account_refuses_before_gate_and_workflow_team_step_gates_once"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_MULTI_PROVIDER", &[]) {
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

    let config_toml = format!(
        "[throttle]\nwait-timeout = \"1s\"\n\n\
         [tiers]\nrouting = \"fallback\"\nsenior = [\"opus\", \"astra\"]\njunior = [\"sol\", \"neon\"]\n\n\
         [accounts.claude.work]\nhome = {:?}\n",
        work_home.display().to_string()
    );
    let machine = room.write_config(&config_toml);
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "work", &machine);
    room.setup_provider("codex", "default", &machine);
    room.setup_provider("antigravity", "default", &machine);
    mark_accounts_logged_out(
        room.store.runtime_paths(),
        &["claude@default", "codex@default"],
    );

    let blocker = write_live_admitted_ticket(&room.repo);
    let err = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest {
                        profile: Some("duo".into()),
                        account: Some("work".parse().unwrap()),
                        ..Default::default()
                    },
                    LaunchKnobs::default(),
                ),
                loop_fire: Some(FireId::new(&TaskId::new())),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("automated --account on a multi-provider team must refuse");
    assert!(
        format!("{err:#}").contains("--account names one provider's account"),
        "unexpected error: {err:#}"
    );
    assert_eq!(
        queue_tickets(),
        vec![blocker.clone()],
        "refused multi-provider --account must fail before entering the start gate"
    );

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
    assert_eq!(wf_room.admit(), Admit::Go);
    assert_eq!(
        queue_tickets(),
        vec![blocker.clone()],
        "WorkflowRoom::admit must not enter the start gate"
    );
    std::fs::remove_file(&blocker).unwrap();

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
            false,
            &crate::harness::workflow_run::StepScope::Doorway,
        )
        .unwrap();
    let Preparation::Prepared(prepared_team) =
        prepare_layout(open_req, &mut RecordingInteraction::default()).unwrap()
    else {
        panic!("expected prepared workflow team step");
    };
    let ticket = read_only_ticket();
    assert_eq!(
        ticket["kinds"],
        serde_json::json!(["antigravity", "claude"])
    );
    assert_eq!(ticket["agents"], 2);
    let PreparedState::Layout(wf_team) = prepared_team.state else {
        panic!("expected layout state for workflow team step");
    };
    let cells: Vec<_> = wf_team.layout.agent_cells().collect();
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0].kind.as_str(), "claude");
    assert_eq!(cells[0].launch.login, None);
    assert_eq!(cells[1].kind.as_str(), "antigravity");
    assert_eq!(cells[1].launch.login, None);
    assert!(wf_team.throttle_turn.is_some());
    drop(wf_team);
    drop(prepared_team.leader_run);
    drop(wf_room);
    assert!(queue_tickets().is_empty());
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
    let machine = room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);

    let blocker = write_live_admitted_ticket(&room.repo);
    for ask in [
        LayoutAsk::Picker {
            spec: Some("claude".into()),
            overrides: LaunchOverrides::default(),
            max_turns: None,
        },
        LayoutAsk::Continue {
            spec: Some("claude".into()),
            overrides: LaunchOverrides::default(),
            max_turns: None,
        },
    ] {
        let _ = prepare_layout(
            room.layout_request(
                machine.clone(),
                LayoutLaunch {
                    ask,
                    loop_fire: Some(FireId::new(&TaskId::new())),
                    ..Default::default()
                },
            ),
            &mut RecordingInteraction::default(),
        )
        .unwrap();
    }
    assert_eq!(
        queue_tickets(),
        vec![blocker.clone()],
        "Selection::Picker and Selection::Cohort must not invoke the start gate"
    );

    let _ = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("term"),
                    LaunchKnobs::default(),
                ),
                loop_fire: Some(FireId::new(&TaskId::new())),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap();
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
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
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
    let machine = room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);

    let mut sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "initial work".into(),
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
    assert_eq!(queue_tickets().len(), 1);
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
        queue_tickets().len(),
        2,
        "verify retry must reuse its reported turn and never write another queue ticket"
    );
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
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("team-a"),
                    LaunchKnobs::default(),
                ),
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
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("team-b"),
                LaunchKnobs::default(),
            ),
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
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "do work".into(),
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
    let machine = room.write_config("[throttle]\nwait-timeout = \"1s\"\n");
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
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo"),
                LaunchKnobs::default(),
            ),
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
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo.builder"),
                LaunchKnobs::default(),
            ),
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
fn existing_worktree_target_feeds_gate_checkout_and_disk_floor() {
    let name = concat!(
        module_path!(),
        "::existing_worktree_target_feeds_gate_checkout_and_disk_floor"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_EXISTING_WT", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("");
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

    let fire = FireId::new(&TaskId::new());
    let prepared = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                loop_fire: Some(fire.clone()),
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
    let layout_checkout =
        std::fs::canonicalize(read_only_ticket()["checkout"].as_str().unwrap()).unwrap();
    assert_eq!(layout_checkout, canonical_wt);
    drop(prepared);
    assert!(queue_tickets().is_empty());

    let mut sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.worktree = Some("existing-wt".into());
    sup_req.existing = true;
    sup_req.loop_fire = Some(fire);
    let prepared_sup = prepare_supervised(
        &sup_req,
        room.supervised_context(machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .unwrap();
    let sup_checkout =
        std::fs::canonicalize(read_only_ticket()["checkout"].as_str().unwrap()).unwrap();
    assert_eq!(sup_checkout, canonical_wt);
    drop(prepared_sup);
    assert!(queue_tickets().is_empty());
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
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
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

    let machine = room.write_config("[throttle]\nwait-timeout = \"1s\"\n");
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
    let blocker = write_live_admitted_ticket(&room.repo);

    let held = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.builder"),
                    LaunchKnobs::default(),
                ),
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

    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.builder"),
                    LaunchKnobs::default(),
                ),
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
    assert_eq!(read_only_ticket()["task"], "nightly");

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
    let blocker = write_live_admitted_ticket(&room.repo);

    let Preparation::Prepared(prepared_stamped) = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.builder"),
                    LaunchKnobs::default(),
                ),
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
fn typed_launch_never_gates() {
    let name = concat!(module_path!(), "::typed_launch_never_gates");
    if !run_isolated(name, "RIMZ_TEST_START_GATE_TYPED_NO_CHECK", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);
    room.seed_agent(
        "claude",
        "busy-1",
        "busy",
        LaunchLogin::RoomDefault,
        LaunchParams::default(),
    );

    let blocker = write_live_admitted_ticket(&room.repo);

    let mut layout_interaction = RecordingInteraction::default();
    let _ = prepare_layout(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut layout_interaction,
    )
    .expect("typed layout launch must not enter the start gate");

    let sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    let mut sup_interaction = RecordingInteraction::default();
    let _ = prepare_supervised(
        &sup_req,
        room.supervised_context(machine),
        None,
        &mut sup_interaction,
    )
    .expect("typed supervised launch must not enter the start gate");

    assert!(
        layout_interaction.notices.is_empty(),
        "typed layout launch must emit no throttle notices: {:?}",
        layout_interaction.notices
    );
    assert!(
        sup_interaction.notices.is_empty(),
        "typed supervised launch must emit no throttle notices: {:?}",
        sup_interaction.notices
    );
    assert_eq!(
        queue_tickets(),
        vec![blocker],
        "typed launches must take no queue ticket"
    );
}

#[test]
fn repo_caller_bare_subagent_resolves_repo_cell_kind() {
    let name = concat!(
        module_path!(),
        "::repo_caller_bare_subagent_resolves_repo_cell_kind"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_REPO_SUBAGENT_RESOLVES",
        &[
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_ID", "parent-repo"),
        ],
    ) {
        return;
    }

    let room = TestRoom::new();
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

    let machine = room.write_config("");
    room.setup_provider("claude", "default", &machine);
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

    let sub_req = SupervisedRunRequest::subagent(
        crate::harness::seat::SeatRequest::for_profile("scout"),
        "inspect".into(),
    );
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
    assert_eq!(read_only_ticket()["kinds"], serde_json::json!(["claude"]));
    let sub_cell = fresh_sub.layout.agent_cells().next().unwrap();
    assert_eq!(sub_cell.kind.as_str(), "claude");
    assert_eq!(sub_cell.launch.profile.as_deref(), Some("~scout"));
    assert_eq!(sub_cell.launch.login, None);
    assert_eq!(fresh_sub.logins, vec![LoginName::default()]);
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
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("forge"),
                LaunchKnobs::default(),
            ),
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
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("solo"),
                LaunchKnobs::default(),
            ),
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

#[test]
fn workflow_team_and_agent_steps_gate_in_kernels_pass_task_hold_cleanly_and_honour_skip() {
    let name = concat!(
        module_path!(),
        "::workflow_team_and_agent_steps_gate_in_kernels_pass_task_hold_cleanly_and_honour_skip"
    );
    let foreign_fire = FireId::new(&TaskId::new());
    if !run_isolated(
        name,
        "RIMZ_TEST_START_GATE_WF_KERNELS",
        &[
            ("RIMZ_LOOP_FIRE", foreign_fire.as_str()),
            ("RIMZ_LOOP_TASK", "foreign-task"),
        ],
    ) {
        return;
    }

    let room = TestRoom::new();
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
    std::fs::write(
        room.rimz_home.join("teams/trio.md"),
        "---\ndescription: Trio\nstages: [Build]\nroles:\n  - profile: lead\n    role: lead\n    owns: [Build]\n  - profile: builder\n    role: b1\n  - profile: builder\n    role: b2\nleader: lead\nlayout: lead,b1,b2\n---\nTrio.\n",
    )
    .unwrap();

    let machine = room.write_config("[throttle]\nmax-parallel-agents = 2\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);

    let fire = FireId::new(&TaskId::new());
    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let mut wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    wf_record.starter = crate::store::workflow_run::Starter::Task {
        task: "nightly-flow".to_owned(),
        fire,
        evidence: None,
        facts: serde_json::Value::Null,
        manual: false,
        booked_by: Vec::new(),
        booked_tier: None,
        on: None,
    };
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);

    let team_allow_obj = serde_json::json!({
        "team": "duo",
        "worktree": "wt-team-allow",
        "prompt": "ship it"
    });
    let agent_allow_obj = serde_json::json!({
        "profile": "lead",
        "worktree": "wt-agent-allow",
        "prompt": "do work"
    });
    let team_obj = serde_json::json!({
        "team": "duo",
        "worktree": "wt-team-held",
        "prompt": "ship it"
    });
    let agent_obj = serde_json::json!({
        "profile": "lead",
        "worktree": "wt-agent-held",
        "prompt": "do work"
    });

    let step_base = room.repo.join("pkg");
    let step_sub = step_base.join("sub");
    std::fs::create_dir_all(&step_sub).unwrap();
    room.trust_dir("claude", "default", &machine, &step_sub);
    let canonical_base = std::fs::canonicalize(&step_base).unwrap();
    let canonical_sub = std::fs::canonicalize(&step_sub).unwrap();

    for (step, block, obj, wt, expect_agents) in [
        (
            1,
            crate::harness::block::BlockName::Team,
            &team_allow_obj,
            "wt-team-allow",
            2,
        ),
        (
            2,
            crate::harness::block::BlockName::Agent,
            &agent_allow_obj,
            "wt-agent-allow",
            1,
        ),
    ] {
        let wt_path =
            crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, wt).unwrap();
        assert!(
            !wt_path.exists(),
            "{}: target worktree must not exist before gating",
            block.as_str()
        );
        assert_eq!(wf_room.admit(), Admit::Go);
        assert!(
            queue_tickets().is_empty(),
            "{}: admit must take no throttle ticket",
            block.as_str()
        );

        let pin = crate::harness::workflow_run::Pin {
            run: wf_run.clone(),
            step,
            attempt: 1,
        };
        let req = wf_room
            .build_open_request_for_test(
                block,
                obj,
                &step_base,
                &pin,
                false,
                &crate::harness::workflow_run::StepScope::Doorway,
            )
            .unwrap();
        let Preparation::Prepared(prepared) =
            prepare_layout(req, &mut RecordingInteraction::default()).unwrap()
        else {
            panic!("{}: expected prepared launch", block.as_str());
        };
        let ticket = read_only_ticket();
        assert_eq!(ticket["kinds"], serde_json::json!(["claude"]));
        assert_eq!(ticket["agents"], expect_agents);
        assert_eq!(
            std::fs::canonicalize(ticket["checkout"].as_str().unwrap()).unwrap(),
            canonical_base
        );
        assert_eq!(ticket["task"], "nightly-flow");
        match &prepared.state {
            PreparedState::Layout(layout) => {
                assert_eq!(block, crate::harness::block::BlockName::Team);
                assert!(layout.throttle_turn.is_some());
            }
            PreparedState::Ready(fresh) => {
                assert_eq!(block, crate::harness::block::BlockName::Agent);
                assert!(fresh.throttle_turn.is_some());
            }
        }
        drop(prepared);
        assert!(
            queue_tickets().is_empty(),
            "{}: dropping unreported prepared launch must remove ticket",
            block.as_str()
        );
    }

    let existing_wt =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "wt-agent-allow")
            .unwrap();
    assert!(existing_wt.is_dir());
    room.trust_dir("claude", "default", &machine, &existing_wt);
    let canonical_existing_wt = std::fs::canonicalize(&existing_wt).unwrap();
    let team_existing_obj = serde_json::json!({
        "team": "duo",
        "worktree": "wt-agent-allow",
        "prompt": "ship it"
    });
    let agent_cwd_obj = serde_json::json!({
        "profile": "lead",
        "cwd": "sub",
        "prompt": "do work"
    });
    for (block, obj, expect_agents, expect_dir) in [
        (
            crate::harness::block::BlockName::Team,
            &team_existing_obj,
            2,
            &canonical_existing_wt,
        ),
        (
            crate::harness::block::BlockName::Agent,
            &agent_allow_obj,
            1,
            &canonical_existing_wt,
        ),
        (
            crate::harness::block::BlockName::Agent,
            &agent_cwd_obj,
            1,
            &canonical_sub,
        ),
    ] {
        let pin = crate::harness::workflow_run::Pin {
            run: wf_run.clone(),
            step: 10,
            attempt: 1,
        };
        let req = wf_room
            .build_open_request_for_test(
                block,
                obj,
                &step_base,
                &pin,
                false,
                &crate::harness::workflow_run::StepScope::Doorway,
            )
            .unwrap();
        let prepared = prepare_layout(req, &mut RecordingInteraction::default()).unwrap();
        let ticket = read_only_ticket();
        assert_eq!(ticket["kinds"], serde_json::json!(["claude"]));
        assert_eq!(ticket["agents"], expect_agents);
        assert_eq!(
            std::fs::canonicalize(ticket["checkout"].as_str().unwrap()).unwrap(),
            *expect_dir,
            "{}: existing worktree or launch cwd must win over step base: {ticket}",
            block.as_str()
        );
        assert_eq!(ticket["task"], "nightly-flow");
        drop(prepared);
        assert!(queue_tickets().is_empty());
    }

    let hand_run = WorkflowRunId::new();
    let hand_paths = room.store.paths().workflow_run(&hand_run);
    std::fs::create_dir_all(&hand_paths.home).unwrap();
    let hand_record = crate::store::workflow_run::Record::sample(hand_run.clone(), &room.repo);
    std::fs::write(
        &hand_paths.record,
        serde_json::to_vec(&hand_record).unwrap(),
    )
    .unwrap();
    let hand_room = WorkflowRoom::new(room.store.paths(), &hand_run);
    for (block, obj) in [
        (crate::harness::block::BlockName::Team, &team_allow_obj),
        (crate::harness::block::BlockName::Agent, &agent_allow_obj),
    ] {
        let pin = crate::harness::workflow_run::Pin {
            run: hand_run.clone(),
            step: 1,
            attempt: 1,
        };
        let req = hand_room
            .build_open_request_for_test(
                block,
                obj,
                &room.repo,
                &pin,
                false,
                &crate::harness::workflow_run::StepScope::Doorway,
            )
            .unwrap();
        let prepared = prepare_layout(req, &mut RecordingInteraction::default()).unwrap();
        let ticket = read_only_ticket();
        assert_eq!(
            ticket["task"],
            "",
            "{}: a run no task started must not take the pass's ambient task as its own: {ticket}",
            block.as_str()
        );
        drop(prepared);
        assert!(queue_tickets().is_empty());
    }

    let blocker = write_live_admitted_ticket(&room.repo);
    for (step, block, obj, wt) in [
        (
            3,
            crate::harness::block::BlockName::Team,
            &team_obj,
            "wt-team-held",
        ),
        (
            4,
            crate::harness::block::BlockName::Agent,
            &agent_obj,
            "wt-agent-held",
        ),
    ] {
        let pin = crate::harness::workflow_run::Pin {
            run: wf_run.clone(),
            step,
            attempt: 1,
        };
        let outcome = wf_room.launch(
            block,
            obj,
            &room.repo,
            &pin,
            false,
            &crate::harness::workflow_run::StepScope::Doorway,
            None,
        );
        assert!(
            matches!(
                outcome,
                Launched::Held {
                    kind: Some(crate::ids::HoldKind::Queue),
                    ..
                }
            ),
            "{}: expected Held(Queue), got {outcome:?}",
            block.as_str()
        );
        let wt_path =
            crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, wt).unwrap();
        assert!(
            !wt_path.exists(),
            "{}: held launch must not create worktree",
            block.as_str()
        );
        assert!(
            room.store.snapshot_cached().unwrap().agents.is_empty(),
            "{}: held launch must write no agent row",
            block.as_str()
        );
        assert!(
            crate::harness::run::list(room.store.paths())
                .unwrap()
                .is_empty(),
            "{}: held launch must write no run record",
            block.as_str()
        );
        assert_eq!(
            queue_tickets(),
            vec![blocker.clone()],
            "{}: held launch must leave no ticket",
            block.as_str()
        );
    }
    std::fs::remove_file(&blocker).unwrap();

    let trio_obj = serde_json::json!({
        "team": "trio",
        "worktree": "wt-trio-oversized",
        "prompt": "ship big"
    });
    let oversized_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 5,
        attempt: 1,
    };
    let oversized = wf_room.launch(
        crate::harness::block::BlockName::Team,
        &trio_obj,
        &room.repo,
        &oversized_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(oversized, Launched::Refused(ref reason) if reason.contains("max-parallel-agents")),
        "oversized team step must refuse, not hold: {oversized:?}"
    );

    let blocker = write_live_admitted_ticket(&room.repo);
    for (step, block, obj) in [
        (6, crate::harness::block::BlockName::Team, &trio_obj),
        (7, crate::harness::block::BlockName::Agent, &agent_obj),
    ] {
        let pin = crate::harness::workflow_run::Pin {
            run: wf_run.clone(),
            step,
            attempt: 1,
        };
        let req = wf_room
            .build_open_request_for_test(
                block,
                obj,
                &room.repo,
                &pin,
                true,
                &crate::harness::workflow_run::StepScope::Doorway,
            )
            .unwrap();
        let Preparation::Prepared(prepared) =
            prepare_layout(req, &mut RecordingInteraction::default()).unwrap_or_else(|err| {
                panic!(
                    "{}: skip_capacity must pass holds and oversized: {err:#}",
                    block.as_str()
                )
            })
        else {
            panic!("{}: expected prepared skip launch", block.as_str());
        };
        assert_eq!(
            queue_tickets().len(),
            2,
            "{}: skip launch must take its turn behind blocker",
            block.as_str()
        );
        drop(prepared);
        assert_eq!(queue_tickets(), vec![blocker.clone()]);
    }
}

#[test]
fn automated_supervised_unsupported_max_turns_refuses_before_gate() {
    let name = concat!(
        module_path!(),
        "::automated_supervised_unsupported_max_turns_refuses_before_gate"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_MAX_TURNS_PRE_GATE", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("codex", "default", &machine);

    let blocker = write_live_admitted_ticket(&room.repo);
    let mut seat = crate::harness::seat::SeatRequest::for_profile("codex");
    seat.max_turns = Some(3);
    let mut sup_req = SupervisedRunRequest::new(
        seat,
        "work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.loop_task = Some("nightly".into());
    sup_req.loop_fire = Some(FireId::new(&TaskId::new()));
    let mut interaction = RecordingInteraction::default();
    let err = prepare_supervised(
        &sup_req,
        room.supervised_context(machine),
        None,
        &mut interaction,
    )
    .err()
    .expect("automated supervised launch with unsupported --max-turns must refuse before gate");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("--max-turns"),
        "expected unsupported --max-turns refusal before throttle wait, got: {msg}"
    );
    assert!(
        !interaction
            .notices
            .iter()
            .any(|line| line.contains("waiting to start")),
        "refusal before gate must not wait on throttle: {:?}",
        interaction.notices
    );
    assert_eq!(
        queue_tickets(),
        vec![blocker],
        "refusal before gate must write no queue ticket"
    );
}

#[test]
fn workflow_agent_step_refuses_multi_cell_layout_with_require_one_seat() {
    let name = concat!(
        module_path!(),
        "::workflow_agent_step_refuses_multi_cell_layout_with_require_one_seat"
    );
    if !run_isolated(name, "RIMZ_TEST_START_GATE_WF_ONE_SEAT", &[]) {
        return;
    }

    let room = TestRoom::new();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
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
    let machine = room.write_config("[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n");
    room.setup_provider("claude", "default", &machine);

    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);

    let blocker = write_live_admitted_ticket(&room.repo);
    let pin = crate::harness::workflow_run::Pin {
        run: wf_run,
        step: 1,
        attempt: 1,
    };
    let req = wf_room
        .build_open_request_for_test(
            crate::harness::block::BlockName::Agent,
            &serde_json::json!({
                "profile": "lead,builder",
                "prompt": "do work"
            }),
            &room.repo,
            &pin,
            false,
            &crate::harness::workflow_run::StepScope::Doorway,
        )
        .unwrap();
    let err = prepare_layout(req, &mut RecordingInteraction::default())
        .err()
        .expect("workflow agent step on a two-cell layout must refuse");
    assert!(
        err.chain().any(|cause| matches!(
            cause.downcast_ref::<crate::harness::call::SeatRefusal>(),
            Some(crate::harness::call::SeatRefusal::Layout { spec }) if spec == "lead,builder"
        )),
        "expected SeatRefusal::Layout from require_one_seat, got: {err:#}"
    );
    assert_eq!(
        queue_tickets(),
        vec![blocker],
        "refused multi-cell workflow agent step must write no queue ticket"
    );
}

struct FakeGateClock {
    start_ms: u64,
    now_ms: std::sync::atomic::AtomicU64,
    sleeps: std::sync::Mutex<Vec<Duration>>,
}

impl FakeGateClock {
    fn now() -> Self {
        Self::at(crate::utils::time::unix_now_ms())
    }

    fn at(start_ms: u64) -> Self {
        Self {
            start_ms,
            now_ms: std::sync::atomic::AtomicU64::new(start_ms),
            sleeps: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.now_ms
            .load(std::sync::atomic::Ordering::SeqCst)
            .saturating_sub(self.start_ms)
    }

    fn sleep_count(&self) -> usize {
        self.sleeps.lock().unwrap().len()
    }

    fn advance_ms(&self, delta: u64) {
        self.now_ms
            .fetch_add(delta, std::sync::atomic::Ordering::SeqCst);
    }
}

impl GateClock for FakeGateClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
        let delta = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.now_ms
            .fetch_add(delta, std::sync::atomic::Ordering::SeqCst);
    }
}

fn throttle_config_from_toml(body: &str) -> crate::config::ThrottleConfig {
    let full = format!("[throttle]\n{body}");
    let cfg: crate::config::MachineConfig = toml::from_str(&full).unwrap();
    cfg.throttle
}

#[test]
fn attempt_loop_retries_until_holds_clear_and_reports_hold_changes() {
    let throttle = throttle_config_from_toml("stagger = '2s'\nwait-timeout = '10s'\n");
    let clock = FakeGateClock::at(1_700_000_000_000);
    let mut interaction = RecordingInteraction::default();
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "nightly",
        automation_stamped: true,
        skip_capacity: false,
    };
    let mut seen_times = Vec::new();
    let mut attempts = 0usize;
    let (winning_attempt, admitted) = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut interaction,
        &clock,
        None,
        |_cfg, call| {
            let AdmissionCall::AutomatedShot {
                request,
                gives_up_ms,
            } = call
            else {
                panic!("expected automated single-shot call with deadline");
            };
            assert_eq!(gives_up_ms, 1_700_000_010_000);
            assert_eq!(request.groups, &[(AgentKind::new_unchecked("claude"), 1)]);
            let elapsed = clock.elapsed_ms();
            if elapsed < 2_000 {
                Ok(AdmissionResult::Held {
                    kind: HoldKind::Queue,
                    text: "queued: 1 start ahead".to_owned(),
                })
            } else if elapsed < 3_500 {
                let secs = (3_500 - elapsed).div_ceil(1_000);
                Ok(AdmissionResult::Held {
                    kind: HoldKind::Stagger,
                    text: format!("next start in {secs}s"),
                })
            } else {
                Ok(AdmissionResult::Admitted(AdmittedStart::default()))
            }
        },
        |now, _| {
            attempts += 1;
            seen_times.push(now.as_millisecond());
            Ok(AttemptStep::Ready {
                value: attempts,
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("attempt loop must admit once queue and stagger clear");

    assert_eq!(clock.elapsed_ms(), 3_500);
    assert_eq!(attempts, 8, "attempt closure must run once per poll");
    assert_eq!(
        winning_attempt, 8,
        "winning attempt's value must be returned without re-resolving after admission"
    );
    assert_eq!(
        seen_times,
        (0..8)
            .map(|step| 1_700_000_000_000 + step * 500)
            .collect::<Vec<_>>()
    );
    assert!(admitted.turn.is_none());
    assert_eq!(
        interaction.notices,
        vec![
            "rimz: waiting to start: queued: 1 start ahead".to_owned(),
            "rimz: waiting to start: next start in 2s".to_owned(),
        ],
        "must report hold changes while collapsing repeated holds and stagger ticks"
    );
}

#[test]
fn attempt_loop_fails_at_wait_timeout_naming_the_last_hold() {
    let throttle = throttle_config_from_toml("wait-timeout = '3s'\n");
    let clock = FakeGateClock::now();
    let mut interaction = RecordingInteraction::default();
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };

    let err = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut interaction,
        &clock,
        None,
        |_cfg, _call| {
            Ok(AdmissionResult::Held {
                kind: HoldKind::Queue,
                text: "queued: 1 start ahead".to_owned(),
            })
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("must time out when hold never clears");

    assert_eq!(clock.elapsed_ms(), 3_000);
    let throttle_err = err
        .downcast_ref::<crate::harness::throttle::ThrottleError>()
        .expect("timeout must return ThrottleError::TimedOut");
    assert!(
        matches!(
            throttle_err,
            crate::harness::throttle::ThrottleError::TimedOut {
                waited,
                kind: Some(HoldKind::Queue),
                hold,
            } if *waited == Duration::from_secs(3) && hold == "queued: 1 start ahead"
        ),
        "unexpected timeout error: {throttle_err:?}"
    );
    assert_eq!(
        throttle_err.to_string(),
        "start held for 3s: queued: 1 start ahead"
    );
    assert_eq!(
        interaction.notices,
        vec!["rimz: waiting to start: queued: 1 start ahead".to_owned()]
    );
}

#[test]
fn attempt_loop_refuses_hard_throttle_errors_at_once() {
    let throttle = throttle_config_from_toml("max-parallel-agents = 2\nwait-timeout = '4m'\n");
    let clock = FakeGateClock::now();
    let mut interaction = RecordingInteraction::default();
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };

    let err = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut interaction,
        &clock,
        None,
        |_cfg, _call| {
            Err(crate::harness::throttle::ThrottleError::Oversized {
                agents: 3,
                key: "max-parallel-agents",
                cap: 2,
                fix: "raise it in ~/.rimz/config.toml".into(),
            })
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 3)],
                }),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("oversized start must fail at once");

    assert!(
        matches!(
            err.downcast_ref::<crate::harness::throttle::ThrottleError>(),
            Some(crate::harness::throttle::ThrottleError::Oversized { .. })
        ),
        "expected Oversized, got: {err:?}"
    );
    assert_eq!(clock.elapsed_ms(), 0, "hard errors must never sleep");
    assert_eq!(clock.sleep_count(), 0);
    assert!(interaction.notices.is_empty());
}

#[test]
fn attempt_loop_handles_non_machine_holds_by_start_class() {
    let throttle = throttle_config_from_toml("wait-timeout = '2s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };

    let clock = FakeGateClock::at(1_700_000_000_000);
    let mut interaction = RecordingInteraction::default();
    let mut admit_calls = 0usize;
    let (value, admitted) = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut interaction,
        &clock,
        None,
        |_cfg, _call| {
            admit_calls += 1;
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |now, _| {
            if now.as_millisecond() < 1_700_000_001_000 {
                Ok(AttemptStep::Hold {
                    reason: "policy.js: maintenance window".to_owned(),
                    key: "maint".to_owned(),
                    traces: Vec::new(),
                })
            } else {
                Ok(AttemptStep::Ready {
                    value: "ready-at-1s",
                    admission: Some(MachineAdmission {
                        checkout: PathBuf::from("/repo"),
                        groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                    }),
                    reservations: Vec::new(),
                    limits: Vec::new(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: Vec::new(),
                })
            }
        },
    )
    .expect("typed launch must succeed once non-machine hold clears");
    assert_eq!(value, "ready-at-1s");
    assert!(admitted.turn.is_none());
    assert_eq!(
        admit_calls, 0,
        "typed launch must never call machine admission"
    );
    assert_eq!(clock.elapsed_ms(), 1_000);
    assert_eq!(
        interaction.notices,
        vec!["rimz: waiting to start: policy.js: maintenance window".to_owned()]
    );

    let clock_to = FakeGateClock::now();
    let mut interaction_to = RecordingInteraction::default();
    let err = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut interaction_to,
        &clock_to,
        None,
        |_cfg, _call| panic!("typed launch must never call machine admission"),
        |_now, _| {
            Ok::<AttemptStep<()>, AttemptError>(AttemptStep::Hold {
                reason: "policy.js: still closed".to_owned(),
                key: "maint".to_owned(),
                traces: Vec::new(),
            })
        },
    )
    .expect_err("typed launch must time out when non-machine hold persists");
    assert_eq!(clock_to.elapsed_ms(), 2_000);
    assert_eq!(
        err.to_string(),
        "start held for 2s: policy.js: still closed"
    );
    assert!(matches!(
        err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::HoldTimeout {
            waited,
            hold,
            key,
        }) if *waited == Duration::from_secs(2)
            && hold == "policy.js: still closed"
            && key == "maint"
    ));

    let clock_wf = FakeGateClock::now();
    let mut interaction_wf = RecordingInteraction::default();
    let err_wf = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut interaction_wf,
        &clock_wf,
        None,
        |_cfg, _call| panic!("held workflow attempt must not call machine admission"),
        |_now, _| {
            Ok::<AttemptStep<()>, AttemptError>(AttemptStep::Hold {
                reason: "policy.js: hold step".to_owned(),
                key: "wf-maint".to_owned(),
                traces: Vec::new(),
            })
        },
    )
    .expect_err("workflow step must surface typed middleware hold immediately");
    assert_eq!(clock_wf.elapsed_ms(), 0);
    assert!(
        err_wf
            .downcast_ref::<crate::harness::throttle::ThrottleError>()
            .is_none(),
        "workflow middleware hold must map to MiddlewareError::Hold, not ThrottleError::Held"
    );
    assert!(matches!(
        err_wf.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::Hold { reason, key })
            if reason == "policy.js: hold step" && key == "wf-maint"
    ));
    assert_eq!(err_wf.to_string(), "policy.js: hold step");
}

#[test]
fn attempt_loop_workflow_step_machine_hold_and_bypass_follow_single_shot_rules() {
    let throttle = throttle_config_from_toml("wait-timeout = '5s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "wf-task",
        automation_stamped: true,
        skip_capacity: false,
    };

    let clock = FakeGateClock::now();
    let mut interaction = RecordingInteraction::default();
    let err = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut interaction,
        &clock,
        None,
        |_cfg, call| {
            assert!(matches!(
                call,
                AdmissionCall::WorkflowOnce { skip: false, .. }
            ));
            Err(crate::harness::throttle::ThrottleError::Held {
                kind: Some(HoldKind::MachineCap),
                hold: "1 of 1 agents open".to_owned(),
            })
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("workflow step machine hold must propagate ThrottleError::Held");
    assert_eq!(clock.elapsed_ms(), 0);
    assert!(matches!(
        err.downcast_ref::<crate::harness::throttle::ThrottleError>(),
        Some(crate::harness::throttle::ThrottleError::Held {
            kind: Some(HoldKind::MachineCap),
            hold,
        }) if hold == "1 of 1 agents open"
    ));

    let clock_bypass = FakeGateClock::now();
    let mut interaction_bypass = RecordingInteraction::default();
    let (val, admitted) = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut interaction_bypass,
        &clock_bypass,
        None,
        |_cfg, _call| panic!("bypassed admission must not call machine admitter"),
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: "reconcile-only",
                admission: None,
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("bypassed admission must succeed immediately");
    assert_eq!(val, "reconcile-only");
    assert!(admitted.turn.is_none());
    assert_eq!(clock_bypass.elapsed_ms(), 0);
}

#[test]
fn attempt_loop_re_evaluated_ready_past_deadline_times_out_naming_last_hold() {
    let throttle = throttle_config_from_toml("wait-timeout = '2s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "loop-task",
        automation_stamped: false,
        skip_capacity: false,
    };

    let clock_typed = FakeGateClock::now();
    let mut interaction_typed = RecordingInteraction::default();
    let mut typed_attempts = 0usize;
    let err_typed = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut interaction_typed,
        &clock_typed,
        None,
        |_cfg, _call| panic!("typed launch must not call machine admission"),
        |_now, _| {
            typed_attempts += 1;
            if typed_attempts == 1 {
                Ok(AttemptStep::Hold {
                    reason: "policy.js: maintenance".to_owned(),
                    key: "maint".to_owned(),
                    traces: Vec::new(),
                })
            } else {
                clock_typed.advance_ms(2_000);
                Ok(AttemptStep::Ready {
                    value: "late-ready",
                    admission: Some(MachineAdmission {
                        checkout: PathBuf::from("/repo"),
                        groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                    }),
                    reservations: Vec::new(),
                    limits: Vec::new(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: Vec::new(),
                })
            }
        },
    )
    .expect_err("typed launch turning ready past wait-timeout after a hold must time out");
    assert_eq!(
        err_typed.to_string(),
        "start held for 2s: policy.js: maintenance"
    );
    assert!(matches!(
        err_typed.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::HoldTimeout {
            hold,
            key,
            ..
        }) if hold == "policy.js: maintenance" && key == "maint"
    ));

    let clock_auto = FakeGateClock::now();
    let mut interaction_auto = RecordingInteraction::default();
    let mut auto_attempts = 0usize;
    let mut admit_calls = 0usize;
    let err_auto = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut interaction_auto,
        &clock_auto,
        None,
        |_cfg, _call| {
            admit_calls += 1;
            Ok(AdmissionResult::Held {
                kind: HoldKind::Capacity,
                text: "wait deadline reached".to_owned(),
            })
        },
        |_now, _| {
            auto_attempts += 1;
            if auto_attempts == 1 {
                Ok(AttemptStep::Hold {
                    reason: "policy.js: maintenance".to_owned(),
                    key: "maint".to_owned(),
                    traces: Vec::new(),
                })
            } else {
                clock_auto.advance_ms(2_000);
                Ok(AttemptStep::Ready {
                    value: "late-ready",
                    admission: Some(MachineAdmission {
                        checkout: PathBuf::from("/repo"),
                        groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                    }),
                    reservations: Vec::new(),
                    limits: Vec::new(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: Vec::new(),
                })
            }
        },
    )
    .expect_err("automated launch turning ready past wait-timeout must keep last middleware hold");
    assert_eq!(
        admit_calls, 0,
        "expired re-evaluated ready must time out before calling machine admission"
    );
    assert_eq!(
        err_auto.to_string(),
        "start held for 2s: policy.js: maintenance"
    );
    assert!(matches!(
        err_auto.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::HoldTimeout {
            hold,
            key,
            ..
        }) if hold == "policy.js: maintenance" && key == "maint"
    ));
}

#[test]
fn attempt_loop_machine_log_records_ready_on_admit_error_deadline_and_machine_hold_once() {
    use crate::harness::middleware::{
        EvalTrace, LogEntry, PlanFields, PlanReadiness, TraceMiddleware, TraceOutcome, TracePlan,
    };
    use crate::launcher::middleware::{
        AttemptMiddlewareLogger, MiddlewareLogRecord, SeatTraceEntry,
    };

    let throttle = throttle_config_from_toml("wait-timeout = '2s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "loop-task",
        automation_stamped: false,
        skip_capacity: false,
    };
    let workspace_id = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let mw_file = PathBuf::from("/mw/policy.js");
    let logged_ready = |msg: &str| {
        vec![SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: EvalTrace {
                chain: vec![TraceMiddleware {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                }],
                next_calls: Vec::new(),
                result: TraceOutcome::Plan {
                    plan: Box::new(TracePlan {
                        request: crate::harness::seat::SeatRequest::for_profile("claude"),
                        fields: PlanFields {
                            kind: "claude".to_owned(),
                            harness: "claude".to_owned(),
                            model: Some("sonnet".to_owned()),
                            tier: None,
                            account: "claude@default".to_owned(),
                            mode: Some("ask".to_owned()),
                            isolation: "host".to_owned(),
                            budget: None,
                            readiness: PlanReadiness::Yes,
                            passes: Vec::new(),
                            read_at: None,
                        },
                        notes: Vec::new(),
                        labels: Default::default(),
                        limits: Vec::new(),
                    }),
                },
                logs: vec![LogEntry {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                    message: msg.to_owned(),
                    next_call: None,
                    returned: true,
                }],
                facts: Vec::new(),
            },
        }]
    };
    let hold_traces = || {
        vec![SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: EvalTrace {
                chain: vec![TraceMiddleware {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                }],
                next_calls: Vec::new(),
                result: TraceOutcome::Hold {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                    reason: "maintenance".to_owned(),
                    key: "maint".to_owned(),
                },
                logs: Vec::new(),
                facts: Vec::new(),
            },
        }]
    };
    let read_log = |path: &Path| -> Vec<MiddlewareLogRecord> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<MiddlewareLogRecord>(line).unwrap())
            .collect()
    };
    let admission = || {
        Some(MachineAdmission {
            checkout: PathBuf::from("/repo"),
            groups: vec![(AgentKind::new_unchecked("claude"), 1)],
        })
    };

    let dir = tempfile::tempdir().unwrap();

    let admit_err_log = dir.path().join("admit-err.jsonl");
    let mut logger = AttemptMiddlewareLogger::new(
        workspace_id.clone(),
        PathBuf::from("/repo"),
        "automated",
        None,
    )
    .with_path(admit_err_log.clone());
    let err = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        Some(&mut logger),
        |_cfg, _call| {
            Err(ThrottleError::Oversized {
                agents: 3,
                key: "max-parallel-agents",
                cap: 2,
                fix: "raise it in ~/.rimz/config.toml".into(),
            })
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: admission(),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: logged_ready("before admit error"),
            })
        },
    )
    .expect_err("oversized admit must fail");
    assert!(matches!(
        err.downcast_ref::<ThrottleError>(),
        Some(ThrottleError::Oversized { .. })
    ));
    let records = read_log(&admit_err_log);
    assert_eq!(
        records.len(),
        1,
        "admit error must still log accepted trace: {records:#?}"
    );
    assert_eq!(
        records[0].trace.as_ref().unwrap().logs[0].message,
        "before admit error"
    );

    let deadline_log = dir.path().join("deadline.jsonl");
    let clock_deadline = FakeGateClock::now();
    let mut logger =
        AttemptMiddlewareLogger::new(workspace_id.clone(), PathBuf::from("/repo"), "typed", None)
            .with_path(deadline_log.clone());
    let mut deadline_attempts = 0usize;
    let _ = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &clock_deadline,
        Some(&mut logger),
        |_cfg, _call| panic!("typed launch does not call admit"),
        |_now, _| {
            deadline_attempts += 1;
            if deadline_attempts == 1 {
                Ok(AttemptStep::Hold {
                    reason: "maintenance".to_owned(),
                    key: "maint".to_owned(),
                    traces: hold_traces(),
                })
            } else {
                clock_deadline.advance_ms(2_000);
                Ok(AttemptStep::Ready {
                    value: (),
                    admission: admission(),
                    reservations: Vec::new(),
                    limits: Vec::new(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: logged_ready("late ready"),
                })
            }
        },
    )
    .expect_err("ready past deadline must time out");
    let records = read_log(&deadline_log);
    assert_eq!(
        records.len(),
        2,
        "deadline return in Ready arm must record the accepted trace: {records:#?}"
    );
    assert!(matches!(
        records[0].trace.as_ref().unwrap().result,
        TraceOutcome::Hold { .. }
    ));
    assert_eq!(
        records[1].trace.as_ref().unwrap().logs[0].message,
        "late ready"
    );

    let timeout_log = dir.path().join("machine-hold-timeout.jsonl");
    let mut logger = AttemptMiddlewareLogger::new(
        workspace_id.clone(),
        PathBuf::from("/repo"),
        "automated",
        None,
    )
    .with_path(timeout_log.clone());
    let mut timeout_attempts = 0usize;
    let err = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        Some(&mut logger),
        |_cfg, _call| {
            Ok(AdmissionResult::Held {
                kind: HoldKind::Capacity,
                text: "at cap".to_owned(),
            })
        },
        |_now, _| {
            timeout_attempts += 1;
            Ok(AttemptStep::Ready {
                value: (),
                admission: admission(),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: logged_ready("held on capacity"),
            })
        },
    )
    .expect_err("persistent machine hold must time out");
    assert!(matches!(
        err.downcast_ref::<ThrottleError>(),
        Some(ThrottleError::TimedOut { .. })
    ));
    assert!(timeout_attempts >= 3);
    let records = read_log(&timeout_log);
    assert_eq!(
        records.len(),
        1,
        "machine hold to timeout must write one accepted record, not zero or one per retry: {records:#?}"
    );

    let retry_ok_log = dir.path().join("machine-hold-then-ok.jsonl");
    let mut logger = AttemptMiddlewareLogger::new(
        workspace_id.clone(),
        PathBuf::from("/repo"),
        "automated",
        None,
    )
    .with_path(retry_ok_log.clone());
    let retry_attempts = std::cell::Cell::new(0usize);
    let ((), admitted) = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        Some(&mut logger),
        |_cfg, _call| {
            if retry_attempts.get() < 3 {
                Ok(AdmissionResult::Held {
                    kind: HoldKind::Capacity,
                    text: "at cap".to_owned(),
                })
            } else {
                Ok(AdmissionResult::Admitted(AdmittedStart::default()))
            }
        },
        |_now, _| {
            retry_attempts.set(retry_attempts.get() + 1);
            Ok(AttemptStep::Ready {
                value: (),
                admission: admission(),
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: logged_ready("retry ok"),
            })
        },
    )
    .expect("machine hold clearing must succeed");
    assert!(admitted.turn.is_none());
    assert_eq!(retry_attempts.get(), 3);
    let records = read_log(&retry_ok_log);
    assert_eq!(
        records.len(),
        1,
        "machine-held retries then success must write one accepted record: {records:#?}"
    );

    let interleaved_log = dir.path().join("interleaved-hold.jsonl");
    let mut logger =
        AttemptMiddlewareLogger::new(workspace_id, PathBuf::from("/repo"), "automated", None)
            .with_path(interleaved_log.clone());
    let interleaved_attempts = std::cell::Cell::new(0usize);
    let _ = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        Some(&mut logger),
        |_cfg, _call| {
            if interleaved_attempts.get() == 1 {
                Ok(AdmissionResult::Held {
                    kind: HoldKind::Capacity,
                    text: "at cap".to_owned(),
                })
            } else {
                Ok(AdmissionResult::Admitted(AdmittedStart::default()))
            }
        },
        |_now, _| {
            let n = interleaved_attempts.get() + 1;
            interleaved_attempts.set(n);
            match n {
                1 => Ok(AttemptStep::Ready {
                    value: (),
                    admission: admission(),
                    reservations: Vec::new(),
                    limits: Vec::new(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: logged_ready("first accept"),
                }),
                2 => Ok(AttemptStep::Hold {
                    reason: "maintenance".to_owned(),
                    key: "maint".to_owned(),
                    traces: hold_traces(),
                }),
                _ => Ok(AttemptStep::Ready {
                    value: (),
                    admission: admission(),
                    reservations: Vec::new(),
                    limits: Vec::new(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: logged_ready("second accept"),
                }),
            }
        },
    )
    .expect("interleaved middleware hold clearing must succeed");
    let records = read_log(&interleaved_log);
    assert_eq!(
        records.len(),
        3,
        "intervening middleware hold must reset accepted dedupe: {records:#?}"
    );
    assert_eq!(
        records[0].trace.as_ref().unwrap().logs[0].message,
        "first accept"
    );
    assert!(matches!(
        records[1].trace.as_ref().unwrap().result,
        TraceOutcome::Hold { .. }
    ));
    assert_eq!(
        records[2].trace.as_ref().unwrap().logs[0].message,
        "second accept"
    );
}

#[test]
fn middleware_rewriting_model_harness_and_isolation_launches_rewritten_seat_and_prints_one_change_line()
 {
    let name = concat!(
        module_path!(),
        "::middleware_rewriting_model_harness_and_isolation_launches_rewritten_seat_and_prints_one_change_line"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_REWRITE_SEAT", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_middleware(
        "rewrite",
        r#"
        export default function (req, ctx, next) {
            if (ctx.origin !== "typed") {
                return reject("expected typed origin, got " + ctx.origin);
            }
            const plan = next({
                ...req,
                harness: "codex",
                model: "gpt-5.4",
                isolation: "sandbox",
            });
            if (plan.harness !== "codex" || plan.model !== "gpt-5.4" || plan.isolation !== "sandbox") {
                return reject("unexpected plan: " + JSON.stringify(plan));
            }
            return plan;
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"rewrite\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap() else {
        panic!("expected prepared layout");
    };
    let change_lines: Vec<&String> = interaction
        .notices
        .iter()
        .filter(|line| line.contains("middleware changed"))
        .collect();
    assert_eq!(
        change_lines.len(),
        1,
        "expected exactly one change notice line, got notices: {:?}",
        interaction.notices
    );
    let line = change_lines[0];
    assert!(
        line.contains("claude")
            && line.contains("harness")
            && line.contains("codex")
            && line.contains("model")
            && line.contains("gpt-5.4")
            && line.contains("isolation")
            && line.contains("sandbox"),
        "change line must name seat, harness, model, and isolation: {line}"
    );

    let outcome = crate::launcher::execute(*prepared, &mut interaction).unwrap();
    assert!(
        matches!(outcome, crate::launcher::LaunchOutcome::Opened(_)),
        "expected opened outcome"
    );
    let agents = room.store.snapshot_cached().unwrap().agents;
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].kind.as_str(), "codex");
    assert_eq!(agents[0].model.as_deref(), Some("gpt-5.4"));
    assert_eq!(agents[0].isolation, Some(crate::config::Isolation::Sandbox));
}

#[test]
fn middleware_sets_seat_one_account_on_mixed_provider_team_and_stamps_both_logins() {
    let name = concat!(
        module_path!(),
        "::middleware_sets_seat_one_account_on_mixed_provider_team_and_stamps_both_logins"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_MIXED_TEAM_ACCOUNT", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    let claude_personal_home = room.rimz_home.join("claude-personal");
    let work_home = room.rimz_home.join("codex-work");
    std::fs::create_dir_all(&claude_personal_home).unwrap();
    std::fs::create_dir_all(&work_home).unwrap();
    room.write_middleware(
        "team-account",
        r#"
        export default function (req, ctx, next) {
            if (ctx.launch.team !== "duo" || ctx.launch.seats.length !== 2) {
                return reject("bad team ctx: " + JSON.stringify(ctx.launch));
            }
            if (ctx.seat.index === 0) {
                if (req.profile !== "duo.lead" || ctx.seat.role !== "lead") {
                    return reject("unexpected seat 0: " + req.profile + "/" + ctx.seat.role);
                }
                if (ctx.launch.seats[0].plan !== null || ctx.launch.seats[1].plan !== null) {
                    return reject("expected null plans on seat 0");
                }
                return next(req);
            }
            if (req.profile !== "duo.worker" || ctx.seat.role !== "worker") {
                return reject("unexpected seat 1: " + req.profile + "/" + ctx.seat.role);
            }
            if (
                !ctx.launch.seats[0].plan
                || ctx.launch.seats[0].plan.kind !== "claude"
                || ctx.launch.seats[0].plan.account !== "personal"
            ) {
                return reject("expected seat 0 plan on seat 1: " + JSON.stringify(ctx.launch.seats[0]));
            }
            if (ctx.launch.seats[1].plan !== null) {
                return reject("expected seat 1 plan still null");
            }
            const plan = next({ ...req, account: "work" });
            if (plan.account !== "work") {
                return reject("expected work account in plan, got " + plan.account);
            }
            return plan;
        }
        "#,
    );
    room.write_duo_team();
    let config = format!(
        r#"
[accounts.claude.personal]
home = {:?}

[accounts.codex.work]
home = {:?}

[middleware]
launch = ["team-account"]
"#,
        claude_personal_home, work_home
    );
    let machine = room.write_config(&config);
    room.store
        .switch_room_login(
            &room.workspace,
            &AgentKind::new_unchecked("claude"),
            &"personal".parse().unwrap(),
        )
        .unwrap();
    room.setup_provider("claude", "personal", &machine);
    room.setup_provider("codex", "default", &machine);
    room.setup_provider("codex", "work", &machine);

    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut interaction,
    )
    .unwrap() else {
        panic!("expected prepared team layout");
    };
    if let PreparedState::Layout(ref fresh) = prepared.state {
        assert_eq!(
            fresh
                .preflighted_logins
                .iter()
                .map(|login| login.as_str())
                .collect::<Vec<_>>(),
            vec!["personal", "work"]
        );
    } else {
        panic!("expected fresh layout preparation");
    }
    let outcome = crate::launcher::execute(*prepared, &mut interaction).unwrap();
    assert!(
        matches!(outcome, crate::launcher::LaunchOutcome::Opened(_)),
        "expected opened team outcome"
    );
    let agents = room.store.snapshot_cached().unwrap().agents;
    assert_eq!(agents.len(), 2);
    let claude = agents
        .iter()
        .find(|agent| agent.kind.as_str() == "claude")
        .expect("claude seat");
    let codex = agents
        .iter()
        .find(|agent| agent.kind.as_str() == "codex")
        .expect("codex seat");
    assert_eq!(
        claude.login.as_ref().map(|login| login.as_str()),
        Some("personal"),
        "seat 0 must stamp its room login: {claude:?}"
    );
    assert_eq!(
        codex.login.as_ref().map(|login| login.as_str()),
        Some("work"),
        "seat 1 must stamp its middleware-selected work login: {codex:?}"
    );
}

#[test]
fn middleware_rewriting_seat_zero_harness_in_team_leaves_seat_one_unchanged() {
    let name = concat!(
        module_path!(),
        "::middleware_rewriting_seat_zero_harness_in_team_leaves_seat_one_unchanged"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_TEAM_SEAT_ZERO_REWRITE", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    let base_machine = room.write_config("");
    room.setup_provider("claude", "default", &base_machine);
    room.setup_provider("codex", "default", &base_machine);

    let Preparation::Prepared(base_prepared) = prepare_layout(
        room.layout_request(
            base_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap() else {
        panic!("expected base prepared team");
    };
    let PreparedState::Layout(base_layout) = base_prepared.state else {
        panic!("expected base layout state");
    };
    let base_seat_one = base_layout.layout.agent_cells().nth(1).unwrap().clone();

    room.write_middleware(
        "seat-zero",
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat.index === 0) {
                return next({ ...req, harness: "codex", model: "gpt-5.4" });
            }
            return next(req);
        }
        "#,
    );
    let mw_machine = room.write_config("[middleware]\nlaunch = [\"seat-zero\"]\n");
    let Preparation::Prepared(mw_prepared) = prepare_layout(
        room.layout_request(
            mw_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .unwrap() else {
        panic!("expected rewritten prepared team");
    };
    let PreparedState::Layout(mw_layout) = mw_prepared.state else {
        panic!("expected rewritten layout state");
    };
    let cells: Vec<_> = mw_layout.layout.agent_cells().collect();
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0].kind.as_str(), "codex");
    assert_eq!(cells[0].launch.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(cells[0].launch.role.as_deref(), Some("lead"));
    assert_eq!(
        *cells[1], base_seat_one,
        "rewriting seat 0 must leave seat 1 cell equal to base"
    );
}

#[test]
fn middleware_changing_profile_on_team_seat_refuses_naming_profile() {
    let name = concat!(
        module_path!(),
        "::middleware_changing_profile_on_team_seat_refuses_naming_profile"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_TEAM_PROFILE_FIXED", &[]) {
        return;
    }

    let room = TestRoom::new();
    let mw_path = room.write_middleware(
        "switch-profile",
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat.index === 0) {
                return next({ ...req, profile: "codex" });
            }
            return next(req);
        }
        "#,
    );
    room.write_duo_team();
    let machine = room.write_config("[middleware]\nlaunch = [\"switch-profile\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    let err = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("changing profile on a team seat must refuse");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("profile") && msg.contains(&mw_path.display().to_string()),
        "refusal must name profile and middleware file: {msg}"
    );
}

#[test]
fn middleware_changing_budget_or_timeout_on_layout_seat_refuses_naming_field() {
    let name = concat!(
        module_path!(),
        "::middleware_changing_budget_or_timeout_on_layout_seat_refuses_naming_field"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_LAYOUT_FIXED_FIELDS", &[]) {
        return;
    }

    let room = TestRoom::new();
    let budget_path = room.write_middleware(
        "set-budget",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, budget: "$5" });
        }
        "#,
    );
    let budget_machine = room.write_config("[middleware]\nlaunch = [\"set-budget\"]\n");
    room.setup_provider("claude", "default", &budget_machine);
    let budget_err = prepare_layout(
        room.layout_request(
            budget_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("changing budget on a layout seat must refuse");
    let budget_msg = format!("{budget_err:#}");
    assert!(
        budget_msg.contains("budget") && budget_msg.contains(&budget_path.display().to_string()),
        "budget refusal must name budget and middleware file: {budget_msg}"
    );

    let timeout_path = room.write_middleware(
        "set-timeout",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, timeout: "30s" });
        }
        "#,
    );
    let timeout_machine = room.write_config("[middleware]\nlaunch = [\"set-timeout\"]\n");
    let timeout_err = prepare_layout(
        room.layout_request(
            timeout_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("changing timeout on a layout seat must refuse");
    let timeout_msg = format!("{timeout_err:#}");
    assert!(
        timeout_msg.contains("timeout")
            && timeout_msg.contains(&timeout_path.display().to_string()),
        "timeout refusal must name timeout and middleware file: {timeout_msg}"
    );
}

#[test]
fn typed_launch_held_by_middleware_waits_and_times_out_with_no_machine_turn_or_side_effects() {
    let name = concat!(
        module_path!(),
        "::typed_launch_held_by_middleware_waits_and_times_out_with_no_machine_turn_or_side_effects"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_TYPED_HOLD", &[]) {
        return;
    }

    let room = TestRoom::new();
    let mw_path = room.write_middleware(
        "maint-hold",
        r#"
        export default function () {
            return hold("maintenance window", { key: "maint" });
        }
        "#,
    );
    let machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"maint-hold\"]\n",
    );
    room.setup_provider("claude", "default", &machine);

    let clock = FakeGateClock::now();
    let mut interaction = RecordingInteraction::default();
    let err = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("wt-mw-held".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut interaction,
        &clock,
    )
    .err()
    .expect("typed launch held by middleware must time out");

    assert_eq!(clock.elapsed_ms(), 2_000);
    let mw_err = err
        .downcast_ref::<super::super::MiddlewareError>()
        .expect("timed-out middleware hold must return MiddlewareError::HoldTimeout");
    assert!(
        matches!(
            mw_err,
            super::super::MiddlewareError::HoldTimeout {
                hold,
                key,
                ..
            } if hold.contains("maintenance window")
                && hold.contains(&mw_path.display().to_string())
                && key == "maint"
        ),
        "unexpected timeout error: {mw_err:?}"
    );
    assert!(
        interaction.notices.iter().any(|line| {
            line.contains("rimz: waiting to start:")
                && line.contains("maintenance window")
                && line.contains(&mw_path.display().to_string())
        }),
        "hold notice must name middleware and reason: {:?}",
        interaction.notices
    );
    assert!(
        queue_tickets().is_empty(),
        "typed launch held by middleware must never take a machine turn"
    );
    let wt_path =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "wt-mw-held").unwrap();
    assert!(!wt_path.exists(), "timed-out hold must not create worktree");
    assert!(
        room.store.snapshot_cached().unwrap().agents.is_empty(),
        "timed-out hold must append no store rows"
    );
}

#[test]
fn automated_launch_held_by_middleware_clears_once_ctx_now_passes_threshold() {
    let name = concat!(
        module_path!(),
        "::automated_launch_held_by_middleware_clears_once_ctx_now_passes_threshold"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_AUTOMATED_HOLD_CLEARS", &[]) {
        return;
    }

    let room = TestRoom::new();
    let clock = FakeGateClock::now();
    let threshold = timestamp_from_ms(clock.now_ms() + 2_000);
    let mw_path = room.write_middleware(
        "until-threshold",
        &format!(
            r#"
            export default function (req, ctx, next) {{
                if (ctx.origin !== "loop") {{
                    return reject("expected loop origin, got " + ctx.origin);
                }}
                if (Date.parse(ctx.now) < Date.parse("{threshold}")) {{
                    return hold("waiting for window", {{ key: "window" }});
                }}
                return next(req);
            }}
            "#
        ),
    );
    let machine = room.write_config(
        "[throttle]\nwait-timeout = \"60s\"\n[middleware]\nlaunch = [\"until-threshold\"]\n",
    );
    room.setup_provider("claude", "default", &machine);

    let mut interaction = RecordingInteraction::default();
    let fire = FireId::new(&TaskId::new());
    let prepared = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                loop_task: Some("nightly".into()),
                loop_fire: Some(fire),
                ..Default::default()
            },
        ),
        &mut interaction,
        &clock,
    )
    .expect("automated launch must clear once ctx.now reaches threshold");

    assert_eq!(clock.elapsed_ms(), 2_000);
    assert_eq!(
        interaction.notices.len(),
        1,
        "hold notice must print once while reason is unchanged: {:?}",
        interaction.notices
    );
    assert!(
        interaction.notices[0].contains("waiting for window")
            && interaction.notices[0].contains(&mw_path.display().to_string()),
        "unexpected wait notice: {:?}",
        interaction.notices
    );
    assert_eq!(
        queue_tickets().len(),
        1,
        "automated launch must take a machine turn once middleware hold clears"
    );
    drop(prepared);
    assert!(queue_tickets().is_empty());
}

#[test]
fn middleware_missing_file_refuses_naming_path() {
    let name = concat!(
        module_path!(),
        "::middleware_missing_file_refuses_naming_path"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_MISSING_FILE", &[]) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("[middleware]\nlaunch = [\"does-not-exist\"]\n");
    room.setup_provider("claude", "default", &machine);
    let expected_path = room.rimz_home.join("middleware/does-not-exist.js");
    let err = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("missing listed middleware must refuse");
    let msg = format!("{err:#}");
    assert!(
        msg.contains(&expected_path.display().to_string()),
        "missing file error must name its path ({}): {msg}",
        expected_path.display()
    );
}

#[test]
fn middleware_syntax_error_refuses_with_file_and_line() {
    let name = concat!(
        module_path!(),
        "::middleware_syntax_error_refuses_with_file_and_line"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_SYNTAX_ERROR", &[]) {
        return;
    }

    let room = TestRoom::new();
    let mw_path = room.write_middleware(
        "broken",
        "export default function (req, ctx, next) {\n  const ok = 1;\n  const bad = (;\n  return next(req);\n}\n",
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"broken\"]\n");
    room.setup_provider("claude", "default", &machine);
    let err = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("syntax error in middleware must refuse");
    let msg = format!("{err:#}");
    let expected = format!("{}:3", mw_path.display());
    assert!(
        msg.contains(&expected),
        "syntax error must name file:line ({expected}): {msg}"
    );
}

#[test]
fn middleware_unknown_request_field_refuses_naming_file_and_field() {
    let name = concat!(
        module_path!(),
        "::middleware_unknown_request_field_refuses_naming_file_and_field"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_UNKNOWN_FIELD", &[]) {
        return;
    }

    let room = TestRoom::new();
    let mw_path = room.write_middleware(
        "bad-field",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, bogusField: 1 });
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"bad-field\"]\n");
    room.setup_provider("claude", "default", &machine);
    let err = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("unknown request field must refuse as chain error");
    let msg = format!("{err:#}");
    assert!(
        msg.contains(&mw_path.display().to_string()) && msg.contains("bogusField"),
        "unknown request field error must name file and field: {msg}"
    );
}

#[test]
fn middleware_g3_all_unavailable_tier_walk_exposes_non_empty_plan_passes() {
    let name = concat!(
        module_path!(),
        "::middleware_g3_all_unavailable_tier_walk_exposes_non_empty_plan_passes"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_G3_PASSES", &[]) {
        return;
    }

    let room = TestRoom::new();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead.md"),
        "---\ndescription: Lead\ntier: senior\n---\nLead.\n",
    )
    .unwrap();
    room.write_middleware(
        "inspect-tier",
        r#"
        export default function (req, _ctx, next) {
            const plan = next(req);
            if (plan.ready !== "no" || plan.reason !== "logged_out") {
                return reject("expected ready=no logged_out, got " + JSON.stringify(plan));
            }
            if (plan.tier !== "senior") {
                return reject("expected tier=senior, got " + plan.tier);
            }
            if (!Array.isArray(plan.passes) || plan.passes.length === 0) {
                return reject("expected non-empty plan.passes, got " + JSON.stringify(plan.passes));
            }
            const hasAstra = plan.passes.some(
                (pass) => pass.model === "astra" && pass.reason === "logged_out"
            );
            if (!hasAstra) {
                return reject("expected astra pass, got " + JSON.stringify(plan.passes));
            }
            return plan;
        }
        "#,
    );
    let machine = room.write_config(
        r#"
[tiers]
routing = "fallback"
senior = ["opus", "astra"]

[middleware]
launch = ["inspect-tier"]
"#,
    );
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    mark_accounts_logged_out(
        room.store.runtime_paths(),
        &["claude@default", "codex@default"],
    );

    let Preparation::Prepared(prepared) = prepare_layout(
        room.layout_request(
            machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("lead"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("all-unavailable tier walk must expose plan.passes to middleware") else {
        panic!("expected prepared layout");
    };
    let PreparedState::Layout(layout) = prepared.state else {
        panic!("expected layout state");
    };
    let cell = layout.layout.agent_cells().next().unwrap();
    let stamp = cell.launch.tier.as_ref().expect("tier stamp");
    assert!(
        stamp.skipped.is_empty(),
        "durable TierStamp.skipped must stay empty on all-unavailable launch: {stamp:?}"
    );
    assert!(!stamp.moved());
}

#[test]
fn middleware_reject_names_seat_file_reason_and_fixes_and_dropped_candidate_warnings_stay_silent() {
    let name = concat!(
        module_path!(),
        "::middleware_reject_names_seat_file_reason_and_fixes_and_dropped_candidate_warnings_stay_silent"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_REJECT_AND_WARNINGS", &[]) {
        return;
    }

    let room = TestRoom::new();
    let reject_path = room.write_middleware(
        "reject-after-probe",
        r#"
        export default function (req, _ctx, next) {
            attempt(() => next({ ...req, mode: "auto-approve" }));
            return reject("policy denied", ["pass --mode ask", "choose another profile"]);
        }
        "#,
    );
    let reject_machine = room.write_config("[middleware]\nlaunch = [\"reject-after-probe\"]\n");
    room.setup_provider("codex", "default", &reject_machine);
    let mut reject_interaction = RecordingInteraction::default();
    let err = prepare_layout(
        room.layout_request(
            reject_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("codex"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut reject_interaction,
    )
    .err()
    .expect("rejected launch must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("codex")
            && msg.contains(&reject_path.display().to_string())
            && msg.contains("policy denied")
            && msg.contains("\npass --mode ask\nchoose another profile"),
        "reject error must name seat, file, reason, and fixes on separate lines: {msg}"
    );
    assert!(
        reject_interaction.notices.is_empty(),
        "dropped candidate warnings must never print on reject: {:?}",
        reject_interaction.notices
    );

    room.write_middleware(
        "accept-auto-approve",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, mode: "auto-approve" });
        }
        "#,
    );
    let accept_machine = room.write_config("[middleware]\nlaunch = [\"accept-auto-approve\"]\n");
    let mut accept_interaction = RecordingInteraction::default();
    let _accepted = prepare_layout(
        room.layout_request(
            accept_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("codex"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut accept_interaction,
    )
    .expect("accepted auto-approve candidate must succeed with remap warning");
    assert!(
        accept_interaction
            .notices
            .iter()
            .any(|line| line.contains("does not support auto-approve")),
        "accepted auto-approve candidate on codex must emit its remap warning: {:?}",
        accept_interaction.notices
    );

    room.write_middleware(
        "fallback-quiet",
        r#"
        export default function (req, _ctx, next) {
            attempt(() => next({ ...req, mode: "auto-approve" }));
            return next({ ...req, mode: "ask" });
        }
        "#,
    );
    let fallback_machine = room.write_config("[middleware]\nlaunch = [\"fallback-quiet\"]\n");
    room.setup_provider("codex", "default", &fallback_machine);
    let mut fallback_interaction = RecordingInteraction::default();
    let _prepared = prepare_layout(
        room.layout_request(
            fallback_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("codex"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut fallback_interaction,
    )
    .expect("fallback candidate must succeed");
    assert!(
        !fallback_interaction
            .notices
            .iter()
            .any(|line| line.contains("does not support auto-approve")),
        "dropped candidate warning must stay silent: {:?}",
        fallback_interaction.notices
    );
    assert!(
        fallback_interaction
            .notices
            .iter()
            .any(|line| line.contains("middleware changed")
                && line.contains("mode")
                && line.contains("ask")),
        "accepted change notice must print naming mode: {:?}",
        fallback_interaction.notices
    );
}

#[test]
fn middleware_rewritten_subagent_profile_outside_parent_allowlist_refuses_naming_middleware() {
    let name = concat!(
        module_path!(),
        "::middleware_rewritten_subagent_profile_outside_parent_allowlist_refuses_naming_middleware"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_MW_SUBAGENT_ALLOWLIST",
        &[
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_ID", "parent-allow"),
        ],
    ) {
        return;
    }

    let room = TestRoom::new();
    std::fs::create_dir_all(room.rimz_home.join("subagents")).unwrap();
    std::fs::write(
        room.rimz_home.join("subagents/forbidden.md"),
        "---\ndescription: Forbidden machine subagent\nharness: claude\n---\nForbidden.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("subagents/helper.md"),
        "---\ndescription: Machine helper\nharness: claude\n---\nMachine helper.\n",
    )
    .unwrap();
    std::fs::create_dir_all(room.repo.join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(room.repo.join(".rimz/subagents")).unwrap();
    std::fs::write(
        room.repo.join(".rimz/agents/lead.md"),
        "---\ndescription: Repo lead\nharness: claude\nsubagents: [scout, helper]\n---\nRepo lead.\n",
    )
    .unwrap();
    std::fs::write(
        room.repo.join(".rimz/subagents/scout.md"),
        "---\ndescription: Repo scout\nharness: claude\n---\nRepo scout.\n",
    )
    .unwrap();
    std::fs::write(
        room.repo.join(".rimz/subagents/helper.md"),
        "---\ndescription: Repo helper\nharness: codex\n---\nRepo helper.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&room.repo, &room.rimz_home).unwrap();

    let disallow_path = room.write_middleware(
        "to-forbidden",
        r#"
        export default function (req, ctx, next) {
            if (req.profile !== "scout") {
                return reject("expected public req.profile scout, got " + req.profile);
            }
            if (ctx.origin !== "agent" || !ctx.caller || ctx.caller.profile !== "lead") {
                return reject("unexpected ctx: " + JSON.stringify(ctx));
            }
            return next({ ...req, profile: "forbidden" });
        }
        "#,
    );
    let machine_disallow = room.write_config("[middleware]\nlaunch = [\"to-forbidden\"]\n");
    room.setup_provider("claude", "default", &machine_disallow);
    room.setup_provider("codex", "default", &machine_disallow);

    room.seed_agent(
        "claude",
        "parent-allow",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            profile: Some("~lead".to_owned()),
            ..Default::default()
        },
    );

    let sub_req = SupervisedRunRequest::subagent(
        crate::harness::seat::SeatRequest::for_profile("scout"),
        "inspect".into(),
    );
    let err = prepare_supervised(
        &sub_req,
        room.supervised_context(machine_disallow),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("rewriting subagent profile outside parent allowlist must refuse");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("forbidden") && msg.contains(&disallow_path.display().to_string()),
        "refusal must name forbidden profile and middleware file: {msg}"
    );

    room.write_middleware(
        "to-helper",
        r#"
        export default function (req, _ctx, next) {
            if (req.profile !== "scout") {
                return reject("expected public req.profile scout, got " + req.profile);
            }
            const plan = next({ ...req, profile: "helper" });
            if (plan.kind !== "codex") {
                return reject("expected repo helper on codex, got " + plan.kind);
            }
            return plan;
        }
        "#,
    );
    {
        let machine_allow = room.write_config("[middleware]\nlaunch = [\"to-helper\"]\n");
        let mut interaction = RecordingInteraction::default();
        let Preparation::Prepared(prepared) = prepare_supervised(
            &sub_req,
            room.supervised_context(machine_allow),
            None,
            &mut interaction,
        )
        .expect("rewriting to allowed repo subagent profile must re-qualify and succeed") else {
            panic!("expected prepared subagent launch");
        };
        assert_eq!(
            prepared
                .accepted_seat()
                .and_then(|seat| seat.profile.as_deref()),
            Some("helper"),
            "accepted_seat must carry the rewritten profile"
        );
        let PreparedState::Ready(fresh) = prepared.state else {
            panic!("expected ready subagent launch");
        };
        let cell = fresh.layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "codex");
        assert_eq!(cell.launch.profile.as_deref(), Some("~helper"));
        assert_eq!(
            interaction.notices,
            vec!["rimz: middleware changed scout: profile scout -> helper, mode auto, isolation host".to_owned()]
        );
    }

    room.write_middleware(
        "same-name",
        r#"
        export default function (req, _ctx, next) {
            if (req.profile !== "scout") {
                return reject("expected public req.profile scout, got " + req.profile);
            }
            return next({ ...req, profile: "scout" });
        }
        "#,
    );
    let machine_same = room.write_config("[middleware]\nlaunch = [\"same-name\"]\n");
    let mut same_interaction = RecordingInteraction::default();
    let Preparation::Prepared(same_prepared) = prepare_supervised(
        &sub_req,
        room.supervised_context(machine_same),
        None,
        &mut same_interaction,
    )
    .expect("returning the same public subagent name must succeed") else {
        panic!("expected prepared subagent launch");
    };
    let PreparedState::Ready(same_fresh) = same_prepared.state else {
        panic!("expected ready subagent launch");
    };
    let same_cell = same_fresh.layout.agent_cells().next().unwrap();
    assert_eq!(same_cell.kind.as_str(), "claude");
    assert_eq!(same_cell.launch.profile.as_deref(), Some("~scout"));
    assert!(
        same_interaction.notices.is_empty(),
        "writing the same public subagent name back must print no change notice: {:?}",
        same_interaction.notices
    );
}

#[test]
fn middleware_child_mode_above_parent_ceiling_refuses_naming_middleware() {
    let name = concat!(
        module_path!(),
        "::middleware_child_mode_above_parent_ceiling_refuses_naming_middleware"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_MW_CHILD_MODE_CEILING",
        &[
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_ID", "parent-ask"),
        ],
    ) {
        return;
    }

    let room = TestRoom::new();
    let elevate_path = room.write_middleware(
        "elevate-mode",
        r#"
        export default function (req, ctx, next) {
            if (!ctx.caller || ctx.caller.mode !== "ask") {
                return reject("expected caller mode ask, got " + JSON.stringify(ctx.caller));
            }
            return next({ ...req, mode: "yolo" });
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"elevate-mode\"]\n");
    room.setup_provider("claude", "default", &machine);

    room.seed_agent(
        "claude",
        "parent-ask",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            mode: Some(crate::agents::PermissionMode::Ask),
            ..Default::default()
        },
    );

    let sub_req = SupervisedRunRequest::subagent(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "check".into(),
    );
    let err = prepare_supervised(
        &sub_req,
        room.supervised_context(machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("middleware elevating child mode above parent ceiling must refuse");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("yolo")
            && msg.contains("ask")
            && msg.contains(&elevate_path.display().to_string()),
        "refusal must name ceiling violation and middleware file: {msg}"
    );

    let passthrough_path = room.write_middleware(
        "passthrough",
        r#"
        export default function (req, _ctx, next) {
            return next(req);
        }
        "#,
    );
    let machine_pass = room.write_config("[middleware]\nlaunch = [\"passthrough\"]\n");
    let mut typed_yolo = crate::harness::seat::SeatRequest::for_profile("claude");
    typed_yolo.mode = Some(crate::agents::PermissionMode::Yolo);
    let typed_req = SupervisedRunRequest::subagent(typed_yolo, "check".into());
    let typed_err = prepare_supervised(
        &typed_req,
        room.supervised_context(machine_pass),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("typed child mode above parent ceiling must still refuse");
    let typed_msg = format!("{typed_err:#}");
    assert!(
        typed_msg.contains("yolo") && !typed_msg.contains(&passthrough_path.display().to_string()),
        "unchanged refusal must not attribute passthrough middleware: {typed_msg}"
    );
}

#[test]
fn middleware_timeout_on_subagent_reaches_deadline_ladder_and_non_subagent_refuses() {
    let name = concat!(
        module_path!(),
        "::middleware_timeout_on_subagent_reaches_deadline_ladder_and_non_subagent_refuses"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_SUPERVISED_TIMEOUT", &[]) {
        return;
    }

    let room = TestRoom::new();
    let set_timeout_path = room.write_middleware(
        "set-timeout",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, timeout: "45s" });
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"set-timeout\"]\n");
    room.setup_provider("claude", "default", &machine);

    let sub_req = SupervisedRunRequest::subagent(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "check".into(),
    );
    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) = prepare_supervised(
        &sub_req,
        room.supervised_context(machine.clone()),
        None,
        &mut interaction,
    )
    .expect("middleware setting timeout on subagent seat must succeed") else {
        panic!("expected prepared subagent");
    };
    let expected = std::time::Duration::from_secs(45);
    assert_eq!(
        prepared.accepted_seat().and_then(|seat| seat.timeout),
        Some(expected),
        "accepted_seat must carry the rewritten timeout"
    );
    let leader = prepared.leader_run.expect("subagent leader run");
    assert_eq!(
        leader.timeout,
        Some(expected),
        "deadline ladder must use middleware-rewritten timeout"
    );
    assert!(
        leader.warn.is_empty(),
        "default 5m warn offset must be pruned below 45s timeout, got: {:?}",
        leader.warn
    );

    let mut non_sub_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "check".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    non_sub_req.call = Some(crate::harness::call::CallSpec {
        stay: crate::harness::block::Stay::TurnEnd,
        schema: None,
        timeout: Some(std::time::Duration::from_secs(30)),
    });
    let err = prepare_supervised(
        &non_sub_req,
        room.supervised_context(machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("changing timeout on non-subagent supervised run must refuse");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("timeout") && msg.contains(&set_timeout_path.display().to_string()),
        "non-subagent timeout refusal must name timeout and middleware file: {msg}"
    );

    room.write_middleware(
        "inspect-timeout",
        r#"
        export default function (req, _ctx, next) {
            if (req.timeout !== "30s") {
                return reject("expected call timeout 30s in req.timeout, got " + req.timeout);
            }
            return next(req);
        }
        "#,
    );
    let inspect_machine = room.write_config("[middleware]\nlaunch = [\"inspect-timeout\"]\n");
    let Preparation::Prepared(non_sub_prepared) = prepare_supervised(
        &non_sub_req,
        room.supervised_context(inspect_machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .expect("reading call timeout without mutating it must succeed") else {
        panic!("expected prepared non-subagent");
    };
    assert_eq!(
        non_sub_prepared
            .leader_run
            .as_ref()
            .and_then(|leader| leader.timeout),
        None,
        "non-subagent CallSpec timeout stays off LeaderRun.timeout"
    );
}

#[test]
fn middleware_oversized_subagent_timeout_refuses_naming_middleware() {
    let name = concat!(
        module_path!(),
        "::middleware_oversized_subagent_timeout_refuses_naming_middleware"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_OVERSIZED_SUBAGENT_TIMEOUT", &[]) {
        return;
    }

    let room = TestRoom::new();
    let oversize_path = room.write_middleware(
        "oversize-timeout",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, timeout: "10000000d" });
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"oversize-timeout\"]\n");
    room.setup_provider("claude", "default", &machine);

    let sub_req = SupervisedRunRequest::subagent(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "check".into(),
    );
    let err = prepare_supervised(
        &sub_req,
        room.supervised_context(machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("oversized subagent timeout must refuse");
    let msg = format!("{err:#}");
    assert!(
        msg.contains(&oversize_path.display().to_string())
            && msg.contains("timeout")
            && msg.contains("computing subagent kill deadline"),
        "oversized subagent timeout refusal must name middleware file, timeout, and deadline error: {msg}"
    );

    room.write_middleware(
        "oversize-fallback",
        r#"
        export default function (req, _ctx, next) {
            const tried = attempt(() => next({ ...req, timeout: "10000000d" }));
            if (!tried.refusal || !tried.refusal.message.includes("computing subagent kill deadline")) {
                return reject("expected deadline refusal, got " + JSON.stringify(tried));
            }
            return next({ ...req, timeout: "45s" });
        }
        "#,
    );
    let fallback_machine = room.write_config("[middleware]\nlaunch = [\"oversize-fallback\"]\n");
    let Preparation::Prepared(prepared) = prepare_supervised(
        &sub_req,
        room.supervised_context(fallback_machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .expect("attempt() must catch oversized subagent timeout refusal") else {
        panic!("expected prepared subagent after fallback");
    };
    assert_eq!(
        prepared
            .leader_run
            .as_ref()
            .and_then(|leader| leader.timeout),
        Some(std::time::Duration::from_secs(45)),
        "fallback timeout must reach deadline ladder"
    );
}

#[test]
fn subagent_deadline_overflow_preserves_finalize_warnings_only_when_unchanged() {
    let name = concat!(
        module_path!(),
        "::subagent_deadline_overflow_preserves_finalize_warnings_only_when_unchanged"
    );
    if !run_isolated(name, "RIMZ_TEST_SUBAGENT_DEADLINE_WARNINGS", &[]) {
        return;
    }

    let room = TestRoom::new();
    let expected_warning =
        "warning: `qwen` effort high is unsupported on qwen; launching without it";

    let mut overflow_seat = crate::harness::seat::SeatRequest::for_profile("qwen");
    overflow_seat.effort = Some("high".into());
    overflow_seat.timeout = Some(std::time::Duration::from_secs(100_000_000 * 3600));
    let overflow_req = SupervisedRunRequest::subagent(overflow_seat, "audit".into());

    let empty_machine = room.write_config("");
    let mut empty_interaction = RecordingInteraction::default();
    let empty_err = prepare_supervised(
        &overflow_req,
        room.supervised_context(empty_machine),
        None,
        &mut empty_interaction,
    )
    .err()
    .expect("oversized subagent timeout must fail");
    assert!(
        format!("{empty_err:#}").contains("computing subagent kill deadline"),
        "{empty_err:#}"
    );
    assert_eq!(
        empty_interaction.notices,
        vec![expected_warning],
        "empty middleware chain must preserve finalize warnings on deadline refusal"
    );

    let passthrough_path = room.write_middleware(
        "passthrough-deadline",
        r#"
        export default function (req, _ctx, next) {
            return next(req);
        }
        "#,
    );
    let passthrough_machine =
        room.write_config("[middleware]\nlaunch = [\"passthrough-deadline\"]\n");
    let mut passthrough_interaction = RecordingInteraction::default();
    let passthrough_err = prepare_supervised(
        &overflow_req,
        room.supervised_context(passthrough_machine),
        None,
        &mut passthrough_interaction,
    )
    .err()
    .expect("passthrough middleware must propagate oversized subagent timeout failure");
    let passthrough_msg = format!("{passthrough_err:#}");
    assert!(
        passthrough_msg.contains("computing subagent kill deadline")
            && !passthrough_msg.contains(&passthrough_path.display().to_string()),
        "{passthrough_msg}"
    );
    assert_eq!(
        passthrough_interaction.notices,
        vec![expected_warning],
        "unchanged middleware refusal must preserve finalize warnings on deadline refusal"
    );

    let rewrite_path = room.write_middleware(
        "rewrite-deadline",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, timeout: "10000000d" });
        }
        "#,
    );
    let rewrite_machine = room.write_config("[middleware]\nlaunch = [\"rewrite-deadline\"]\n");
    let mut normal_seat = crate::harness::seat::SeatRequest::for_profile("qwen");
    normal_seat.effort = Some("high".into());
    let normal_req = SupervisedRunRequest::subagent(normal_seat, "audit".into());
    let mut rewrite_interaction = RecordingInteraction::default();
    let rewrite_err = prepare_supervised(
        &normal_req,
        room.supervised_context(rewrite_machine),
        None,
        &mut rewrite_interaction,
    )
    .err()
    .expect("middleware-rewritten oversized timeout must refuse");
    let rewrite_msg = format!("{rewrite_err:#}");
    assert!(
        rewrite_msg.contains(&rewrite_path.display().to_string())
            && rewrite_msg.contains("timeout")
            && rewrite_msg.contains("computing subagent kill deadline"),
        "{rewrite_msg}"
    );
    assert!(
        rewrite_interaction.notices.is_empty(),
        "mutated candidate warnings must stay silent on middleware refusal: {:?}",
        rewrite_interaction.notices
    );
}

#[test]
fn middleware_fresh_run_layout_settles_leader_auto_mode_holds_and_skips_resumed_leader() {
    let name = concat!(
        module_path!(),
        "::middleware_fresh_run_layout_settles_leader_auto_mode_holds_and_skips_resumed_leader"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_RUN_LAYOUT", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_duo_team();
    std::fs::write(
        room.rimz_home.join("teams/solo_team.md"),
        "---\ndescription: Single-role team\nstages: [Build]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Build]\nleader: lead\n---\nSolo team.\n",
    )
    .unwrap();
    let clock = FakeGateClock::now();
    let release_at =
        jiff::Timestamp::from_millisecond(i64::try_from(clock.now_ms() + 1_000).unwrap()).unwrap();
    room.write_middleware(
        "run-layout",
        &format!(
            r#"
            export default function (req, ctx, next) {{
                if (ctx.seat.index === 0 && Date.parse(ctx.now) < Date.parse("{release_at}")) {{
                    return hold("waiting for release", {{ key: "release" }});
                }}
                if (ctx.seat.index === 0) {{
                    const plan = next(req);
                    if (plan.mode !== "auto") {{
                        return reject("expected leader mode auto inside next, got " + plan.mode);
                    }}
                    return plan;
                }}
                return next({{ ...req, model: "gpt-5.4", effort: "low" }});
            }}
            "#
        ),
    );
    let machine = room.write_config(
        "[throttle]\nwait-timeout = \"60s\"\n[middleware]\nlaunch = [\"run-layout\"]\n",
    );
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    let make_leader = |resume: Option<AgentSessionId>| crate::launcher::LeaderRun {
        resume,
        reminder_section: None,
        lifecycle: crate::store::run::RunLifecycle::Turn,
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
        workflow_step: None,
        reader: None,
        response_receipt: false,
        launched_at: None,
        completion: RunCompletion::Detached,
    };

    let mut fresh_req = room.layout_request(
        machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude,codex"),
                LaunchKnobs::default(),
            ),
            prompt: Some("run the plan".into()),
            ..Default::default()
        },
    );
    fresh_req.leader_run = Some(make_leader(None));
    let mut interaction = RecordingInteraction::default();
    let Preparation::Prepared(prepared) =
        super::super::prepare_layout_with_clock(fresh_req, &mut interaction, &clock)
            .expect("fresh run-layout must hold then succeed with settled leader auto mode")
    else {
        panic!("expected prepared fresh run-layout");
    };
    assert_eq!(clock.elapsed_ms(), 1_000);
    assert!(
        interaction
            .notices
            .iter()
            .any(|line| line.contains("waiting to start") && line.contains("waiting for release")),
        "hold notice must print: {:?}",
        interaction.notices
    );
    assert!(
        interaction
            .notices
            .iter()
            .any(|line| line.contains("middleware changed") && line.contains("effort")),
        "companion change notice must print: {:?}",
        interaction.notices
    );
    assert_eq!(
        prepared
            .accepted_seat()
            .and_then(|seat| seat.profile.as_deref()),
        Some("claude"),
        "leader accepted_seat must carry out on PreparedLaunch"
    );
    let PreparedState::Ready(fresh) = prepared.state else {
        panic!("expected ready run-layout");
    };
    let cells: Vec<_> = fresh.layout.agent_cells().collect();
    assert_eq!(cells.len(), 2);
    assert_eq!(
        cells[0].launch.mode,
        Some(crate::agents::PermissionMode::Auto)
    );
    assert_eq!(cells[1].launch.effort.as_deref(), Some("low"));

    let mut team_req = room.layout_request(
        machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo"),
                LaunchKnobs::default(),
            ),
            prompt: Some("run".into()),
            ..Default::default()
        },
    );
    team_req.leader_run = Some(make_leader(None));
    let team_err = prepare_layout(team_req, &mut RecordingInteraction::default())
        .err()
        .expect("run-bearing layout must refuse a team");
    assert!(
        format!("{team_err:#}").contains("run-bearing layout cannot launch a team"),
        "unexpected team error: {team_err:#}"
    );

    let rewrite_team_path = room.write_middleware(
        "to-solo-team",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, profile: "solo_team" });
        }
        "#,
    );
    let rewrite_team_machine = room.write_config("[middleware]\nlaunch = [\"to-solo-team\"]\n");
    let mut single_to_team = room.layout_request(
        rewrite_team_machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            prompt: Some("run".into()),
            ..Default::default()
        },
    );
    single_to_team.leader_run = Some(make_leader(None));
    let rewrite_team_err = prepare_layout(single_to_team, &mut RecordingInteraction::default())
        .err()
        .expect("middleware rewriting run-layout seat to a team must refuse");
    let rewrite_team_msg = format!("{rewrite_team_err:#}");
    assert!(
        rewrite_team_msg.contains("run-bearing layout cannot launch a team")
            && rewrite_team_msg.contains(&rewrite_team_path.display().to_string()),
        "rewritten team refusal must name team error and middleware file: {rewrite_team_msg}"
    );

    room.write_middleware(
        "always-reject",
        r#"
        export default function () {
            return reject("resumed leader must not run middleware");
        }
        "#,
    );
    let reject_machine = room.write_config("[middleware]\nlaunch = [\"always-reject\"]\n");
    let transcript = room.rimz_home.join("resumed-leader.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    room.seed_agent(
        "claude",
        "launch-resumed",
        "leader",
        LaunchLogin::RoomDefault,
        LaunchParams::default(),
    );
    let mut obs = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-resumed")),
        crate::agents::LifecycleSignal::Registered,
    );
    let pid = std::process::id();
    obs.launch_id = Some(AgentSessionId::from("launch-resumed"));
    obs.agent_pid = Some(pid);
    obs.agent_process_start = crate::proc::process_start_token(pid);
    obs.pane_id = Some(crate::PaneId::from_parts(crate::ids::MuxName::Tmux, "%24"));
    obs.worktree_path = Some(room.repo.to_string_lossy().into_owned());
    obs.transcript_path = Some(transcript.to_string_lossy().into_owned());
    room.store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionStart",
            observation: &obs,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut resumed_req = room.layout_request(
        reject_machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            prompt: Some("continue".into()),
            ..Default::default()
        },
    );
    resumed_req.leader_run = Some(make_leader(Some(AgentSessionId::from("sess-resumed"))));
    let Preparation::Prepared(_) =
        prepare_layout(resumed_req, &mut RecordingInteraction::default())
            .expect("resumed-leader run-layout must stay unevaluated")
    else {
        panic!("expected prepared resumed-leader run-layout");
    };
}

#[test]
fn workflow_room_maps_middleware_holds_and_policy_refusals_for_agent_and_team_steps() {
    let name = concat!(
        module_path!(),
        "::workflow_room_maps_middleware_holds_and_policy_refusals_for_agent_and_team_steps"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WF_ROOM", &[]) {
        return;
    }

    let room = TestRoom::new();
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
    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);

    let agent_obj = serde_json::json!({
        "profile": "lead",
        "worktree": "wt-mw-agent",
        "prompt": "ship it"
    });
    let team_obj = serde_json::json!({
        "team": "duo",
        "worktree": "wt-mw-team",
        "prompt": "ship duo"
    });

    room.write_middleware(
        "hold-step",
        r#"
        export default function (req, ctx) {
            return hold("maintenance window for " + ctx.origin, { key: "maint" });
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"hold-step\"]\n");
    crate::config::forget_loop_memos();
    room.setup_provider("claude", "default", &machine);
    for (step, block, obj, wt) in [
        (
            1,
            crate::harness::block::BlockName::Agent,
            &agent_obj,
            "wt-mw-agent",
        ),
        (
            2,
            crate::harness::block::BlockName::Team,
            &team_obj,
            "wt-mw-team",
        ),
    ] {
        let pin = crate::harness::workflow_run::Pin {
            run: wf_run.clone(),
            step,
            attempt: 1,
        };
        let outcome = wf_room.launch(
            block,
            obj,
            &room.repo,
            &pin,
            true,
            &crate::harness::workflow_run::StepScope::Doorway,
            None,
        );
        assert!(
            matches!(
                outcome,
                Launched::Held {
                    ref reason,
                    kind: None,
                    key: Some(ref key),
                } if reason.contains("maintenance window for workflow") && key == "maint"
            ),
            "{}: expected middleware Held with key, got {outcome:?}",
            block.as_str()
        );
        let wt_path =
            crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, wt).unwrap();
        assert!(!wt_path.exists());
        assert!(room.store.snapshot_cached().unwrap().agents.is_empty());
    }

    room.write_middleware(
        "reject-step",
        r#"
        export default function () {
            return reject("policy denied", ["try later"]);
        }
        "#,
    );
    room.write_config("[middleware]\nlaunch = [\"reject-step\"]\n");
    crate::config::forget_loop_memos();
    for (step, block, obj) in [
        (3, crate::harness::block::BlockName::Agent, &agent_obj),
        (4, crate::harness::block::BlockName::Team, &team_obj),
    ] {
        let pin = crate::harness::workflow_run::Pin {
            run: wf_run.clone(),
            step,
            attempt: 1,
        };
        let outcome = wf_room.launch(
            block,
            obj,
            &room.repo,
            &pin,
            false,
            &crate::harness::workflow_run::StepScope::Doorway,
            None,
        );
        assert!(
            matches!(
                outcome,
                Launched::PolicyRefused(ref reason)
                    if reason.contains("policy denied") && reason.contains("try later")
            ),
            "{}: expected PolicyRefused on reject, got {outcome:?}",
            block.as_str()
        );
    }

    room.write_middleware(
        "fault-step",
        r#"
        export default function () {
            throw new Error("broken chain");
        }
        "#,
    );
    room.write_config("[middleware]\nlaunch = [\"fault-step\"]\n");
    crate::config::forget_loop_memos();
    let fault_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 5,
        attempt: 1,
    };
    let fault_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &agent_obj,
        &room.repo,
        &fault_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(
            fault_outcome,
            Launched::PolicyRefused(ref reason) if reason.contains("broken chain")
        ),
        "expected PolicyRefused on chain fault, got {fault_outcome:?}"
    );

    room.write_middleware(
        "bad-rewrite",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, profile: "nonexistent-rewritten" });
        }
        "#,
    );
    room.write_config("[middleware]\nlaunch = [\"bad-rewrite\"]\n");
    crate::config::forget_loop_memos();
    let rewrite_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 6,
        attempt: 1,
    };
    let rewrite_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &agent_obj,
        &room.repo,
        &rewrite_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(
            rewrite_outcome,
            Launched::PolicyRefused(ref reason) if reason.contains("after middleware")
        ),
        "expected PolicyRefused on changed-field refusal, got {rewrite_outcome:?}"
    );

    let unknown_obj = serde_json::json!({
        "profile": "nonexistent-caller-profile",
        "prompt": "ship it"
    });
    let unchanged_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 7,
        attempt: 1,
    };
    let unchanged = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &unknown_obj,
        &room.repo,
        &unchanged_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(unchanged, Launched::Refused(_)),
        "unchanged caller refusal must remain Launched::Refused, got {unchanged:?}"
    );

    std::fs::write(
        room.rimz_home.join("config.toml"),
        "[middleware]\nlaunch = [\"bad/name\"]\n",
    )
    .unwrap();
    crate::config::forget_loop_memos();
    let unreadable = wf_room.admit();
    assert!(
        matches!(
            unreadable,
            Admit::PolicyRefused(ref reason) if reason.contains("cannot launch:")
        ),
        "unreadable core must return Admit::PolicyRefused, got {unreadable:?}"
    );
}

#[test]
fn workflow_step_held_by_middleware_persists_key_and_launches_once_chain_passes() {
    let name = concat!(
        module_path!(),
        "::workflow_step_held_by_middleware_persists_key_and_launches_once_chain_passes"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WF_ADVANCE", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead.md"),
        "---\ndescription: Lead\nmodel: sonnet\n---\nLead.\n",
    )
    .unwrap();
    room.write_middleware(
        "gate",
        r#"
        export default function () {
            return hold("window closed", { key: "maint" });
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"gate\"]\n");
    crate::config::forget_loop_memos();
    room.setup_provider("claude", "default", &machine);

    let wf_run = WorkflowRunId::new();
    let wf_room: std::rc::Rc<dyn Room> =
        std::rc::Rc::new(WorkflowRoom::new(room.store.paths(), &wf_run));
    let start = crate::harness::workflow_run::Start {
        id: wf_run.clone(),
        origin: crate::store::workflow_run::Origin::Script(
            "export const meta = { name: 'mw-hold', description: 'test' }\n\
             export default async function () { return await agent({ profile: 'lead', prompt: 'p' }); }"
                .to_owned(),
        ),
        args: None,
        checkout: room.repo.clone(),
        max_launches: None,
        timeout: None,
        give_up: Some("1h".to_owned()),
        skip_capacity: false,
        starter: crate::store::workflow_run::Starter::Hand,
        parent_run: None,
        depth: 0,
        check_loads: true,
    };
    crate::harness::workflow_run::create(room.store.paths(), &wf_room, start).unwrap();
    let status =
        crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    assert!(status.ended.is_none());
    let paths = room.store.paths().workflow_run(&wf_run);
    let first = crate::store::workflow_run::load(&paths).unwrap().unwrap();
    assert_eq!(first.launches, 0);
    assert_eq!(first.open[&1].attempt, 0);
    let first_since = match &first.open[&1].work {
        crate::store::workflow_run::Work::Held {
            since,
            hold:
                crate::store::workflow_run::Hold::Room {
                    reason,
                    kind: None,
                    key: Some(key),
                },
        } => {
            assert!(reason.contains("window closed"), "{reason}");
            assert_eq!(key, "maint");
            *since
        }
        other => panic!("expected middleware hold on step 1, got {other:?}"),
    };

    room.write_middleware(
        "gate",
        r#"
        export default function () {
            return hold("window reopening soon", { key: "maint" });
        }
        "#,
    );
    let status =
        crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    assert!(status.ended.is_none());
    let second = crate::store::workflow_run::load(&paths).unwrap().unwrap();
    assert_eq!(second.launches, 0);
    assert_eq!(second.open[&1].attempt, 0);
    match &second.open[&1].work {
        crate::store::workflow_run::Work::Held {
            since,
            hold:
                crate::store::workflow_run::Hold::Room {
                    reason,
                    kind: None,
                    key: Some(key),
                },
        } => {
            assert_eq!(*since, first_since);
            assert!(reason.contains("window reopening soon"), "{reason}");
            assert_eq!(key, "maint");
        }
        other => panic!("expected updated middleware hold on step 1, got {other:?}"),
    }

    room.write_middleware(
        "gate",
        r#"
        export default function (req, _ctx, next) {
            return next(req);
        }
        "#,
    );
    let status =
        crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    let third = crate::store::workflow_run::load(&paths).unwrap().unwrap();
    assert!(
        status.ended.is_none(),
        "status={status:?}\nrecord={third:#?}"
    );
    assert_eq!(third.launches, 1);
    assert_eq!(third.open[&1].attempt, 1);
    assert!(
        matches!(
            third.open[&1].work,
            crate::store::workflow_run::Work::Launch { ref launches, .. } if launches.len() == 1
        ),
        "expected step 1 to launch once middleware passed, got {:?}",
        third.open[&1].work
    );
}

fn publish_five_hour_left(runtime: &crate::RuntimePaths, entries: &[(&str, &str, u8)]) {
    let now = jiff::Timestamp::now();
    let map = entries
        .iter()
        .map(|(kind, account, left)| {
            let key = crate::ids::LoginKey::new(
                AgentKind::new_unchecked(*kind),
                account.parse::<LoginName>().unwrap(),
            );
            let window = crate::agents::RateLimitWindow {
                used_percentage: Some(100 - *left),
                resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
                duration_mins: Some(crate::agents::WindowSpan::FiveHour.minutes()),
                ..crate::agents::RateLimitWindow::default()
            };
            (
                key.into(),
                crate::agents::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![window],
                    },
                    ..Default::default()
                },
            )
        })
        .collect();
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(runtime),
        &crate::agents::RateLimitsCache {
            entries: map,
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn workflow_agent_headroom_runs_on_middleware_accepted_account_and_profile() {
    use std::rc::Rc;

    let name = concat!(
        module_path!(),
        "::workflow_agent_headroom_runs_on_middleware_accepted_account_and_profile"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WF_HEADROOM_AGENT", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    let spare_home = room._dir.path().join("claude-spare");
    let tight_home = room._dir.path().join("claude-tight");
    std::fs::create_dir_all(&spare_home).unwrap();
    std::fs::create_dir_all(&tight_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/gated.md"),
        "---\ndescription: Gated\nmodel: sonnet\nheadroom: \"5h.left>=50\"\n---\nGated.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/loose.md"),
        "---\ndescription: Loose\nmodel: sonnet\n---\nLoose.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/bad_headroom.md"),
        "---\ndescription: Bad\nmodel: sonnet\nheadroom: \"5h.left>=\"\n---\nBad.\n",
    )
    .unwrap();

    let accounts_toml = format!(
        "[accounts.claude.spare]\nhome = {:?}\n\n[accounts.claude.tight]\nhome = {:?}\n",
        spare_home.display().to_string(),
        tight_home.display().to_string(),
    );
    let write_mw_config = |mw: &str| {
        let machine = room.write_config(&format!(
            "[middleware]\nlaunch = [\"{mw}\"]\n\n{accounts_toml}"
        ));
        crate::config::forget_loop_memos();
        machine
    };

    room.write_middleware(
        "to-spare",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, account: "spare" });
        }
        "#,
    );
    let machine = write_mw_config("to-spare");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "spare", &machine);
    room.setup_provider("claude", "tight", &machine);

    publish_five_hour_left(
        room.store.runtime_paths(),
        &[
            ("claude", "default", 10),
            ("claude", "spare", 80),
            ("claude", "tight", 10),
        ],
    );

    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);
    let gated_obj = serde_json::json!({
        "profile": "gated",
        "prompt": "ship it"
    });
    assert_eq!(
        wf_room.admit(),
        Admit::Go,
        "admit must not hold on pre-middleware headroom"
    );
    let spare_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 1,
        attempt: 1,
    };
    let spare_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &gated_obj,
        &room.repo,
        &spare_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(spare_outcome, Launched::Started { .. }),
        "expected launch once middleware moved seat to spare account, got {spare_outcome:?}"
    );
    for ticket in queue_tickets() {
        std::fs::remove_file(ticket).unwrap();
    }

    let hold_run = WorkflowRunId::new();
    let hold_room: Rc<dyn Room> = Rc::new(WorkflowRoom::new(room.store.paths(), &hold_run));
    publish_five_hour_left(
        room.store.runtime_paths(),
        &[
            ("claude", "default", 80),
            ("claude", "spare", 80),
            ("claude", "tight", 10),
        ],
    );
    room.write_middleware(
        "to-tight",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, account: "tight" });
        }
        "#,
    );
    let _machine = write_mw_config("to-tight");
    let rows_before_hold = room.store.snapshot_cached().unwrap().agents.len();
    let hold_start = crate::harness::workflow_run::Start {
        id: hold_run.clone(),
        origin: crate::store::workflow_run::Origin::Script(
            "export const meta = { name: 'mw-headroom-hold', description: 'test' }\n\
             export default async function () { return await agent({ profile: 'gated', worktree: 'wt-headroom-hold', prompt: 'p' }); }"
                .to_owned(),
        ),
        args: None,
        checkout: room.repo.clone(),
        max_launches: None,
        timeout: None,
        give_up: Some("1h".to_owned()),
        skip_capacity: false,
        starter: crate::store::workflow_run::Starter::Hand,
        parent_run: None,
        depth: 0,
        check_loads: true,
    };
    crate::harness::workflow_run::create(room.store.paths(), &hold_room, hold_start).unwrap();
    let status =
        crate::harness::workflow_run::advance(room.store.paths(), &hold_room, &hold_run).unwrap();
    assert!(status.ended.is_none());
    let hold_record = crate::store::workflow_run::load(&room.store.paths().workflow_run(&hold_run))
        .unwrap()
        .unwrap();
    assert_eq!(hold_record.launches, 0);
    assert_eq!(hold_record.open[&1].attempt, 0);
    match &hold_record.open[&1].work {
        crate::store::workflow_run::Work::Held {
            hold:
                crate::store::workflow_run::Hold::Room {
                    reason,
                    kind: None,
                    key: None,
                },
            ..
        } => {
            assert!(
                reason.contains("gated") && reason.contains("waits for headroom"),
                "unexpected headroom hold reason: {reason}"
            );
        }
        other => panic!("expected headroom hold after rewrite to tight account, got {other:?}"),
    }
    assert!(
        queue_tickets().is_empty(),
        "headroom hold must not write a start-throttle ticket"
    );
    let wt_path =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "wt-headroom-hold")
            .unwrap();
    assert!(!wt_path.exists());
    assert_eq!(
        room.store.snapshot_cached().unwrap().agents.len(),
        rows_before_hold
    );

    publish_five_hour_left(
        room.store.runtime_paths(),
        &[
            ("claude", "default", 10),
            ("claude", "spare", 80),
            ("claude", "tight", 10),
        ],
    );
    room.write_middleware(
        "to-loose",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, profile: "loose" });
        }
        "#,
    );
    let _machine = write_mw_config("to-loose");
    let loose_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 2,
        attempt: 1,
    };
    let loose_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &gated_obj,
        &room.repo,
        &loose_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(loose_outcome, Launched::Started { .. }),
        "expected launch when middleware rewrote gated profile to loose, got {loose_outcome:?}"
    );
    for ticket in queue_tickets() {
        std::fs::remove_file(ticket).unwrap();
    }

    room.write_middleware(
        "to-gated",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, profile: "gated" });
        }
        "#,
    );
    let _machine = write_mw_config("to-gated");
    let loose_obj = serde_json::json!({
        "profile": "loose",
        "prompt": "ship it"
    });
    let gated_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 3,
        attempt: 1,
    };
    let gated_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &loose_obj,
        &room.repo,
        &gated_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(
            gated_outcome,
            Launched::Held {
                ref reason,
                kind: None,
                key: None,
            } if reason.contains("gated") && reason.contains("waits for headroom")
        ),
        "expected headroom hold when middleware rewrote loose to gated, got {gated_outcome:?}"
    );

    let skip_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 4,
        attempt: 1,
    };
    let skip_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &loose_obj,
        &room.repo,
        &skip_pin,
        true,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(skip_outcome, Launched::Started { .. }),
        "skip_capacity=true must bypass headroom hold, got {skip_outcome:?}"
    );
    for ticket in queue_tickets() {
        std::fs::remove_file(ticket).unwrap();
    }

    room.write_middleware(
        "to-bad-headroom",
        r#"
        export default function (req, _ctx, next) {
            return next({ ...req, profile: "bad_headroom" });
        }
        "#,
    );
    let _machine = write_mw_config("to-bad-headroom");
    let bad_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 5,
        attempt: 1,
    };
    let bad_outcome = wf_room.launch(
        crate::harness::block::BlockName::Agent,
        &loose_obj,
        &room.repo,
        &bad_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(bad_outcome, Launched::Refused(ref reason) if reason.contains("headroom")),
        "malformed headroom on accepted profile must return Launched::Refused, got {bad_outcome:?}"
    );
}

#[test]
fn workflow_team_headroom_runs_on_middleware_accepted_seats() {
    let name = concat!(
        module_path!(),
        "::workflow_team_headroom_runs_on_middleware_accepted_seats"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WF_HEADROOM_TEAM", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    let spare_home = room._dir.path().join("claude-spare");
    let tight_home = room._dir.path().join("claude-tight");
    std::fs::create_dir_all(&spare_home).unwrap();
    std::fs::create_dir_all(&tight_home).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead_gated.md"),
        "---\ndescription: Lead\nmodel: sonnet\nheadroom: \"5h.left>=50\"\n---\nLead.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/worker_gated.md"),
        "---\ndescription: Worker\nmodel: sonnet\nheadroom: \"5h.left>=25\"\n---\nWorker.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo_gated.md"),
        "---\ndescription: Gated team\nstages: [Build]\nroles:\n  - role: lead\n    profile: lead_gated\n    owns: [Build]\n  - role: worker\n    profile: worker_gated\nleader: lead\nlayout: lead,worker\n---\nDuo.\n",
    )
    .unwrap();

    let accounts_toml = format!(
        "[accounts.claude.spare]\nhome = {:?}\n\n[accounts.claude.tight]\nhome = {:?}\n",
        spare_home.display().to_string(),
        tight_home.display().to_string(),
    );
    let write_mw_config = |mw: &str| {
        let machine = room.write_config(&format!(
            "[middleware]\nlaunch = [\"{mw}\"]\n\n{accounts_toml}"
        ));
        crate::config::forget_loop_memos();
        machine
    };

    room.write_middleware(
        "lead-spare",
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat && ctx.seat.role === "lead") {
                return next({ ...req, account: "spare" });
            }
            return next(req);
        }
        "#,
    );
    let machine = write_mw_config("lead-spare");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "spare", &machine);
    room.setup_provider("claude", "tight", &machine);

    publish_five_hour_left(
        room.store.runtime_paths(),
        &[
            ("claude", "default", 30),
            ("claude", "spare", 80),
            ("claude", "tight", 10),
        ],
    );

    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);
    let team_obj = serde_json::json!({
        "team": "duo_gated",
        "worktree": "wt-duo-headroom",
        "prompt": "ship it"
    });
    assert_eq!(
        wf_room.admit(),
        Admit::Go,
        "team admit must not hold on pre-middleware headroom"
    );

    let pass_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 1,
        attempt: 1,
    };
    let req = wf_room
        .build_open_request_for_test(
            crate::harness::block::BlockName::Team,
            &team_obj,
            &room.repo,
            &pass_pin,
            false,
            &crate::harness::workflow_run::StepScope::Doorway,
        )
        .unwrap();
    let prepared = prepare_layout(req, &mut RecordingInteraction::default())
        .expect("moving lead seat to spare must satisfy team headroom");
    assert!(matches!(prepared, Preparation::Prepared(_)));
    drop(prepared);

    room.write_middleware(
        "worker-tight",
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat && ctx.seat.role === "lead") {
                return next({ ...req, account: "spare" });
            }
            if (ctx.seat && ctx.seat.role === "worker") {
                return next({ ...req, account: "tight" });
            }
            return next(req);
        }
        "#,
    );
    let _machine = write_mw_config("worker-tight");
    let hold_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 2,
        attempt: 1,
    };
    let hold_outcome = wf_room.launch(
        crate::harness::block::BlockName::Team,
        &team_obj,
        &room.repo,
        &hold_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(
            hold_outcome,
            Launched::Held {
                ref reason,
                kind: None,
                key: None,
            } if reason.contains("duo_gated.worker") && reason.contains("waits for headroom")
        ),
        "expected team headroom hold on worker seat rewritten to tight, got {hold_outcome:?}"
    );
    assert!(
        queue_tickets().is_empty(),
        "team headroom hold must not leave a start-throttle ticket"
    );
    let wt_path =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "wt-duo-headroom")
            .unwrap();
    assert!(!wt_path.exists());
    assert!(room.store.snapshot_cached().unwrap().agents.is_empty());

    room.write_middleware(
        "worker-tight-oversized",
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat && ctx.seat.role === "lead") {
                return limit(next({ ...req, account: "spare" }), "x", 1);
            }
            if (ctx.seat && ctx.seat.role === "worker") {
                return label(next({ ...req, account: "tight" }), "x");
            }
            return next(req);
        }
        "#,
    );
    let oversized_machine = write_mw_config("worker-tight-oversized");
    let _ = std::fs::remove_file(super::super::middleware::log_path());
    let oversized_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 3,
        attempt: 1,
    };
    let oversized_outcome = wf_room.launch(
        crate::harness::block::BlockName::Team,
        &team_obj,
        &room.repo,
        &oversized_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(
            oversized_outcome,
            Launched::PolicyRefused(ref reason)
                if reason.contains("limit `x` allows at most 1") && reason.contains("2 seats")
        ),
        "oversized team step short on headroom must return PolicyRefused, got {oversized_outcome:?}"
    );
    let log_records = read_middleware_log_records();
    assert_eq!(log_records.len(), 1, "{log_records:#?}");
    assert_eq!(
        log_records[0].seat.as_deref(),
        Some("seat 0 (duo_gated.lead)")
    );
    assert!(matches!(
        log_records[0].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Reject { ref reason, .. }
            if reason.contains("limit `x` allows at most 1") && reason.contains("2 seats")
    ));

    let refused_run = WorkflowRunId::new();
    let refused_room: std::rc::Rc<dyn Room> =
        std::rc::Rc::new(WorkflowRoom::new(room.store.paths(), &refused_run));
    let refused_start = crate::harness::workflow_run::Start {
        id: refused_run.clone(),
        origin: crate::store::workflow_run::Origin::Script(
            "export const meta = { name: 'mw-headroom-oversized', description: 'test' }\n\
             export default async function () { return await team({ team: 'duo_gated', worktree: 'wt-duo-headroom', prompt: 'ship it' }); }"
                .to_owned(),
        ),
        args: None,
        checkout: room.repo.clone(),
        max_launches: None,
        timeout: None,
        give_up: Some("1h".to_owned()),
        skip_capacity: false,
        starter: crate::store::workflow_run::Starter::Hand,
        parent_run: None,
        depth: 0,
        check_loads: true,
    };
    crate::harness::workflow_run::create(room.store.paths(), &refused_room, refused_start).unwrap();
    let refused_status =
        crate::harness::workflow_run::advance(room.store.paths(), &refused_room, &refused_run)
            .unwrap();
    assert!(
        matches!(
            refused_status.ended,
            Some(crate::store::workflow_run::Ending::Failed {
                launch_refused: true,
                ..
            })
        ),
        "expected launch_refused ending, got {refused_status:?}"
    );
    let refused_record =
        crate::store::workflow_run::load(&room.store.paths().workflow_run(&refused_run))
            .unwrap()
            .unwrap();
    assert!(
        matches!(
            refused_record.ended.as_ref().map(|ended| &ended.ending),
            Some(crate::store::workflow_run::Ending::Failed {
                launch_refused: true,
                ..
            })
        ),
        "expected launch_refused persisted on run record, got {refused_record:?}"
    );

    let mut plain_wf_req = room.layout_request(
        oversized_machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo_gated"),
                LaunchKnobs::default(),
            ),
            cohort: CohortRequest {
                worktree: Some("wt-duo-headroom".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    plain_wf_req.starter = Starter::Workflow;
    plain_wf_req.skip_capacity = false;
    let plain_err = match prepare_layout(plain_wf_req, &mut RecordingInteraction::default()) {
        Ok(_) => {
            panic!("non-run workflow prepare_layout oversized team short on headroom must reject")
        }
        Err(err) => err,
    };
    assert!(
        matches!(
            plain_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Reject { reason, .. })
                if reason.contains("limit `x` allows at most 1") && reason.contains("2 seats")
        ),
        "expected MiddlewareError::Reject before HeadroomHold in prepare_layout, got {plain_err:#}"
    );

    room.write_middleware(
        "worker-tight-within-limit",
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat && ctx.seat.role === "lead") {
                return limit(next({ ...req, account: "spare" }), "x", 2);
            }
            if (ctx.seat && ctx.seat.role === "worker") {
                return label(next({ ...req, account: "tight" }), "x");
            }
            return next(req);
        }
        "#,
    );
    let _machine = write_mw_config("worker-tight-within-limit");
    let within_pin = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 4,
        attempt: 1,
    };
    let within_outcome = wf_room.launch(
        crate::harness::block::BlockName::Team,
        &team_obj,
        &room.repo,
        &within_pin,
        false,
        &crate::harness::workflow_run::StepScope::Doorway,
        None,
    );
    assert!(
        matches!(
            within_outcome,
            Launched::Held {
                ref reason,
                kind: None,
                key: None,
            } if reason.contains("duo_gated.worker") && reason.contains("waits for headroom")
        ),
        "short-headroom step within limits must still be held, got {within_outcome:?}"
    );
    assert!(queue_tickets().is_empty());
    assert!(!wt_path.exists());
}

fn read_middleware_log_records() -> Vec<super::super::middleware::MiddlewareLogRecord> {
    let path = super::super::middleware::log_path();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn middleware_machine_log_records_launch_outcomes_load_errors_and_dedupes_repeated_holds() {
    let name = concat!(
        module_path!(),
        "::middleware_machine_log_records_launch_outcomes_load_errors_and_dedupes_repeated_holds"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_MACHINE_LOG_OUTCOMES", &[]) {
        return;
    }

    let room = TestRoom::new();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/lead_log.md"),
        "---\ndescription: Lead\nmodel: sonnet\n---\nLead.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("agents/worker_log.md"),
        "---\ndescription: Worker\nmodel: sonnet\n---\nWorker.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo_log.md"),
        "---\ndescription: Log test team\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: lead_log\n    owns: [Plan]\n  - role: worker\n    profile: worker_log\n    owns: [Build]\nleader: lead\nlayout: lead,worker\n---\nDuo.\n",
    )
    .unwrap();

    room.write_middleware(
        "quiet-pass",
        "export default (req, _ctx, next) => next(req);\n",
    );
    room.write_middleware(
        "logged-pass",
        r#"
        export default function (req, _ctx, next) {
            log("accepted after check");
            return next(req);
        }
        "#,
    );
    room.write_middleware(
        "deny-all",
        r#"
        export default function () {
            log("about to reject");
            return reject("blocked by policy", ["pick another profile"]);
        }
        "#,
    );
    room.write_middleware(
        "fault-after-log",
        r#"
        export default function () {
            log("before crash");
            throw new Error("boom in chain");
        }
        "#,
    );

    let clock = FakeGateClock::now();
    let t_phase_b = timestamp_from_ms(clock.now_ms() + 2_000);
    let t_release = timestamp_from_ms(clock.now_ms() + 3_000);
    room.write_middleware(
        "team-hold-then-release",
        &format!(
            r#"
            export default function (req, ctx, next) {{
                log("evaluating " + (ctx.seat && ctx.seat.role ? ctx.seat.role : "solo"));
                if (ctx.seat && ctx.seat.role === "worker") {{
                    const now = Date.parse(ctx.now);
                    if (now < Date.parse("{t_phase_b}")) {{
                        return hold("busy A", {{ key: "maint" }});
                    }}
                    if (now < Date.parse("{t_release}")) {{
                        return hold("busy B", {{ key: "maint" }});
                    }}
                }}
                return next(req);
            }}
            "#
        ),
    );

    let machine_logged = room.write_config("[middleware]\nlaunch = [\"logged-pass\"]\n");
    room.setup_provider("claude", "default", &machine_logged);
    let effective = crate::config::effective::load(&machine_logged, &room.repo).unwrap();
    let chain = super::super::middleware::load_launch_chain(&machine_logged.middleware).unwrap();
    let now = timestamp_from_ms(clock.now_ms());
    let facts = super::super::seat_resolver::ResolveFacts::read(
        room.store.runtime_paths(),
        room.store.paths(),
        &room.repo,
        &machine_logged,
        now,
    );
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx_input = super::super::middleware::build_launch_ctx_input(
        &chain,
        super::super::middleware::LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: super::super::middleware::LaunchCtxPaths::Pending {
                cwd: None,
                workspace: &room.workspace,
                worktree_config: &machine_logged.agents.worktree,
                worktree_name: None,
            },
            facts: super::super::middleware::LaunchFactScope {
                runtime: room.store.runtime_paths(),
                state: room.store.paths(),
                workspace: &room.workspace,
                machine: &machine_logged,
                room_accounts: &facts.room_accounts,
            },
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap();
    let base_seat = crate::harness::seat::SeatRequest::for_profile("claude");
    let knobs = LaunchKnobs::default();
    let pass_req = super::super::seat_resolver::LayoutPassRequest {
        seat: &base_seat,
        knobs: &knobs,
        scope: crate::config::effective::ProfileScope::Agents,
        prompt: None,
        budget: None,
        lane: None,
        enforce_name_cardinality: false,
        embedded: crate::harness::plan::EmbeddedAdmission::None,
        teams_scene: false,
        one_seat: false,
        single_agent_only: false,
        call: None,
        leader_default_mode: None,
        disallow_team: false,
        cohort_probe: None,
    };
    let pass_outcome = match super::super::seat_resolver::resolve_layout_pass_with_chain(
        &pass_req,
        None,
        &machine_logged,
        &effective,
        &facts,
        &chain,
        ctx_input.as_ref(),
    ) {
        Ok(outcome) => outcome,
        Err(err) => panic!("expected ready layout pass: {:#}", err.error.source),
    };
    assert!(matches!(
        pass_outcome,
        super::super::seat_resolver::LayoutPassOutcome::Ready(ref pass) if pass.traces.len() == 1
    ));
    assert!(
        !super::super::middleware::log_path().exists(),
        "write-free evaluation seam must not create middleware.log.jsonl"
    );

    let machine_quiet = room.write_config("[middleware]\nlaunch = [\"quiet-pass\"]\n");
    let _ = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine_quiet,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &clock,
    )
    .unwrap();
    assert!(read_middleware_log_records().is_empty());

    let _ = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine_logged,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &clock,
    )
    .unwrap();
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].origin, "typed");
    assert_eq!(records[0].seat.as_deref(), Some("claude"));
    assert!(matches!(
        records[0].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));
    assert!(records[0].load_error.is_none());
    assert_eq!(records[0].trace.as_ref().unwrap().logs.len(), 1);

    let machine_reject = room.write_config("[middleware]\nlaunch = [\"deny-all\"]\n");
    let _ = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine_reject.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &clock,
    )
    .err()
    .expect("deny-all must reject");
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 2);
    assert!(matches!(
        &records[1].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Reject { reason, fixes, .. }
            if reason == "blocked by policy" && fixes == &vec!["pick another profile".to_owned()]
    ));

    let machine_fault = room.write_config("[middleware]\nlaunch = [\"fault-after-log\"]\n");
    let _ = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine_fault,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &clock,
    )
    .err()
    .expect("fault-after-log must fail");
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 3);
    assert!(matches!(
        &records[2].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Fault { message, .. }
            if message.contains("boom in chain")
    ));
    assert_eq!(
        records[2].trace.as_ref().unwrap().logs[0].message,
        "before crash"
    );

    let machine_missing = room.write_config("[middleware]\nlaunch = [\"does-not-exist\"]\n");
    let _ = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine_missing,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &clock,
    )
    .err()
    .expect("missing middleware must fail");
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 4);
    assert_eq!(records[3].seat, None);
    assert_eq!(records[3].trace, None);
    assert!(matches!(
        &records[3].load_error,
        Some(err) if err.stem.as_deref() == Some("does-not-exist")
    ));

    let machine_hold = room.write_config(
        "[throttle]\nwait-timeout = \"60s\"\n[middleware]\nlaunch = [\"team-hold-then-release\"]\n",
    );
    let _ = super::super::prepare_layout_with_clock(
        room.layout_request(
            machine_hold,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo_log"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &clock,
    )
    .unwrap();
    assert_eq!(clock.elapsed_ms(), 3_000);
    let records = read_middleware_log_records();
    assert_eq!(
        records.len(),
        10,
        "7 attempts (4 busy A, 2 busy B, 1 ready) must write 2 seats x 3 distinct phases = 6 records: {records:#?}"
    );
    assert_eq!(records[4].seat.as_deref(), Some("seat 0 (duo_log.lead)"));
    assert!(matches!(
        records[4].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));
    assert_eq!(records[5].seat.as_deref(), Some("seat 1 (duo_log.worker)"));
    assert!(matches!(
        &records[5].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Hold { reason, key, .. }
            if reason == "busy A" && key == "maint"
    ));
    assert_eq!(records[6].seat.as_deref(), Some("seat 0 (duo_log.lead)"));
    assert_eq!(records[7].seat.as_deref(), Some("seat 1 (duo_log.worker)"));
    assert!(matches!(
        &records[7].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Hold { reason, key, .. }
            if reason == "busy B" && key == "maint"
    ));
    assert_eq!(records[8].seat.as_deref(), Some("seat 0 (duo_log.lead)"));
    assert!(matches!(
        records[8].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));
    assert_eq!(records[9].seat.as_deref(), Some("seat 1 (duo_log.worker)"));
    assert!(matches!(
        records[9].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));

    let sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "do work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    let _ = prepare_supervised(
        &sup_req,
        room.supervised_context(machine_reject.clone()),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("supervised deny-all must reject");
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 11);
    assert!(matches!(
        records[10].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Reject { .. }
    ));

    let off_start = super::super::refill::OffKernelStart::human(
        &room.workspace,
        &room.store,
        &machine_reject,
        None,
    );
    room.seed_agent(
        "claude",
        "src-1",
        "src",
        LaunchLogin::RoomDefault,
        LaunchParams::default(),
    );
    let snapshot = room.store.snapshot_cached().unwrap();
    let source_meta = super::super::middleware::seat_source_context(&snapshot.agents[0], &[]);
    let _ = super::super::refill::run_off_kernel_chain(
        &off_start,
        &mut RecordingInteraction::default(),
        |attempt| {
            let meta = super::super::refill::SingleSeatMeta {
                checkout: &room.repo,
                team: None,
                role: None,
                prompt: None,
                source: &source_meta,
            };
            attempt.evaluate_single_seat::<()>(&base_seat, &meta, |_, _| {
                unreachable!("deny-all rejects before next")
            })
        },
    )
    .expect_err("off-kernel deny-all must reject");
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 12);
    assert!(matches!(
        records[11].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Reject { .. }
    ));

    let machine_logged_post_pass = room.write_config("[middleware]\nlaunch = [\"logged-pass\"]\n");
    let mut bad_wt_layout = room.layout_request(
        machine_logged_post_pass.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            cohort: super::super::CohortRequest {
                worktree: Some("root".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    bad_wt_layout.starter = Starter::Agent;
    let _ = super::super::prepare_layout_with_clock(
        bad_wt_layout,
        &mut RecordingInteraction::default(),
        &clock,
    )
    .err()
    .expect("post-pass worktree admission must refuse `root`");
    let records = read_middleware_log_records();
    assert_eq!(
        records.len(),
        13,
        "post-pass layout error with a log line must still write one record: {records:#?}"
    );
    assert!(matches!(
        records[12].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));
    assert_eq!(
        records[12].trace.as_ref().unwrap().logs[0].message,
        "accepted after check"
    );

    let mut bad_wt_sup = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "do work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    bad_wt_sup.worktree = Some("root".into());
    let _ = prepare_supervised(
        &bad_wt_sup,
        room.supervised_context(machine_logged_post_pass),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("post-pass supervised worktree admission must refuse `root`");
    let records = read_middleware_log_records();
    assert_eq!(
        records.len(),
        14,
        "post-pass supervised error with a log line must still write one record: {records:#?}"
    );
    assert!(matches!(
        records[13].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));
    assert_eq!(
        records[13].trace.as_ref().unwrap().logs[0].message,
        "accepted after check"
    );
}

#[test]
fn workflow_step_machine_log_dedupes_unchanged_hold_across_advances() {
    let name = concat!(
        module_path!(),
        "::workflow_step_machine_log_dedupes_unchanged_hold_across_advances"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WF_HOLD_DEDUPE", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    let write_mw = |body: &str| {
        room.write_middleware("wf-gate", body);
        let machine = room.write_config("[middleware]\nlaunch = [\"wf-gate\"]\n");
        crate::config::forget_loop_memos();
        machine
    };
    let machine = write_mw(
        r#"
        export default function () {
            return hold("window closed", { key: "maint" });
        }
        "#,
    );
    room.setup_provider("claude", "default", &machine);

    let wf_run = WorkflowRunId::new();
    let wf_room: std::rc::Rc<dyn Room> =
        std::rc::Rc::new(WorkflowRoom::new(room.store.paths(), &wf_run));
    let start = crate::harness::workflow_run::Start {
        id: wf_run.clone(),
        origin: crate::store::workflow_run::Origin::Script(
            "export const meta = { name: 'mw-hold-dedupe', description: 'test' }\n\
             export default async function () { return await agent({ profile: 'claude', prompt: 'p' }); }"
                .to_owned(),
        ),
        args: None,
        checkout: room.repo.clone(),
        max_launches: None,
        timeout: None,
        give_up: Some("1h".to_owned()),
        skip_capacity: false,
        starter: crate::store::workflow_run::Starter::Hand,
        parent_run: None,
        depth: 0,
        check_loads: true,
    };
    crate::harness::workflow_run::create(room.store.paths(), &wf_room, start).unwrap();

    let _ = crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].origin, "workflow");
    assert!(matches!(
        &records[0].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Hold { reason, key, .. }
            if reason == "window closed" && key == "maint"
    ));

    let _ = crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    assert_eq!(
        read_middleware_log_records().len(),
        1,
        "unchanged workflow hold across advances must not write a duplicate record"
    );

    let _ = write_mw(
        r#"
        export default function () {
            return hold("window reopening", { key: "maint" });
        }
        "#,
    );
    let _ = crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 2);
    assert!(matches!(
        &records[1].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Hold { reason, key, .. }
            if reason == "window reopening" && key == "maint"
    ));

    let _ = crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    assert_eq!(read_middleware_log_records().len(), 2);

    let _ = write_mw(
        r#"
        export default function (req, _ctx, next) {
            log("released");
            return next(req);
        }
        "#,
    );
    let _ = crate::harness::workflow_run::advance(room.store.paths(), &wf_room, &wf_run).unwrap();
    let records = read_middleware_log_records();
    assert_eq!(records.len(), 3);
    assert!(matches!(
        records[2].trace.as_ref().unwrap().result,
        crate::harness::middleware::TraceOutcome::Plan { .. }
    ));
    assert_eq!(
        records[2].trace.as_ref().unwrap().logs[0].message,
        "released"
    );
}

fn launch_reservation_files() -> Vec<String> {
    let dir = crate::disk::paths::launch_reservations_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            (!name.starts_with('.')).then_some(name)
        })
        .collect();
    names.sort();
    names
}

#[test]
fn attempt_loop_routes_labeled_typed_off_kernel_and_gated_reservations() {
    let throttle = throttle_config_from_toml("wait-timeout = '5s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "nightly",
        automation_stamped: true,
        skip_capacity: false,
    };
    let ws = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let seat = crate::harness::throttle::LaunchReservationSeat {
        seat_id: AgentSessionId::from("seat-route-1"),
        workspace_id: ws,
        labels: vec!["heavy".to_owned()],
    };

    let seat_limit = SeatLimit {
        seat: "claude".to_owned(),
        trace_index: None,
        key: "heavy".to_owned(),
        max: 2,
        per: None,
        file: PathBuf::from("/mw/lim.js"),
        reason: None,
    };
    let excluded_src = AgentSessionId::from("molt-src-1");

    let mut unlabeled_calls = 0usize;
    let _ = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, _call| {
            unlabeled_calls += 1;
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: Vec::new(),
                limits: Vec::new(),
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("unlabeled typed");
    assert_eq!(unlabeled_calls, 0);

    let mut typed_reserved = Vec::new();
    let mut typed_limits = Vec::new();
    let mut typed_exclude = None;
    let _ = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, call| {
            let AdmissionCall::ReserveOnly {
                reservations,
                limits,
                exclude_launch,
            } = call
            else {
                panic!("labeled typed must use ReserveOnly");
            };
            typed_reserved = reservations.to_vec();
            typed_limits = limits.to_vec();
            typed_exclude = exclude_launch.cloned();
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: vec![seat.clone()],
                limits: vec![seat_limit.clone()],
                exclude_launch: Some(excluded_src.clone()),
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("labeled typed");
    let expected_heavy = vec![crate::harness::throttle::LabelLimit {
        key: "heavy".to_owned(),
        max: 2,
        per: None,
    }];
    assert_eq!(typed_reserved, vec![seat.clone()]);
    assert_eq!(typed_limits, expected_heavy);
    assert_eq!(typed_exclude, Some(excluded_src.clone()));

    let mut off_kernel_reserved = Vec::new();
    let mut off_kernel_limits = Vec::new();
    let _ = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, call| {
            let AdmissionCall::ReserveOnly {
                reservations,
                limits,
                ..
            } = call
            else {
                panic!("labeled off-kernel automated must use ReserveOnly");
            };
            off_kernel_reserved = reservations.to_vec();
            off_kernel_limits = limits.to_vec();
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: vec![seat.clone()],
                limits: vec![seat_limit.clone()],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("labeled off-kernel");
    assert_eq!(off_kernel_reserved, vec![seat.clone()]);
    assert_eq!(off_kernel_limits, expected_heavy);

    let mut auto_reserved = Vec::new();
    let mut auto_limits = Vec::new();
    let _ = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, call| {
            let AdmissionCall::AutomatedShot { request, .. } = call else {
                panic!("labeled gated automated must use AutomatedShot");
            };
            auto_reserved = request.reservations.to_vec();
            auto_limits = request.limits.to_vec();
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: vec![seat.clone()],
                limits: vec![seat_limit.clone()],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("labeled gated automated");
    assert_eq!(auto_reserved, vec![seat.clone()]);
    assert_eq!(auto_limits, expected_heavy);

    let mut wf_reserved = Vec::new();
    let mut wf_limits = Vec::new();
    let _ = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, call| {
            let AdmissionCall::WorkflowOnce { request, skip } = call else {
                panic!("labeled workflow step must use WorkflowOnce");
            };
            assert!(!skip);
            wf_reserved = request.reservations.to_vec();
            wf_limits = request.limits.to_vec();
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: vec![seat.clone()],
                limits: vec![seat_limit.clone()],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("labeled workflow step");
    assert_eq!(wf_reserved, vec![seat]);
    assert_eq!(wf_limits, expected_heavy);
}

#[test]
fn labeled_typed_and_reconcile_only_reservation_lifecycle() {
    let name = concat!(
        module_path!(),
        "::labeled_typed_and_reconcile_only_reservation_lifecycle"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_RESERVE_TYPED", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    let plain_machine = room.write_config("");
    room.setup_provider("claude", "default", &plain_machine);

    let throttle_lock = crate::disk::paths::loop_throttle_queue_lock();
    let _unlabeled = prepare_layout(
        room.layout_request(
            plain_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("unlabeled typed prepares");
    assert!(
        !throttle_lock.exists(),
        "unlabeled typed launch must not touch throttle.lock"
    );
    assert!(launch_reservation_files().is_empty());

    room.write_middleware(
        "tag-heavy",
        "export default (req, _ctx, next) => label(next(req), 'heavy');\n",
    );
    let labeled_machine = room.write_config("[middleware]\nlaunch = [\"tag-heavy\"]\n");

    let Preparation::Prepared(prepared_abort) = prepare_layout(
        room.layout_request(
            labeled_machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("labeled typed prepares") else {
        panic!("expected prepared");
    };
    assert!(
        queue_tickets().is_empty(),
        "labeled typed launch must take no throttle ticket"
    );
    let files = launch_reservation_files();
    assert_eq!(
        files.len(),
        1,
        "labeled typed launch must reserve between admission and commit: {files:?}"
    );
    drop(prepared_abort);
    assert!(
        launch_reservation_files().is_empty(),
        "dropping prepared typed launch must unlink reservation"
    );

    let Preparation::Prepared(prepared_commit) = prepare_layout(
        room.layout_request(
            labeled_machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("labeled typed prepares for commit") else {
        panic!("expected prepared");
    };
    let files = launch_reservation_files();
    assert_eq!(files.len(), 1);
    let reserved_id = files[0].strip_suffix(".json").unwrap().to_owned();
    let PreparedState::Layout(prepared_layout) = prepared_commit.state else {
        panic!("expected layout state");
    };
    let super::super::execute::SettledLayout::Fresh(fresh) =
        super::super::settle_layout(*prepared_layout, &mut RecordingInteraction::default())
            .expect("settle layout")
    else {
        panic!("expected fresh launch");
    };
    let backend = crate::launcher::test_backend::Backend::default();
    let super::super::LaunchOutcome::Opened(opened) = super::super::execute::open_fresh_for_test(
        *fresh,
        prepared_commit.leader_run,
        &mut RecordingInteraction::default(),
        &backend,
    )
    .expect("open fresh") else {
        panic!("expected opened");
    };
    assert_eq!(
        opened.identities[0].agent_id.as_str(),
        reserved_id,
        "committed row agent_id must equal reserved seat_id"
    );
    assert!(
        launch_reservation_files().is_empty(),
        "reservation must be released right after commit"
    );

    let bad_wt_err = prepare_layout(
        room.layout_request(
            labeled_machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("root".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    );
    assert!(bad_wt_err.is_err());
    assert!(
        launch_reservation_files().is_empty(),
        "post-admission refusal must leave no reservation"
    );

    room.write_duo_team();
    let duo_machine = room.write_config("[middleware]\nlaunch = [\"tag-heavy\"]\n");
    let wt = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &duo_machine.agents.worktree,
        Some("feat"),
        None,
        crate::worktree::LaunchBase::Team,
    )
    .unwrap();
    room.setup_provider("codex", "default", &duo_machine);
    room.trust_dir("claude", "default", &duo_machine, &wt.cwd);
    room.trust_dir("codex", "default", &duo_machine, &wt.cwd);
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt.cwd.to_string_lossy().into_owned(),
    );
    room.seed_agent_at(
        "claude",
        "launch_feat-lead",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("lead".to_owned()),
            profile: Some("lead_prof".to_owned()),
            lane: Some(lane.clone()),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_feat-lead"),
        "live-feat-lead-session",
        &wt.cwd,
    );
    room.seed_agent_at(
        "codex",
        "launch_feat-worker",
        "worker",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("worker".to_owned()),
            profile: Some("worker_prof".to_owned()),
            lane: Some(lane),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "codex",
        &AgentSessionId::from("launch_feat-worker"),
        "live-feat-worker-session",
        &wt.cwd,
    );
    let _ = std::fs::remove_file(&throttle_lock);
    let Preparation::Prepared(prepared_reconcile) = prepare_layout(
        room.layout_request(
            duo_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("reconcile-only prepares") else {
        panic!("expected prepared reconcile-only layout");
    };
    assert!(
        launch_reservation_files().is_empty(),
        "labeled reconcile-only launch must not reserve"
    );
    assert!(
        !throttle_lock.exists(),
        "labeled reconcile-only launch must not touch throttle.lock"
    );
    let PreparedState::Layout(reconcile_layout) = prepared_reconcile.state else {
        panic!("expected layout state");
    };
    assert!(
        matches!(
            super::super::settle_layout(*reconcile_layout, &mut RecordingInteraction::default())
                .expect("reconcile-only settles"),
            super::super::execute::SettledLayout::Handled(
                super::super::LaunchOutcome::Existing { .. }
            )
        ),
        "reconcile-only launch must settle as Existing"
    );
}

#[test]
fn labeled_automated_and_workflow_step_reservation_lifecycle() {
    let name = concat!(
        module_path!(),
        "::labeled_automated_and_workflow_step_reservation_lifecycle"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_RESERVE_AUTO_WF", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_middleware(
        "tag-auto",
        "export default (req, _ctx, next) => label(next(req), 'gpu');\n",
    );
    let machine = room.write_config(
        "[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"1s\"\n\
         [middleware]\nlaunch = [\"tag-auto\"]\n",
    );
    room.setup_provider("claude", "default", &machine);

    let blocker = write_live_admitted_ticket(&room.repo);
    let mut held_req = room.layout_request(
        machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    held_req.starter = Starter::Agent;
    let err = prepare_layout(held_req, &mut RecordingInteraction::default())
        .err()
        .expect("automated launch behind live ticket must hold and time out");
    assert!(err.downcast_ref::<ThrottleError>().is_some(), "{err:#}");
    assert!(
        launch_reservation_files().is_empty(),
        "throttle hold must write no launch reservation"
    );
    std::fs::remove_file(&blocker).unwrap();

    let mut auto_req = room.layout_request(
        machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    auto_req.starter = Starter::Agent;
    let Preparation::Prepared(prepared_auto) =
        prepare_layout(auto_req, &mut RecordingInteraction::default()).expect("automated prepares")
    else {
        panic!("expected prepared");
    };
    assert_eq!(queue_tickets().len(), 1);
    let files = launch_reservation_files();
    assert_eq!(files.len(), 1);
    let auto_reserved_id = files[0].strip_suffix(".json").unwrap().to_owned();
    let PreparedState::Layout(auto_layout) = prepared_auto.state else {
        panic!("expected layout");
    };
    let super::super::execute::SettledLayout::Fresh(auto_fresh) =
        super::super::settle_layout(*auto_layout, &mut RecordingInteraction::default()).unwrap()
    else {
        panic!("expected fresh");
    };
    let backend = crate::launcher::test_backend::Backend::default();
    let super::super::LaunchOutcome::Opened(auto_opened) =
        super::super::execute::open_fresh_for_test(
            *auto_fresh,
            prepared_auto.leader_run,
            &mut RecordingInteraction::default(),
            &backend,
        )
        .unwrap()
    else {
        panic!("expected opened");
    };
    assert_eq!(
        auto_opened.identities[0].agent_id.as_str(),
        auto_reserved_id
    );
    assert!(launch_reservation_files().is_empty());

    let wf_run = WorkflowRunId::new();
    let wf_paths = room.store.paths().workflow_run(&wf_run);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = crate::store::workflow_run::Record::sample(wf_run.clone(), &room.repo);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let wf_room = WorkflowRoom::new(room.store.paths(), &wf_run);
    let agent_obj = serde_json::json!({ "profile": "claude", "prompt": "do work" });

    let pin_held = crate::harness::workflow_run::Pin {
        run: wf_run.clone(),
        step: 1,
        attempt: 1,
    };
    let wf_held_req = wf_room
        .build_open_request_for_test(
            crate::harness::block::BlockName::Agent,
            &agent_obj,
            &room.repo,
            &pin_held,
            false,
            &crate::harness::workflow_run::StepScope::Doorway,
        )
        .unwrap();
    let wf_held = prepare_layout(wf_held_req, &mut RecordingInteraction::default())
        .err()
        .expect("workflow step over cap without skip_capacity must hold");
    assert!(
        matches!(
            wf_held.downcast_ref::<ThrottleError>(),
            Some(ThrottleError::Held { .. })
        ),
        "{wf_held:#}"
    );
    assert!(
        launch_reservation_files().is_empty(),
        "held workflow step must write no launch reservation"
    );

    let pin_skip = crate::harness::workflow_run::Pin {
        run: wf_run,
        step: 2,
        attempt: 1,
    };
    let wf_skip_req = wf_room
        .build_open_request_for_test(
            crate::harness::block::BlockName::Agent,
            &agent_obj,
            &room.repo,
            &pin_skip,
            true,
            &crate::harness::workflow_run::StepScope::Doorway,
        )
        .unwrap();
    let Preparation::Prepared(prepared_wf) =
        prepare_layout(wf_skip_req, &mut RecordingInteraction::default())
            .expect("skip_capacity workflow step must admit and reserve")
    else {
        panic!("expected prepared workflow step");
    };
    let files = launch_reservation_files();
    assert_eq!(
        files.len(),
        1,
        "skip_capacity workflow step must still write launch reservation"
    );
    let wf_reserved_id = files[0].strip_suffix(".json").unwrap().to_owned();
    let PreparedState::Ready(mut wf_fresh) = prepared_wf.state else {
        panic!("expected ready workflow step");
    };
    if wf_fresh.room.is_none() {
        wf_fresh.room = Some(std::sync::Arc::new(
            crate::room::RoomContext::live_tab(
                &wf_fresh.context.workspace,
                wf_fresh.context.machine.clone(),
                None,
            )
            .unwrap(),
        ));
    }
    let super::super::LaunchOutcome::Opened(wf_opened) =
        super::super::execute::open_fresh_for_test(
            *wf_fresh,
            prepared_wf.leader_run,
            &mut RecordingInteraction::default(),
            &backend,
        )
        .unwrap()
    else {
        panic!("expected opened workflow step");
    };
    assert_eq!(wf_opened.identities[0].agent_id.as_str(), wf_reserved_id);
    assert!(launch_reservation_files().is_empty());
}

#[test]
fn labeled_supervised_and_retry_reservation_lifecycle() {
    let name = concat!(
        module_path!(),
        "::labeled_supervised_and_retry_reservation_lifecycle"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_RESERVE_SUPERVISED", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_middleware(
        "tag-sup",
        "export default (req, _ctx, next) => label(next(req), 'sup-pool');\n",
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"tag-sup\"]\n");
    room.setup_provider("claude", "default", &machine);

    let sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "do work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    let Preparation::Prepared(prepared_abort) = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut RecordingInteraction::default(),
    )
    .expect("supervised prepares") else {
        panic!("expected prepared");
    };
    assert_eq!(launch_reservation_files().len(), 1);
    drop(prepared_abort);
    assert!(launch_reservation_files().is_empty());

    let Preparation::Prepared(prepared_ok) = prepare_supervised(
        &sup_req,
        room.supervised_context(machine.clone()),
        None,
        &mut RecordingInteraction::default(),
    )
    .expect("supervised prepares for commit") else {
        panic!("expected prepared");
    };
    let files = launch_reservation_files();
    assert_eq!(files.len(), 1);
    let reserved_id = files[0].strip_suffix(".json").unwrap().to_owned();
    let PreparedState::Ready(mut sup_fresh) = prepared_ok.state else {
        panic!("expected ready");
    };
    if sup_fresh.room.is_none() {
        sup_fresh.room = Some(Arc::new(
            crate::room::RoomContext::from_resolved(
                &room.workspace,
                machine.clone(),
                crate::ids::MuxName::Tmux,
                crate::room::RoomSizing::OrdinaryTab,
            )
            .unwrap(),
        ));
    }
    let backend = crate::launcher::test_backend::Backend::default();
    let super::super::LaunchOutcome::Opened(opened) = super::super::execute::open_fresh_for_test(
        *sup_fresh,
        prepared_ok.leader_run,
        &mut RecordingInteraction::default(),
        &backend,
    )
    .unwrap() else {
        panic!("expected opened");
    };
    assert_eq!(opened.identities[0].agent_id.as_str(), reserved_id);
    assert!(launch_reservation_files().is_empty());

    let run = opened.run.expect("supervised run");
    let retry_of = run.record.run_id.clone();
    let retry_prepared = run.retry("retry prompt".to_owned(), retry_of);
    let PreparedState::Ready(retry_fresh) = retry_prepared.state else {
        panic!("expected retry ready");
    };
    assert!(launch_reservation_files().is_empty());
    let super::super::LaunchOutcome::Opened(retried) = super::super::execute::open_fresh_for_test(
        *retry_fresh,
        retry_prepared.leader_run,
        &mut RecordingInteraction::default(),
        &backend,
    )
    .unwrap() else {
        panic!("expected retry opened");
    };
    assert_ne!(retried.identities[0].agent_id.as_str(), reserved_id);
    assert_eq!(
        retried.identities[0].launch.labels,
        ["sup-pool"].into_iter().map(str::to_owned).collect()
    );
    assert!(launch_reservation_files().is_empty());

    let transcript = room.repo.join("saved-sup.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    room.seed_agent(
        "claude",
        "saved-sup-launch",
        "saved-sup",
        LaunchLogin::RoomDefault,
        LaunchParams::default(),
    );
    let mut obs = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("saved-sup-sess")),
        crate::agents::LifecycleSignal::Ended,
    );
    obs.launch_id = Some(AgentSessionId::from("saved-sup-launch"));
    obs.transcript_path = Some(transcript.display().to_string());
    obs.worktree_path = Some(room.repo.display().to_string());
    room.store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionEnd",
            observation: &obs,
            spawned_subagents: &[],
        })
        .unwrap();

    let mut resume_layout_req = room.layout_request(
        machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            prompt: Some("continue".into()),
            ..Default::default()
        },
    );
    resume_layout_req.leader_run = Some(super::super::execute::LeaderRun {
        resume: Some(AgentSessionId::from("saved-sup-sess")),
        lifecycle: crate::store::run::RunLifecycle::Turn,
        keep: false,
        report_to: crate::agents::ReportTo::Launcher,
        timeout: None,
        retry_of: None,
        cleanup: false,
        subagent: false,
        warn: Vec::new(),
        grace: None,
        loop_task: None,
        loop_fire: None,
        loop_booked_by: Vec::new(),
        loop_on: None,
        workflow_step: None,
        reminder_section: None,
        reader: None,
        response_receipt: false,
        launched_at: None,
        completion: RunCompletion::Detached,
    });
    let _resumed = prepare_layout(resume_layout_req, &mut RecordingInteraction::default())
        .expect("resumed leader");
    assert!(
        launch_reservation_files().is_empty(),
        "resumed supervised leader must not reserve"
    );
}

#[test]
fn labeled_refill_lane_fresh_fork_and_crash_windows_lifecycle() {
    let name = concat!(
        module_path!(),
        "::labeled_refill_lane_fresh_fork_and_crash_windows_lifecycle"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_RESERVE_OFF_KERNEL", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    room.write_middleware(
        "tag-off",
        "export default (req, _ctx, next) => label(next(req), 'heavy');\n",
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"tag-off\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    let effective = crate::config::effective::load(&machine, &room.repo).unwrap();

    let resolved_team = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("duo"),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap();
    let existing_lead =
        crate::testkit::agent_state("claude", "lead-existing", jiff::Timestamp::now());
    let seeds = vec![
        crate::harness::plan::CohortSeed::Resume(Box::new(existing_lead)),
        crate::harness::plan::CohortSeed::Fresh,
    ];
    let no_overrides = LaunchOverrides::default();
    let no_resume = crate::harness::resume::ResumeOverrides::default();
    let off_start =
        super::super::refill::OffKernelStart::human(&room.workspace, &room.store, &machine, None);
    let tab = super::super::refill::RefillTab {
        source: super::super::seat_resolver::LayoutSlotSource {
            layout: &resolved_team.layout,
            teams: &resolved_team.teams,
            team_name: Some("duo"),
            effective_spec: Some("duo"),
            scope: crate::config::effective::ProfileScope::Agents,
            teams_scene: false,
        },
        seeds: &seeds,
        embedded: crate::harness::plan::EmbeddedAdmission::None,
        launch_overrides: &no_overrides,
        resume_overrides: &no_resume,
        budget: None,
        max_turns: None,
        prompt: None,
    };

    let (refill_pass, refill_guard, _) = super::super::refill::resolve_refill_layout(
        &off_start,
        &effective,
        &room.repo,
        &tab,
        &mut RecordingInteraction::default(),
    )
    .expect("refill evaluates");
    let refill_guard = refill_guard.expect("labeled refill must return reservation guard");
    let files = launch_reservation_files();
    assert_eq!(files.len(), 1, "only fresh refill seat reserves: {files:?}");
    let refill_seat_id = files[0].strip_suffix(".json").unwrap().to_owned();
    assert_eq!(
        refill_pass.seats[0]
            .cell
            .seat_id
            .as_ref()
            .map(AgentSessionId::as_str),
        Some(refill_seat_id.as_str())
    );
    let mut refill_layout = resolved_team.layout.clone();
    for (cell, seed) in refill_layout.agent_cells_mut().zip(&seeds) {
        if matches!(seed, crate::harness::plan::CohortSeed::Fresh) {
            *cell = refill_pass.seats[0].cell.clone();
        }
    }
    let refill_plan = crate::harness::plan::CohortResumePlan {
        spec: "duo".to_owned(),
        lane_label: "main".to_owned(),
        matching_lanes: 1,
        cwd: Some(room.repo.clone()),
        channel: None,
        seeds: seeds.clone(),
        fresh: Vec::new(),
        refilled: std::collections::BTreeSet::new(),
        launch_group: None,
    };
    let refill_reqs = crate::harness::plan::launch_identity_requests(
        &refill_layout,
        None,
        None,
        Some("duo"),
        None,
        None,
        Some(&refill_plan),
        None,
    )
    .unwrap();
    assert_eq!(refill_reqs.len(), 1);
    assert_eq!(refill_reqs[0].agent_id.as_str(), refill_seat_id);

    assert_eq!(
        crate::harness::throttle::label_census(None).count("heavy"),
        1,
        "live reservation before commit must count once"
    );
    let batch = room
        .store
        .begin_agent_launch_batch(
            &refill_reqs,
            AgentLaunchScope {
                session_name: room.workspace.session_name.clone(),
                cwd: room.repo.clone(),
                branch: Some("main".to_owned()),
                description: None,
            },
        )
        .unwrap();
    assert_eq!(batch.identities()[0].agent_id.as_str(), refill_seat_id);
    assert_eq!(
        crate::harness::throttle::label_census(None).count("heavy"),
        1,
        "simultaneous reservation and committed row must count once"
    );
    refill_guard.commit().expect("commit refill start");
    assert!(launch_reservation_files().is_empty());
    assert_eq!(
        crate::harness::throttle::launch_starts().count(
            "heavy",
            crate::harness::throttle::LAUNCH_START_RETENTION,
            crate::utils::time::unix_now_ms(),
        ),
        1,
        "committed refill guard must record one start"
    );
    assert_eq!(
        crate::harness::throttle::label_census(None).count("heavy"),
        1,
        "committed row still counts once after reservation release"
    );

    let mut fork_src = crate::testkit::agent_state("claude", "fork-src-1", jiff::Timestamp::now());
    fork_src.worktree_path = Some(room.repo.display().to_string());
    let fork_ctx = LaunchContext {
        workspace: room.workspace.clone(),
        store: room.store.clone(),
        machine: machine.clone(),
        mux: None,
        root: None,
        channel: None,
    };
    let mut fork_req = crate::harness::seat::SeatRequest::for_profile("claude");
    fork_req.account = Some(crate::ids::LoginName::default());
    let fork_posture = crate::harness::resume::ResumePosture {
        launch: crate::harness::plan::ResumeLaunchPosture::default(),
        degraded: None,
    };
    let fork_eval = super::super::refill::evaluate_fork_seat(
        &fork_ctx,
        &fork_src,
        &[],
        None,
        &fork_req,
        &fork_posture,
        &mut RecordingInteraction::default(),
    )
    .expect("fork evaluates");
    let fork_seat_id = fork_eval
        .seat_id
        .clone()
        .expect("labeled fork must mint seat_id");
    assert_eq!(
        launch_reservation_files(),
        vec![format!("{fork_seat_id}.json")]
    );
    drop(fork_eval);
    assert!(
        launch_reservation_files().is_empty(),
        "dropping fork output before commit must unlink reservation"
    );

    let dead_child = std::process::Command::new("/bin/true")
        .spawn()
        .expect("spawn /bin/true");
    let dead_pid = dead_child.id();
    let _ = dead_child.wait_with_output();
    let dead_file = crate::disk::paths::launch_reservations_dir().join("dead-owner-seat.json");
    std::fs::create_dir_all(dead_file.parent().unwrap()).unwrap();
    let dead_payload = serde_json::json!({
        "version": 1,
        "seat_id": "dead-owner-seat",
        "workspace_id": room.workspace.workspace_id,
        "owner": { "pid": dead_pid },
        "labels": ["ghost"],
        "created_ms": crate::utils::time::unix_now_ms(),
    });
    std::fs::write(&dead_file, serde_json::to_vec(&dead_payload).unwrap()).unwrap();
    assert_eq!(
        crate::harness::throttle::label_census(None).count("ghost"),
        0,
        "dead-owner reservation must not count"
    );
    assert!(
        dead_file.exists(),
        "label_census must be read-only and leave dead-owner file for lock pass"
    );
    let next_fork = super::super::refill::evaluate_fork_seat(
        &fork_ctx,
        &fork_src,
        &[],
        None,
        &fork_req,
        &fork_posture,
        &mut RecordingInteraction::default(),
    )
    .expect("next labeled launch reaps dead owner under lock");
    assert!(
        !dead_file.exists(),
        "next under-lock reservation pass must unlink dead-owner file"
    );
    drop(next_fork);
    assert!(launch_reservation_files().is_empty());
}

#[test]
fn an_antigravity_fork_moves_to_a_claude_model_agy_runs_and_no_other_providers() {
    let name = concat!(
        module_path!(),
        "::an_antigravity_fork_moves_to_a_claude_model_agy_runs_and_no_other_providers"
    );
    if !run_isolated(name, "RIMZ_TEST_FORK_FOREIGN_MODEL", &[]) {
        return;
    }

    let room = TestRoom::new();
    let mut source = crate::testkit::agent_state("antigravity", "fork-src", jiff::Timestamp::now());
    source.worktree_path = Some(room.repo.display().to_string());
    let mut request = crate::harness::seat::SeatRequest::for_profile("antigravity");
    request.account = Some(LoginName::default());
    let posture = crate::harness::resume::ResumePosture {
        launch: crate::harness::plan::ResumeLaunchPosture::default(),
        degraded: None,
    };
    let actual = ["claude-sonnet-4-6", "gpt-5.4"].map(|model| {
        let stem = format!("move-to-{}", model.replace('.', "-"));
        room.write_middleware(
            &stem,
            &format!("export default (req, _ctx, next) => next({{ ...req, model: '{model}' }});\n"),
        );
        let machine = room.write_config(&format!("[middleware]\nlaunch = [\"{stem}\"]\n"));
        super::super::refill::evaluate_fork_seat(
            &LaunchContext {
                workspace: room.workspace.clone(),
                store: room.store.clone(),
                machine,
                mux: None,
                root: None,
                channel: None,
            },
            &source,
            &[],
            None,
            &request,
            &posture,
            &mut RecordingInteraction::default(),
        )
        .map(|fork| fork.posture.launch.model)
        .map_err(|error| error.root_cause().to_string())
    });
    assert_eq!(
        actual,
        [
            Ok(Some("claude-sonnet-4-6".to_owned())),
            Err(
                "`provider` is fixed on a fork (`antigravity`) and cannot be changed to `codex`"
                    .to_owned()
            ),
        ]
    );
}

#[test]
fn labeled_lane_fresh_seats_reserve_replan_and_materialize() {
    let name = concat!(
        module_path!(),
        "::labeled_lane_fresh_seats_reserve_replan_and_materialize"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_RESERVE_LANE_FRESH", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    room.write_middleware(
        "tag-lane",
        "export default (req, _ctx, next) => label(next(req), 'lane-heavy');\n",
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"tag-lane\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    let mut lead = crate::testkit::agent_state("claude", "lead-closed-1", jiff::Timestamp::now());
    lead.worktree_path = Some(room.repo.display().to_string());
    lead.team = Some("duo".to_owned());
    lead.role = Some("lead".to_owned());
    lead.launch_group = Some("grp-lane-1".to_owned());
    lead.lane = Some(crate::worktree::own_lane(&room.repo, &room.repo).adopt(Some("feat")));
    lead.ended_at = Some(jiff::Timestamp::now());

    let build_action = |machine: &MachineConfig| {
        crate::harness::resume::plan_lane_resume(
            crate::harness::resume::LaneResumeRequest {
                selector: crate::harness::resume::LaneResumeSelector::Scope("feat".to_owned()),
                fresh: true,
                agents: std::slice::from_ref(&lead),
                worktrees: &[],
                current_root: &room.repo,
                project_root: &room.repo,
                workspace_id: &room.workspace.workspace_id,
                max: 8,
                rimz_bin: Path::new("/usr/bin/rimz"),
                runtime: room.store.runtime_paths(),
                accounts: &machine.accounts,
            },
            |_| true,
            |_| true,
            |_| crate::store::runtime::AgentLiveness::Dead,
            |_| Vec::new(),
            || {
                crate::harness::resume::LaneRestoreConfig::load(machine, &room.repo, |_, _, _| None)
                    .map_err(
                        |err| crate::harness::resume::LaneResumeError::RestoreConfig {
                            message: err.to_string(),
                        },
                    )
            },
        )
        .expect("plan lane resume fresh")
    };

    let mut action = build_action(&machine);
    let (resolved_seats, guard) = super::super::refill::resolve_lane_fresh_seats(
        &room.workspace,
        &room.store,
        &machine,
        None,
        &mut action,
        &mut RecordingInteraction::default(),
        || panic!("unexpected replan without wait"),
    )
    .expect("resolve lane fresh seats");
    let guard = guard.expect("labeled lane --fresh must return reservation guard");
    assert_eq!(resolved_seats.len(), 2);
    let expected_ids: std::collections::BTreeSet<String> = resolved_seats
        .iter()
        .map(|seat| {
            seat.cell
                .seat_id
                .as_ref()
                .expect("labeled fresh seat must carry seat_id")
                .as_str()
                .to_owned()
        })
        .collect();
    let files: std::collections::BTreeSet<String> = launch_reservation_files()
        .into_iter()
        .map(|file| file.strip_suffix(".json").unwrap().to_owned())
        .collect();
    assert_eq!(files, expected_ids);
    assert_eq!(
        crate::harness::throttle::label_census(None).count("lane-heavy"),
        2
    );

    let crate::harness::resume::LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected RestoreClosed");
    };
    let materialized = plan
        .materialize(&room.store, &room.workspace.session_name)
        .expect("materialize lane restore");
    let committed_ids: std::collections::BTreeSet<String> = materialized
        .resume
        .team_launches
        .iter()
        .flat_map(|launch| launch.batch.identities())
        .map(|id| id.agent_id.as_str().to_owned())
        .collect();
    assert_eq!(committed_ids, expected_ids);
    assert_eq!(
        crate::harness::throttle::label_census(None).count("lane-heavy"),
        2,
        "simultaneous reservations and committed rows must not double-count"
    );
    guard.commit().expect("commit lane start");
    assert!(launch_reservation_files().is_empty());
    assert_eq!(
        crate::harness::throttle::launch_starts().count(
            "lane-heavy",
            crate::harness::throttle::LAUNCH_START_RETENTION,
            crate::utils::time::unix_now_ms(),
        ),
        2,
        "committed lane-fresh guard must record both fresh seats"
    );
    assert_eq!(
        crate::harness::throttle::label_census(None).count("lane-heavy"),
        2,
        "committed rows still count after reservation release"
    );

    let threshold = jiff::Timestamp::now()
        .checked_add(jiff::Span::new().milliseconds(150))
        .unwrap();
    room.write_middleware(
        "wait-then-tag",
        &format!(
            r#"
            export default function (req, ctx, next) {{
                if (Date.parse(ctx.now) < Date.parse("{threshold}")) {{
                    return hold("waiting once", {{ key: "once" }});
                }}
                return label(next(req), "replan-tag");
            }}
            "#
        ),
    );
    let wait_machine = room.write_config(
        "[throttle]\nwait-timeout = \"5s\"\n[middleware]\nlaunch = [\"wait-then-tag\"]\n",
    );
    let mut replan_action = build_action(&wait_machine);
    let (replanned_seats, replanned_guard) = super::super::refill::resolve_lane_fresh_seats(
        &room.workspace,
        &room.store,
        &wait_machine,
        None,
        &mut replan_action,
        &mut RecordingInteraction::default(),
        || Ok(crate::harness::resume::LaneResumeAction::List { lanes: Vec::new() }),
    )
    .expect("replan after wait");
    assert!(replanned_seats.is_empty());
    assert!(replanned_guard.is_none());
    assert!(
        launch_reservation_files().is_empty(),
        "stale reservations from waited pass must be dropped on replan"
    );
}

#[test]
fn ctx_count_spans_earlier_tabs_in_multi_tab_lane_fresh() {
    let name = concat!(
        module_path!(),
        "::ctx_count_spans_earlier_tabs_in_multi_tab_lane_fresh"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_COUNT_MULTI_TAB", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    std::fs::write(
        room.rimz_home.join("teams/duo_b.md"),
        "---\ndescription: Duo B\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\n  - role: worker\n    profile: worker_prof\n    owns: [Build]\nleader: lead\nlayout: lead,worker\n---\nDuo B.\n",
    )
    .unwrap();
    room.write_middleware(
        "count-tabs",
        r#"
        export default function (req, ctx, next) {
            const seen = ctx.count("heavy");
            return note(label(next(req), "heavy"), "seen=" + seen);
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"count-tabs\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    room.seed_agent(
        "claude",
        "external-live-heavy",
        "ext-heavy",
        LaunchLogin::RoomDefault,
        LaunchParams {
            labels: ["heavy"].into_iter().map(str::to_owned).collect(),
            ..Default::default()
        },
    );

    let now = jiff::Timestamp::now();
    let lane = crate::worktree::own_lane(&room.repo, &room.repo).adopt(Some("feat"));
    let mut lead_a = crate::testkit::agent_state("claude", "lead-a-closed", now);
    lead_a.worktree_path = Some(room.repo.display().to_string());
    lead_a.team = Some("duo".to_owned());
    lead_a.role = Some("lead".to_owned());
    lead_a.launch_group = Some("grp-a".to_owned());
    lead_a.lane = Some(lane.clone());
    lead_a.ended_at = Some(now);

    let mut lead_b = crate::testkit::agent_state(
        "claude",
        "lead-b-closed",
        now - jiff::SignedDuration::from_secs(10),
    );
    lead_b.worktree_path = Some(room.repo.display().to_string());
    lead_b.team = Some("duo_b".to_owned());
    lead_b.role = Some("lead".to_owned());
    lead_b.launch_group = Some("grp-b".to_owned());
    lead_b.lane = Some(lane);
    lead_b.ended_at = Some(now - jiff::SignedDuration::from_secs(10));

    let closed_agents = [lead_a, lead_b];
    let mut action = crate::harness::resume::plan_lane_resume(
        crate::harness::resume::LaneResumeRequest {
            selector: crate::harness::resume::LaneResumeSelector::Scope("feat".to_owned()),
            fresh: true,
            agents: &closed_agents,
            worktrees: &[],
            current_root: &room.repo,
            project_root: &room.repo,
            workspace_id: &room.workspace.workspace_id,
            max: 8,
            rimz_bin: Path::new("/usr/bin/rimz"),
            runtime: room.store.runtime_paths(),
            accounts: &machine.accounts,
        },
        |_| true,
        |_| true,
        |_| crate::store::runtime::AgentLiveness::Dead,
        |_| Vec::new(),
        || {
            crate::harness::resume::LaneRestoreConfig::load(&machine, &room.repo, |_, _, _| None)
                .map_err(
                    |err| crate::harness::resume::LaneResumeError::RestoreConfig {
                        message: err.to_string(),
                    },
                )
        },
    )
    .expect("plan two-tab lane resume fresh");

    if let crate::harness::resume::LaneResumeAction::RestoreClosed { plan, .. } = &action {
        assert_eq!(plan.fresh_team_tabs().len(), 2, "expected two fresh tabs");
    } else {
        panic!("expected RestoreClosed");
    }

    let (resolved_seats, guard) = super::super::refill::resolve_lane_fresh_seats(
        &room.workspace,
        &room.store,
        &machine,
        None,
        &mut action,
        &mut RecordingInteraction::default(),
        || panic!("unexpected replan without wait"),
    )
    .expect("resolve two-tab lane fresh seats");
    assert_eq!(resolved_seats.len(), 4);
    let seen_notes: Vec<String> = resolved_seats
        .iter()
        .map(|seat| {
            seat.cell
                .launch
                .middleware
                .as_ref()
                .expect("note stamp")
                .notes[0]
                .clone()
        })
        .collect();
    assert_eq!(
        seen_notes,
        vec!["seen=1", "seen=2", "seen=3", "seen=4"],
        "intra-launch tally must accumulate across both seats and refill tabs on top of external census"
    );
    drop(guard);
    assert!(launch_reservation_files().is_empty());
}

#[test]
fn ctx_count_sees_live_rows_and_another_launch_uncommitted_reservation() {
    let name = concat!(
        module_path!(),
        "::ctx_count_sees_live_rows_and_another_launch_uncommitted_reservation"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_COUNT_CROSS_LAUNCH", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_middleware(
        "probe-and-tag",
        r#"
        export default function (req, ctx, next) {
            const heavy = ctx.count("heavy");
            const ephemeral = ctx.count("ephemeral");
            let plan = note(next(req), `heavy=${heavy},ephemeral=${ephemeral}`);
            if (req.model === "sonnet") {
                plan = label(plan, "heavy");
            }
            if (req.model === "haiku") {
                plan = label(plan, "ephemeral");
            }
            return plan;
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"probe-and-tag\"]\n");
    room.setup_provider("claude", "default", &machine);

    room.seed_agent(
        "claude",
        "committed-live-1",
        "live-one",
        LaunchLogin::RoomDefault,
        LaunchParams {
            labels: ["heavy"].into_iter().map(str::to_owned).collect(),
            ..Default::default()
        },
    );

    let run_prepare = |model: Option<&str>| {
        let mut seat = crate::harness::seat::SeatRequest::for_profile("claude");
        seat.model = model.map(str::to_owned);
        let Preparation::Prepared(prepared) = prepare_layout(
            room.layout_request(
                machine.clone(),
                LayoutLaunch {
                    ask: LayoutAsk::fresh(seat, LaunchKnobs::default()),
                    ..Default::default()
                },
            ),
            &mut RecordingInteraction::default(),
        )
        .expect("prepare layout") else {
            panic!("expected prepared");
        };
        let PreparedState::Layout(prepared_layout) = prepared.state else {
            panic!("expected layout");
        };
        prepared_layout
    };
    let read_note = |prepared: &super::super::PreparedLayout| -> String {
        prepared
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .middleware
            .as_ref()
            .expect("note stamp")
            .notes[0]
            .clone()
    };

    let mut launch_a = run_prepare(Some("sonnet"));
    assert_eq!(read_note(&launch_a), "heavy=1,ephemeral=0");
    assert_eq!(launch_reservation_files().len(), 1);
    let reserved_a_id = launch_a
        .layout
        .agent_cells()
        .next()
        .unwrap()
        .seat_id
        .clone()
        .expect("reserved seat_id");

    let launch_b = run_prepare(None);
    assert_eq!(
        read_note(&launch_b),
        "heavy=2,ephemeral=0",
        "second launch's ctx.count must see first launch's uncommitted reservation"
    );
    drop(launch_b);

    let reqs_a = crate::harness::plan::launch_identity_requests(
        &launch_a.layout,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(reqs_a[0].agent_id, reserved_a_id);
    let _batch_a = room
        .store
        .begin_agent_launch_batch(
            &reqs_a,
            AgentLaunchScope {
                session_name: room.workspace.session_name.clone(),
                cwd: room.repo.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();

    let launch_c = run_prepare(None);
    assert_eq!(
        read_note(&launch_c),
        "heavy=2,ephemeral=0",
        "simultaneous reservation and committed row must not double-count in ctx.count"
    );
    drop(launch_c);

    launch_a
        .launch_reservations
        .take()
        .expect("launch_a guard")
        .commit()
        .expect("commit launch_a start");
    assert!(launch_reservation_files().is_empty());

    let launch_d = run_prepare(None);
    assert_eq!(read_note(&launch_d), "heavy=2,ephemeral=0");
    drop(launch_d);

    let launch_e = run_prepare(Some("haiku"));
    assert_eq!(read_note(&launch_e), "heavy=2,ephemeral=0");
    let launch_e_during = run_prepare(None);
    assert_eq!(read_note(&launch_e_during), "heavy=2,ephemeral=1");
    drop(launch_e_during);
    drop(launch_e);
    assert!(launch_reservation_files().is_empty());

    let launch_f = run_prepare(None);
    assert_eq!(
        read_note(&launch_f),
        "heavy=2,ephemeral=0",
        "dropped uncommitted reservation must disappear from ctx.count"
    );
    drop(launch_f);
}

#[test]
fn attempt_loop_rejects_whole_launch_oversized_limits_before_deadline_and_admission_and_logs_reject()
 {
    use crate::harness::middleware::{
        EvalTrace, LogEntry, NextCallTrace, PlanFields, PlanReadiness, TraceLimit, TraceMiddleware,
        TraceOutcome, TracePlan,
    };
    use crate::launcher::middleware::{
        AttemptMiddlewareLogger, MiddlewareLogRecord, SeatTraceEntry,
    };

    let throttle = throttle_config_from_toml("wait-timeout = '2s'\n");
    let ws = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let mw_file = PathBuf::from("/mw/lim.js");
    let seats = || {
        vec![
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("s0"),
                workspace_id: ws.clone(),
                labels: vec!["x".to_owned()],
            },
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("s1"),
                workspace_id: ws.clone(),
                labels: vec!["x".to_owned()],
            },
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("s2"),
                workspace_id: ws.clone(),
                labels: vec!["x".to_owned()],
            },
        ]
    };
    let limits = || {
        vec![SeatLimit {
            seat: "seat 0 (lead)".to_owned(),
            trace_index: Some(0),
            key: "x".to_owned(),
            max: 2,
            per: None,
            file: mw_file.clone(),
            reason: None,
        }]
    };
    let plan_trace = |seat: &str, lims: Vec<TraceLimit>, with_marks: bool| {
        let plan = TracePlan {
            request: crate::harness::seat::SeatRequest::for_profile("claude"),
            fields: PlanFields {
                kind: "claude".to_owned(),
                harness: "claude".to_owned(),
                model: Some("sonnet".to_owned()),
                tier: None,
                account: "claude@default".to_owned(),
                mode: Some("ask".to_owned()),
                isolation: "host".to_owned(),
                budget: None,
                readiness: PlanReadiness::Yes,
                passes: Vec::new(),
                read_at: None,
            },
            notes: Vec::new(),
            labels: ["x"].into_iter().map(str::to_owned).collect(),
            limits: lims,
        };
        SeatTraceEntry {
            seat: seat.to_owned(),
            trace: EvalTrace {
                chain: vec![TraceMiddleware {
                    stem: "lim".to_owned(),
                    file: mw_file.clone(),
                }],
                next_calls: if with_marks {
                    vec![NextCallTrace {
                        id: 1,
                        parent: None,
                        stem: "lim".to_owned(),
                        file: mw_file.clone(),
                        request: crate::harness::seat::SeatRequest::for_profile("claude"),
                        outcome: TraceOutcome::Plan {
                            plan: Box::new(plan.clone()),
                        },
                        returned: true,
                    }]
                } else {
                    Vec::new()
                },
                result: TraceOutcome::Plan {
                    plan: Box::new(plan),
                },
                logs: if with_marks {
                    vec![LogEntry {
                        stem: "lim".to_owned(),
                        file: mw_file.clone(),
                        message: "limiting x".to_owned(),
                        next_call: Some(1),
                        returned: true,
                    }]
                } else {
                    Vec::new()
                },
                facts: Vec::new(),
            },
        }
    };

    for (class, skip_capacity) in [
        (StartClass::Typed, false),
        (StartClass::Automated, false),
        (StartClass::WorkflowStep, false),
        (StartClass::WorkflowStep, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let log_file = dir.path().join("reject.jsonl");
        let mut logger =
            AttemptMiddlewareLogger::new(ws.clone(), PathBuf::from("/repo"), "typed", None)
                .with_path(log_file.clone());
        let ctx = GateContext {
            throttle: &throttle,
            root: Path::new("/repo"),
            task: "wf",
            automation_stamped: true,
            skip_capacity,
        };
        let clock = FakeGateClock::now();
        let mut admit_calls = 0usize;
        let err = run_attempts_with(
            class,
            &ctx,
            &mut RecordingInteraction::default(),
            &clock,
            Some(&mut logger),
            |_cfg, _call| {
                admit_calls += 1;
                Ok(AdmissionResult::Held {
                    kind: HoldKind::MachineCap,
                    text: "full".to_owned(),
                })
            },
            |_now, _| {
                Ok(AttemptStep::Ready {
                    value: (),
                    admission: Some(MachineAdmission {
                        checkout: PathBuf::from("/repo"),
                        groups: vec![(AgentKind::new_unchecked("claude"), 3)],
                    }),
                    reservations: seats(),
                    limits: limits(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: vec![
                        plan_trace(
                            "seat 0 (lead)",
                            vec![TraceLimit {
                                key: "x".to_owned(),
                                max: 2,
                                per: None,
                            }],
                            true,
                        ),
                        plan_trace("seat 1 (worker)", Vec::new(), false),
                        plan_trace("seat 2 (review)", Vec::new(), false),
                    ],
                })
            },
        )
        .expect_err("oversized whole launch must reject");

        assert_eq!(admit_calls, 0, "oversized reject must run before admission");
        assert_eq!(clock.sleep_count(), 0);
        assert!(super::super::middleware::is_launch_refusal_error(&err));
        assert!(
            matches!(
                err.downcast_ref::<super::super::MiddlewareError>(),
                Some(super::super::MiddlewareError::Reject {
                    file,
                    seat,
                    reason,
                    fixes,
                }) if file == &mw_file
                    && seat == "seat 0 (lead)"
                    && reason.contains("limit `x` allows at most 2")
                    && reason.contains("3 seats")
                    && fixes.iter().any(|fix| fix.contains("/mw/lim.js") && fix.contains("`x`"))
            ),
            "unexpected reject for {class:?}/{skip_capacity}: {err:#}"
        );

        let records: Vec<MiddlewareLogRecord> = std::fs::read_to_string(&log_file)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            records.len(),
            1,
            "whole-launch reject must be logged once: {records:#?}"
        );
        assert_eq!(records[0].seat.as_deref(), Some("seat 0 (lead)"));
        let reject_trace = records[0].trace.as_ref().unwrap();
        assert!(matches!(
            reject_trace.result,
            TraceOutcome::Reject { ref reason, .. } if reason.contains("limit `x` allows at most 2")
        ));
        assert!(
            reject_trace.next_calls.iter().all(|call| !call.returned),
            "rewritten reject trace must clear next_calls returned marks: {reject_trace:#?}"
        );
        assert!(
            reject_trace.logs.iter().all(|log| !log.returned),
            "rewritten reject trace must clear log returned marks: {reject_trace:#?}"
        );
    }

    let clock_late = FakeGateClock::now();
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };
    let mut late_attempts = 0usize;
    let err = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &clock_late,
        None,
        |_cfg, _call| panic!("oversized reject must not call admit"),
        |_now, _| {
            late_attempts += 1;
            if late_attempts == 1 {
                Ok(AttemptStep::Hold {
                    reason: "policy.js: busy".to_owned(),
                    key: "busy".to_owned(),
                    traces: Vec::new(),
                })
            } else {
                clock_late.advance_ms(3_000);
                Ok(AttemptStep::Ready {
                    value: (),
                    admission: None,
                    reservations: seats(),
                    limits: limits(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: Vec::new(),
                })
            }
        },
    )
    .expect_err("whole-launch oversized reject must beat deadline check");
    assert!(matches!(
        err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::Reject { .. })
    ));
}

#[test]
fn attempt_loop_stale_over_limit_retries_three_times_then_holds_by_class_and_honours_deadline() {
    let throttle = throttle_config_from_toml("wait-timeout = '1s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "wf",
        automation_stamped: true,
        skip_capacity: false,
    };
    let ws = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let mw_file = PathBuf::from("/mw/lim.js");
    let make_seat = || crate::harness::throttle::LaunchReservationSeat {
        seat_id: AgentSessionId::from("s0"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    };
    let make_limit = |reason: Option<&str>| SeatLimit {
        seat: "claude".to_owned(),
        trace_index: None,
        key: "heavy".to_owned(),
        max: 1,
        per: None,
        file: mw_file.clone(),
        reason: reason.map(str::to_owned),
    };

    let wf_clock = FakeGateClock::now();
    let mut wf_attempts = 0usize;
    let wf_err = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut RecordingInteraction::default(),
        &wf_clock,
        None,
        |_cfg, _call| {
            Ok(AdmissionResult::OverLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
                count: 1,
            })
        },
        |_now, _| {
            wf_attempts += 1;
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: vec![make_seat()],
                limits: vec![make_limit(None)],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("exhausted workflow stale retries must return MiddlewareError::Hold");
    assert_eq!(
        wf_attempts, 4,
        "1 initial + 3 immediate retries before fallback hold"
    );
    assert_eq!(wf_clock.sleep_count(), 0);
    assert!(matches!(
        wf_err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::Hold { reason, key })
            if key == "limit:heavy"
                && reason == "middleware /mw/lim.js held claude: limit `heavy` reached (1/1 running)"
    ));

    let typed_clock = FakeGateClock::now();
    let mut typed_interaction = RecordingInteraction::default();
    let mut typed_attempts = 0usize;
    let typed_err = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut typed_interaction,
        &typed_clock,
        None,
        |_cfg, _call| {
            Ok(AdmissionResult::OverLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
                count: 1,
            })
        },
        |_now, _| {
            typed_attempts += 1;
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: vec![make_seat()],
                limits: vec![make_limit(Some("custom slot cap"))],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("persistent typed over-limit must time out as HoldTimeout");
    assert_eq!(typed_clock.elapsed_ms(), 1_000);
    assert_eq!(typed_clock.sleep_count(), 2);
    assert_eq!(
        typed_attempts, 8,
        "4 attempts before first sleep + counter reset + 4 attempts before second sleep"
    );
    assert!(matches!(
        typed_err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::HoldTimeout { hold, key, .. })
            if key == "limit:heavy"
                && hold == "middleware /mw/lim.js held claude: custom slot cap"
    ));

    let deadline_clock = FakeGateClock::now();
    let mut deadline_attempts = 0usize;
    let deadline_err = run_attempts_with(
        StartClass::Automated,
        &ctx,
        &mut RecordingInteraction::default(),
        &deadline_clock,
        None,
        |_cfg, _call| {
            deadline_clock.advance_ms(600);
            Ok(AdmissionResult::OverLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
                count: 1,
            })
        },
        |_now, _| {
            deadline_attempts += 1;
            Ok(AttemptStep::Ready {
                value: (),
                admission: Some(MachineAdmission {
                    checkout: PathBuf::from("/repo"),
                    groups: vec![(AgentKind::new_unchecked("claude"), 1)],
                }),
                reservations: vec![make_seat()],
                limits: vec![make_limit(None)],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("stale retry must honour wait deadline");
    assert_eq!(
        deadline_attempts, 2,
        "attempt 1 at 600ms retries once, attempt 2 at 1200ms stops at 1000ms deadline"
    );
    assert_eq!(deadline_clock.sleep_count(), 0);
    assert!(matches!(
        deadline_err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::HoldTimeout { key, .. }) if key == "limit:heavy"
    ));

    let manual_clock = FakeGateClock::now();
    let mut manual_attempts = 0usize;
    let manual_err = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut RecordingInteraction::default(),
        &manual_clock,
        None,
        |_cfg, _call| panic!("manual hold must not call admit"),
        |_now, _| {
            manual_attempts += 1;
            Ok::<AttemptStep<()>, AttemptError>(AttemptStep::Hold {
                reason: "middleware /mw/lim.js held claude: manual pause".to_owned(),
                key: "limit:heavy".to_owned(),
                traces: Vec::new(),
            })
        },
    )
    .expect_err("manual hold with limit: key must not trigger stale retries");
    assert_eq!(
        manual_attempts, 1,
        "limit: key prefix alone must never trigger immediate retries"
    );
    assert!(matches!(
        manual_err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::Hold { key, .. }) if key == "limit:heavy"
    ));

    let gpu_seats = || {
        vec![
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("g0"),
                workspace_id: ws.clone(),
                labels: vec!["gpu".to_owned()],
            },
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("g1"),
                workspace_id: ws.clone(),
                labels: vec!["gpu".to_owned()],
            },
        ]
    };
    let make_gpu_limit = |reason: Option<&str>| SeatLimit {
        seat: "seat 0 (lead)".to_owned(),
        trace_index: None,
        key: "gpu".to_owned(),
        max: 3,
        per: None,
        file: mw_file.clone(),
        reason: reason.map(str::to_owned),
    };
    let multi_err = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, _call| {
            Ok(AdmissionResult::OverLimit {
                key: "gpu".to_owned(),
                max: 3,
                per: None,
                count: 2,
            })
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: gpu_seats(),
                limits: vec![make_gpu_limit(None)],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("multi-seat stale fallback must return MiddlewareError::Hold");
    assert!(
        matches!(
            multi_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Hold { reason, key })
                if key == "limit:gpu"
                    && reason
                        == "middleware /mw/lim.js held seat 0 (lead): limit `gpu` reached (2/3 running, this launch needs 2)"
        ),
        "multi-seat stale fallback must name launch demand: {multi_err:#}"
    );

    let custom_multi_err = run_attempts_with(
        StartClass::WorkflowStep,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        None,
        |_cfg, _call| {
            Ok(AdmissionResult::OverLimit {
                key: "gpu".to_owned(),
                max: 3,
                per: None,
                count: 2,
            })
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: gpu_seats(),
                limits: vec![make_gpu_limit(Some("gpu pool busy"))],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect_err("custom multi-seat stale fallback must return MiddlewareError::Hold");
    assert!(
        matches!(
            custom_multi_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Hold { reason, key })
                if key == "limit:gpu"
                    && reason == "middleware /mw/lim.js held seat 0 (lead): gpu pool busy"
        ),
        "custom options.reason must replace default multi-seat demand reason: {custom_multi_err:#}"
    );
}

#[test]
fn attempt_loop_machine_log_skips_stale_over_limit_and_logs_post_retry_hold() {
    use crate::harness::middleware::{
        EvalTrace, LogEntry, NextCallTrace, PlanFields, PlanReadiness, TraceLimit, TraceMiddleware,
        TraceOutcome, TracePlan,
    };
    use crate::launcher::middleware::{
        AttemptMiddlewareLogger, MiddlewareLogRecord, SeatTraceEntry,
    };

    let throttle = throttle_config_from_toml("wait-timeout = '1s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "wf",
        automation_stamped: false,
        skip_capacity: false,
    };
    let ws = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let mw_file = PathBuf::from("/mw/lim.js");
    let seat = crate::harness::throttle::LaunchReservationSeat {
        seat_id: AgentSessionId::from("s0"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    };
    let seat_limit = SeatLimit {
        seat: "claude".to_owned(),
        trace_index: Some(0),
        key: "heavy".to_owned(),
        max: 1,
        per: None,
        file: mw_file.clone(),
        reason: None,
    };
    let logged_plan = |msg: Option<&str>| {
        let plan = TracePlan {
            request: crate::harness::seat::SeatRequest::for_profile("claude"),
            fields: PlanFields {
                kind: "claude".to_owned(),
                harness: "claude".to_owned(),
                model: Some("sonnet".to_owned()),
                tier: None,
                account: "claude@default".to_owned(),
                mode: Some("ask".to_owned()),
                isolation: "host".to_owned(),
                budget: None,
                readiness: PlanReadiness::Yes,
                passes: Vec::new(),
                read_at: None,
            },
            notes: Vec::new(),
            labels: ["heavy"].into_iter().map(str::to_owned).collect(),
            limits: vec![TraceLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
            }],
        };
        vec![SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: EvalTrace {
                chain: vec![TraceMiddleware {
                    stem: "lim".to_owned(),
                    file: mw_file.clone(),
                }],
                next_calls: vec![NextCallTrace {
                    id: 1,
                    parent: None,
                    stem: "lim".to_owned(),
                    file: mw_file.clone(),
                    request: crate::harness::seat::SeatRequest::for_profile("claude"),
                    outcome: TraceOutcome::Plan {
                        plan: Box::new(plan.clone()),
                    },
                    returned: true,
                }],
                result: TraceOutcome::Plan {
                    plan: Box::new(plan),
                },
                logs: msg
                    .map(|text| {
                        vec![LogEntry {
                            stem: "lim".to_owned(),
                            file: mw_file.clone(),
                            message: text.to_owned(),
                            next_call: Some(1),
                            returned: true,
                        }]
                    })
                    .unwrap_or_default(),
                facts: Vec::new(),
            },
        }]
    };
    let read_log = |path: &Path| -> Vec<MiddlewareLogRecord> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };

    let dir = tempfile::tempdir().unwrap();
    let retry_win_log = dir.path().join("retry-win.jsonl");
    let mut logger =
        AttemptMiddlewareLogger::new(ws.clone(), PathBuf::from("/repo"), "typed", None)
            .with_path(retry_win_log.clone());
    let attempt_no = std::cell::Cell::new(0usize);
    let _ = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        Some(&mut logger),
        |_cfg, _call| {
            if attempt_no.get() == 1 {
                Ok(AdmissionResult::OverLimit {
                    key: "heavy".to_owned(),
                    max: 1,
                    per: None,
                    count: 1,
                })
            } else {
                Ok(AdmissionResult::Admitted(AdmittedStart::default()))
            }
        },
        |_now, _| {
            let n = attempt_no.get() + 1;
            attempt_no.set(n);
            Ok(AttemptStep::Ready {
                value: n,
                admission: None,
                reservations: vec![seat.clone()],
                limits: vec![seat_limit.clone()],
                exclude_launch: None,
                census: None,
                starts: None,
                headroom_hold: None,
                traces: logged_plan(Some(if n == 1 { "stale try" } else { "winning try" })),
            })
        },
    )
    .expect("second attempt must win");
    let records = read_log(&retry_win_log);
    assert_eq!(
        records.len(),
        1,
        "stale over-limit must not log or set accepted dedup state: {records:#?}"
    );
    assert_eq!(
        records[0].trace.as_ref().unwrap().logs[0].message,
        "winning try"
    );

    let fallback_log = dir.path().join("fallback-hold.jsonl");
    let mut logger = AttemptMiddlewareLogger::new(ws, PathBuf::from("/repo"), "typed", None)
        .with_path(fallback_log.clone());
    let fallback_attempts = std::cell::Cell::new(0usize);
    let _ = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
        Some(&mut logger),
        |_cfg, _call| {
            Ok(AdmissionResult::OverLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
                count: 1,
            })
        },
        |_now, _| {
            let n = fallback_attempts.get() + 1;
            fallback_attempts.set(n);
            if n <= 4 {
                Ok(AttemptStep::Ready {
                    value: (),
                    admission: None,
                    reservations: vec![seat.clone()],
                    limits: vec![seat_limit.clone()],
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: logged_plan(Some("fallback try")),
                })
            } else {
                Ok(AttemptStep::Hold {
                    reason:
                        "middleware /mw/lim.js held claude: limit `heavy` reached (1/1 running)"
                            .to_owned(),
                    key: "limit:heavy".to_owned(),
                    traces: vec![SeatTraceEntry {
                        seat: "claude".to_owned(),
                        trace: EvalTrace {
                            chain: vec![TraceMiddleware {
                                stem: "lim".to_owned(),
                                file: mw_file.clone(),
                            }],
                            next_calls: Vec::new(),
                            result: TraceOutcome::Hold {
                                stem: "lim".to_owned(),
                                file: mw_file.clone(),
                                reason: "limit `heavy` reached (1/1 running)".to_owned(),
                                key: "limit:heavy".to_owned(),
                            },
                            logs: Vec::new(),
                            facts: Vec::new(),
                        },
                    }],
                })
            }
        },
    )
    .expect_err("must time out on hold");
    let records = read_log(&fallback_log);
    assert_eq!(
        records.len(),
        1,
        "post-retry fallback hold must log once and dedupe against identical JS hold: {records:#?}"
    );
    let hold_trace = records[0].trace.as_ref().unwrap();
    assert!(matches!(
        hold_trace.result,
        TraceOutcome::Hold { ref key, ref reason, .. }
            if key == "limit:heavy" && reason == "limit `heavy` reached (1/1 running)"
    ));
    assert!(
        hold_trace.next_calls.iter().all(|call| !call.returned),
        "rewritten hold trace must clear next_calls returned marks: {hold_trace:#?}"
    );
    assert!(
        hold_trace.logs.iter().all(|log| !log.returned),
        "rewritten hold trace must clear log returned marks: {hold_trace:#?}"
    );
}

#[test]
fn limit_end_to_end_oversized_asymmetric_skip_capacity_dead_vs_live_reservation_and_stale_balancer()
{
    let name = concat!(
        module_path!(),
        "::limit_end_to_end_oversized_asymmetric_skip_capacity_dead_vs_live_reservation_and_stale_balancer"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_LIMIT_E2E", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_duo_team();
    std::fs::write(
        room.rimz_home.join("teams/trio.md"),
        "---\ndescription: Trio\nstages: [Plan, Build, Review]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\n  - role: worker\n    profile: worker_prof\n    owns: [Build]\n  - role: review\n    profile: lead_prof\n    owns: [Review]\nleader: lead\nlayout: lead,worker,review\n---\nTrio.\n",
    )
    .unwrap();
    room.write_middleware(
        "asym-limit",
        r#"
        export default function (req, ctx, next) {
            const p = next(req);
            if (ctx.seat.index === 0) {
                return limit(p, "x", 2);
            }
            return label(p, "x");
        }
        "#,
    );
    let asym_machine = room.write_config(
        "[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"2s\"\n\
         [middleware]\nlaunch = [\"asym-limit\"]\n",
    );
    room.setup_provider("claude", "default", &asym_machine);
    room.setup_provider("codex", "default", &asym_machine);

    room.seed_agent(
        "claude",
        "occupy-machine-cap",
        "occupier",
        LaunchLogin::RoomDefault,
        LaunchParams::default(),
    );

    let mut wf_asym = room.layout_request(
        asym_machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("trio"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    wf_asym.starter = super::super::Starter::Workflow;
    wf_asym.skip_capacity = true;
    let asym_err = match prepare_layout(wf_asym, &mut RecordingInteraction::default()) {
        Ok(_) => {
            panic!("asymmetric 3-seat launch against max=2 must reject even under skip-capacity")
        }
        Err(err) => err,
    };
    assert!(super::super::middleware::is_launch_refusal_error(&asym_err));
    assert!(
        matches!(
            asym_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Reject { seat, reason, .. })
                if seat.contains("seat 0") && reason.contains("limit `x` allows at most 2")
        ),
        "unexpected asymmetric reject: {asym_err:#}"
    );
    assert!(launch_reservation_files().is_empty());

    let mut run_layout_asym = room.layout_request(
        asym_machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude:lead,claude,claude"),
                LaunchKnobs::default(),
            ),
            prompt: Some("go".into()),
            ..Default::default()
        },
    );
    run_layout_asym.starter = super::super::Starter::Workflow;
    run_layout_asym.skip_capacity = true;
    run_layout_asym.leader_run = Some(super::super::execute::LeaderRun {
        resume: None,
        lifecycle: crate::store::run::RunLifecycle::Turn,
        keep: false,
        report_to: crate::agents::ReportTo::Launcher,
        timeout: None,
        retry_of: None,
        cleanup: false,
        subagent: false,
        warn: Vec::new(),
        grace: None,
        loop_task: None,
        loop_fire: None,
        loop_booked_by: Vec::new(),
        loop_on: None,
        workflow_step: None,
        reminder_section: None,
        reader: None,
        response_receipt: false,
        launched_at: None,
        completion: RunCompletion::Detached,
    });
    let run_asym_err = match prepare_layout(run_layout_asym, &mut RecordingInteraction::default()) {
        Ok(_) => panic!("run-bearing layout asymmetric 3-seat launch against max=2 must reject"),
        Err(err) => err,
    };
    assert!(
        matches!(
            run_asym_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Reject { seat, reason, .. })
                if seat.contains("seat 0") && reason.contains("limit `x` allows at most 2")
        ),
        "unexpected run-bearing layout asymmetric reject: {run_asym_err:#}"
    );
    assert!(launch_reservation_files().is_empty());

    room.write_middleware(
        "cap-one",
        "export default (req, _ctx, next) => limit(next(req), 'gpu', 1);\n",
    );
    let skip_machine = room.write_config(
        "[throttle]\nmax-parallel-agents = 1\nwait-timeout = \"2s\"\n\
         [middleware]\nlaunch = [\"cap-one\"]\n",
    );

    let dead_file = crate::disk::paths::launch_reservations_dir().join("dead-gpu-owner.json");
    std::fs::create_dir_all(dead_file.parent().unwrap()).unwrap();
    std::fs::write(
        &dead_file,
        serde_json::to_string(&serde_json::json!({
            "version": 1,
            "seat_id": "dead-gpu-owner",
            "workspace_id": room.workspace.workspace_id.as_str(),
            "owner": { "pid": 999_999_999u32, "start": null },
            "labels": ["gpu"],
            "created_ms": 1_700_000_000_000u64,
        }))
        .unwrap(),
    )
    .unwrap();

    let mut wf_skip_first = room.layout_request(
        skip_machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    wf_skip_first.starter = super::super::Starter::Workflow;
    wf_skip_first.skip_capacity = true;
    let first_live = prepare_layout(wf_skip_first, &mut RecordingInteraction::default()).expect(
        "dead owner reservation must not hold limit and skip-capacity bypasses machine cap",
    );
    assert!(!dead_file.exists(), "dead reservation must be swept");
    assert_eq!(launch_reservation_files().len(), 1);

    let mut wf_skip_second = room.layout_request(
        skip_machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    wf_skip_second.starter = super::super::Starter::Workflow;
    wf_skip_second.skip_capacity = true;
    let held_err = match prepare_layout(wf_skip_second, &mut RecordingInteraction::default()) {
        Ok(_) => panic!("live owner reservation must hold limit even under skip-capacity"),
        Err(err) => err,
    };
    assert!(
        matches!(
            held_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Hold { key, .. }) if key == "limit:gpu"
        ),
        "expected limit:gpu hold under skip-capacity, got: {held_err:#}"
    );

    let mut sup_req = SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("claude"),
        "do work".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    sup_req.workflow_step = Some(crate::store::workflow_run::Pin {
        run: WorkflowRunId::new(),
        step: 1,
        attempt: 1,
    });
    let sup_held = match prepare_supervised(
        &sup_req,
        room.supervised_context(skip_machine),
        None,
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("standalone supervised run must honour live gpu reservation limit"),
        Err(err) => err,
    };
    assert!(
        matches!(
            sup_held.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Hold { key, .. }) if key == "limit:gpu"
        ),
        "expected supervised limit:gpu hold, got: {sup_held:#}"
    );
    drop(first_live);
    assert!(launch_reservation_files().is_empty());

    room.write_middleware(
        "balancer",
        r#"
        export default function (req, _ctx, next) {
            const first = attempt(() => limit(next({ ...req, model: "sonnet" }), "slot:a", 1));
            if (first.plan) return note(first.plan, "picked=a");
            if (first.hold) {
                return note(limit(next({ ...req, model: "haiku" }), "slot:b", 1), "picked=b");
            }
            return reject("unexpected");
        }
        "#,
    );
    let bal_machine = room
        .write_config("[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"balancer\"]\n");
    let winner = prepare_layout(
        room.layout_request(
            bal_machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("first balancer launch takes slot:a");
    let Preparation::Prepared(winner_prep) = winner else {
        panic!("expected prepared");
    };
    let PreparedState::Layout(winner_layout) = winner_prep.state else {
        panic!("expected layout");
    };
    assert_eq!(
        winner_layout
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .middleware
            .as_ref()
            .unwrap()
            .notes,
        vec!["picked=a".to_owned()]
    );

    let second = prepare_layout(
        room.layout_request(
            bal_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("claude"),
                    LaunchKnobs::default(),
                ),
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("second balancer launch falls back to slot:b");
    let Preparation::Prepared(second_prep) = second else {
        panic!("expected prepared");
    };
    let PreparedState::Layout(second_layout) = second_prep.state else {
        panic!("expected layout");
    };
    assert_eq!(
        second_layout
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .middleware
            .as_ref()
            .unwrap()
            .notes,
        vec!["picked=b".to_owned()]
    );
    drop(second_layout);
    drop(winner_layout);
}

#[test]
fn limit_spans_earlier_tabs_in_multi_tab_lane_fresh_whole_launch_reject() {
    let name = concat!(
        module_path!(),
        "::limit_spans_earlier_tabs_in_multi_tab_lane_fresh_whole_launch_reject"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_LIMIT_MULTI_TAB", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    std::fs::write(
        room.rimz_home.join("teams/duo_b.md"),
        "---\ndescription: Duo B\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\n  - role: worker\n    profile: worker_prof\n    owns: [Build]\nleader: lead\nlayout: lead,worker\n---\nDuo B.\n",
    )
    .unwrap();
    room.write_middleware(
        "tab-asym-limit",
        r#"
        export default function (req, ctx, next) {
            const p = next(req);
            if (ctx.launch.team === "duo" && ctx.seat.index === 0) {
                return limit(p, "heavy", 2);
            }
            return label(p, "heavy");
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"tab-asym-limit\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    let now = jiff::Timestamp::now();
    let lane = crate::worktree::own_lane(&room.repo, &room.repo).adopt(Some("feat"));
    let mut lead_a = crate::testkit::agent_state("claude", "lead-a-closed", now);
    lead_a.worktree_path = Some(room.repo.display().to_string());
    lead_a.team = Some("duo".to_owned());
    lead_a.role = Some("lead".to_owned());
    lead_a.launch_group = Some("grp-a".to_owned());
    lead_a.lane = Some(lane.clone());
    lead_a.ended_at = Some(now);

    let mut lead_b = crate::testkit::agent_state(
        "claude",
        "lead-b-closed",
        now - jiff::SignedDuration::from_secs(10),
    );
    lead_b.worktree_path = Some(room.repo.display().to_string());
    lead_b.team = Some("duo_b".to_owned());
    lead_b.role = Some("lead".to_owned());
    lead_b.launch_group = Some("grp-b".to_owned());
    lead_b.lane = Some(lane);
    lead_b.ended_at = Some(now - jiff::SignedDuration::from_secs(10));

    let closed_agents = [lead_a, lead_b];
    let mut action = crate::harness::resume::plan_lane_resume(
        crate::harness::resume::LaneResumeRequest {
            selector: crate::harness::resume::LaneResumeSelector::Scope("feat".to_owned()),
            fresh: true,
            agents: &closed_agents,
            worktrees: &[],
            current_root: &room.repo,
            project_root: &room.repo,
            workspace_id: &room.workspace.workspace_id,
            max: 8,
            rimz_bin: Path::new("/usr/bin/rimz"),
            runtime: room.store.runtime_paths(),
            accounts: &machine.accounts,
        },
        |_| true,
        |_| true,
        |_| crate::store::runtime::AgentLiveness::Dead,
        |_| Vec::new(),
        || {
            crate::harness::resume::LaneRestoreConfig::load(&machine, &room.repo, |_, _, _| None)
                .map_err(
                    |err| crate::harness::resume::LaneResumeError::RestoreConfig {
                        message: err.to_string(),
                    },
                )
        },
    )
    .expect("plan two-tab lane resume fresh");

    let err = super::super::refill::resolve_lane_fresh_seats(
        &room.workspace,
        &room.store,
        &machine,
        None,
        &mut action,
        &mut RecordingInteraction::default(),
        || panic!("oversized multi-tab reject must not replan"),
    )
    .err()
    .expect("4 labeled seats across 2 tabs against max=2 must reject");
    assert!(super::super::middleware::is_launch_refusal_error(&err));
    assert!(
        matches!(
            err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Reject { reason, .. })
                if reason.contains("limit `heavy` allows at most 2") && reason.contains("4 seats")
        ),
        "unexpected multi-tab oversized error: {err:#}"
    );
    assert!(launch_reservation_files().is_empty());
}

#[test]
fn multi_tab_same_layout_rewrites_declaring_tabs_trace_by_position() {
    let name = concat!(
        module_path!(),
        "::multi_tab_same_layout_rewrites_declaring_tabs_trace_by_position"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_LIMIT_MULTI_TAB_DUP_LABEL", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    std::fs::write(
        room.rimz_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Plan]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\nleader: lead\nlayout: claude,lead\n---\nDuo.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/duo_b.md"),
        "---\ndescription: Duo B\nstages: [Plan]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\nleader: lead\nlayout: claude,lead\n---\nDuo B.\n",
    )
    .unwrap();
    room.write_middleware(
        "second-tab-limit",
        r#"
        export default function (req, ctx, next) {
            const seen = ctx.count("heavy");
            const p = next(req);
            if (seen === 0) {
                log("tab0-seat0");
                return label(p, "heavy");
            }
            if (seen === 2) {
                log("tab1-seat0");
                return limit(p, "heavy", 3);
            }
            return label(p, "heavy");
        }
        "#,
    );
    let machine = room.write_config("[middleware]\nlaunch = [\"second-tab-limit\"]\n");
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    let now = jiff::Timestamp::now();
    let lane = crate::worktree::own_lane(&room.repo, &room.repo).adopt(Some("feat"));
    let mut lead_a = crate::testkit::agent_state("claude", "lead-a-closed", now);
    lead_a.worktree_path = Some(room.repo.display().to_string());
    lead_a.team = Some("duo".to_owned());
    lead_a.role = Some("lead".to_owned());
    lead_a.launch_group = Some("grp-a".to_owned());
    lead_a.lane = Some(lane.clone());
    lead_a.ended_at = Some(now);

    let mut lead_b = crate::testkit::agent_state(
        "claude",
        "lead-b-closed",
        now - jiff::SignedDuration::from_secs(10),
    );
    lead_b.worktree_path = Some(room.repo.display().to_string());
    lead_b.team = Some("duo_b".to_owned());
    lead_b.role = Some("lead".to_owned());
    lead_b.launch_group = Some("grp-b".to_owned());
    lead_b.lane = Some(lane);
    lead_b.ended_at = Some(now - jiff::SignedDuration::from_secs(10));

    let closed_agents = [lead_a, lead_b];
    let mut action = crate::harness::resume::plan_lane_resume(
        crate::harness::resume::LaneResumeRequest {
            selector: crate::harness::resume::LaneResumeSelector::Scope("feat".to_owned()),
            fresh: true,
            agents: &closed_agents,
            worktrees: &[],
            current_root: &room.repo,
            project_root: &room.repo,
            workspace_id: &room.workspace.workspace_id,
            max: 8,
            rimz_bin: Path::new("/usr/bin/rimz"),
            runtime: room.store.runtime_paths(),
            accounts: &machine.accounts,
        },
        |_| true,
        |_| true,
        |_| crate::store::runtime::AgentLiveness::Dead,
        |_| Vec::new(),
        || {
            crate::harness::resume::LaneRestoreConfig::load(&machine, &room.repo, |_, _, _| None)
                .map_err(
                    |err| crate::harness::resume::LaneResumeError::RestoreConfig {
                        message: err.to_string(),
                    },
                )
        },
    )
    .expect("plan two-tab same-layout lane resume fresh");

    let _ = std::fs::remove_file(super::super::middleware::log_path());
    let err = super::super::refill::resolve_lane_fresh_seats(
        &room.workspace,
        &room.store,
        &machine,
        None,
        &mut action,
        &mut RecordingInteraction::default(),
        || panic!("oversized multi-tab reject must not replan"),
    )
    .err()
    .expect("4 labeled seats across 2 same-layout tabs against max=3 must reject");
    assert!(matches!(
        err.downcast_ref::<super::super::MiddlewareError>(),
        Some(super::super::MiddlewareError::Reject { reason, .. })
            if reason.contains("limit `heavy` allows at most 3") && reason.contains("4 seats")
    ));

    let records = read_middleware_log_records();
    let tab0 = records
        .iter()
        .find(|record| {
            record
                .trace
                .as_ref()
                .is_some_and(|trace| trace.logs.iter().any(|entry| entry.message == "tab0-seat0"))
        })
        .expect("tab 0 seat 0 trace must be logged");
    let tab1 = records
        .iter()
        .find(|record| {
            record
                .trace
                .as_ref()
                .is_some_and(|trace| trace.logs.iter().any(|entry| entry.message == "tab1-seat0"))
        })
        .expect("tab 1 seat 0 trace must be logged");
    assert_eq!(tab0.seat.as_deref(), Some("seat 0 (claude)"));
    assert_eq!(tab1.seat.as_deref(), Some("seat 0 (claude)"));
    assert!(
        matches!(
            tab0.trace.as_ref().unwrap().result,
            crate::harness::middleware::TraceOutcome::Plan { .. }
        ),
        "first tab's trace must stay a Plan when second tab declared the limit: {tab0:#?}"
    );
    let tab1_trace = tab1.trace.as_ref().unwrap();
    assert!(
        matches!(
            tab1_trace.result,
            crate::harness::middleware::TraceOutcome::Reject { ref reason, .. }
                if reason.contains("limit `heavy` allows at most 3") && reason.contains("4 seats")
        ),
        "second tab's trace must be rewritten to Reject: {tab1_trace:#?}"
    );
    assert!(
        tab1_trace.next_calls.iter().all(|call| !call.returned)
            && tab1_trace.logs.iter().all(|entry| !entry.returned),
        "rewritten second-tab trace must clear returned marks: {tab1_trace:#?}"
    );
}

#[test]
fn cohort_readd_after_reconcile_only_fails_closed_for_labeled_and_allows_unlabeled_and_direct_readd()
 {
    let name = concat!(
        module_path!(),
        "::cohort_readd_after_reconcile_only_fails_closed_for_labeled_and_allows_unlabeled_and_direct_readd"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_A2_READD", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_duo_team();
    room.write_middleware(
        "limit-worker",
        "export default (req, _ctx, next) => limit(next(req), 'heavy', 1);\n",
    );
    let labeled_machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"limit-worker\"]\n",
    );
    let plain_machine = room.write_config("");
    let wt = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &labeled_machine.agents.worktree,
        Some("feat"),
        None,
        crate::worktree::LaunchBase::Team,
    )
    .unwrap();
    room.setup_provider("claude", "default", &labeled_machine);
    room.setup_provider("codex", "default", &labeled_machine);
    room.trust_dir("claude", "default", &labeled_machine, &wt.cwd);
    room.trust_dir("codex", "default", &labeled_machine, &wt.cwd);

    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt.cwd.to_string_lossy().into_owned(),
    );
    room.seed_agent_at(
        "claude",
        "launch_feat-lead",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("lead".to_owned()),
            profile: Some("lead_prof".to_owned()),
            lane: Some(lane.clone()),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_feat-lead"),
        "live-feat-lead",
        &wt.cwd,
    );
    room.seed_agent_at(
        "codex",
        "launch_feat-worker",
        "worker",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("worker".to_owned()),
            profile: Some("worker_prof".to_owned()),
            lane: Some(lane),
            labels: ["heavy".to_owned()].into_iter().collect(),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "codex",
        &AgentSessionId::from("launch_feat-worker"),
        "live-feat-worker",
        &wt.cwd,
    );

    let Preparation::Prepared(prepared_labeled) = super::super::prepare_layout_with_clock(
        room.layout_request(
            labeled_machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.worker"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
    )
    .expect("reconcile-only labeled prepares") else {
        panic!("expected prepared");
    };
    assert!(launch_reservation_files().is_empty());

    let Preparation::Prepared(prepared_unlabeled) = prepare_layout(
        room.layout_request(
            plain_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.worker"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("reconcile-only unlabeled prepares") else {
        panic!("expected prepared");
    };

    let mut end_worker = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("live-feat-worker")),
        crate::agents::LifecycleSignal::Ended,
    );
    end_worker.launch_id = Some(AgentSessionId::from("launch_feat-worker"));
    end_worker.worktree_path = Some(wt.cwd.display().to_string());
    room.store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: AgentKind::new_unchecked("codex"),
            event_name: "SessionEnd",
            observation: &end_worker,
            spawned_subagents: &[],
        })
        .unwrap();

    let PreparedState::Layout(labeled_layout) = prepared_labeled.state else {
        panic!("expected layout");
    };
    let mut labeled_interaction = RecordingInteraction::default();
    let err = match super::super::settle_layout(*labeled_layout, &mut labeled_interaction) {
        Ok(_) => panic!("labeled re-add after reconcile-only must fail closed"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("ended while") && err.to_string().contains("again"),
        "expected fail-closed member-ended error telling user to run again, got: {err:#}"
    );
    assert!(
        !labeled_interaction
            .notices
            .iter()
            .any(|notice| notice.contains("starting a fresh one")),
        "fail-closed re-add must not announce starting a fresh one: {:?}",
        labeled_interaction.notices
    );

    let PreparedState::Layout(unlabeled_layout) = prepared_unlabeled.state else {
        panic!("expected layout");
    };
    assert!(
        matches!(
            super::super::settle_layout(*unlabeled_layout, &mut RecordingInteraction::default())
                .expect("unlabeled re-add must still launch"),
            super::super::execute::SettledLayout::Fresh(_)
        ),
        "unlabeled re-add must still settle as Fresh"
    );

    let Preparation::Prepared(direct_readd) = prepare_layout(
        room.layout_request(
            labeled_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.worker"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
    )
    .expect("direct re-add with live peer must reserve only the 1 re-added seat and pass max=1") else {
        panic!("expected prepared");
    };
    assert_eq!(
        launch_reservation_files().len(),
        1,
        "direct re-add must reserve only the re-added seat"
    );
    let PreparedState::Layout(direct_layout) = direct_readd.state else {
        panic!("expected layout");
    };
    assert!(
        matches!(
            super::super::settle_layout(*direct_layout, &mut RecordingInteraction::default())
                .expect("direct reserved re-add must settle as Fresh"),
            super::super::execute::SettledLayout::Fresh(_)
        ),
        "direct reserved re-add must launch cleanly"
    );
}

#[test]
fn cohort_closed_after_reconcile_only_fails_closed_before_entry_notice_or_refusal() {
    let name = concat!(
        module_path!(),
        "::cohort_closed_after_reconcile_only_fails_closed_before_entry_notice_or_refusal"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_A9_CLOSED", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_duo_team();
    room.write_middleware(
        "limit-duo",
        "export default (req, _ctx, next) => limit(next(req), 'heavy', 2);\n",
    );
    let machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"limit-duo\"]\n",
    );
    let wt = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &machine.agents.worktree,
        Some("feat"),
        None,
        crate::worktree::LaunchBase::Team,
    )
    .unwrap();
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);
    room.trust_dir("claude", "default", &machine, &wt.cwd);
    room.trust_dir("codex", "default", &machine, &wt.cwd);

    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt.cwd.to_string_lossy().into_owned(),
    );
    let heavy: BTreeSet<String> = ["heavy".to_owned()].into_iter().collect();
    room.seed_agent_at(
        "claude",
        "launch_feat-lead",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("lead".to_owned()),
            profile: Some("lead_prof".to_owned()),
            lane: Some(lane.clone()),
            labels: heavy.clone(),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_feat-lead"),
        "live-feat-lead",
        &wt.cwd,
    );
    room.seed_agent_at(
        "codex",
        "launch_feat-worker",
        "worker",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("worker".to_owned()),
            profile: Some("worker_prof".to_owned()),
            lane: Some(lane),
            labels: heavy,
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "codex",
        &AgentSessionId::from("launch_feat-worker"),
        "live-feat-worker",
        &wt.cwd,
    );

    let prepare_reconcile = |existing: bool| {
        let Preparation::Prepared(prepared) = super::super::prepare_layout_with_clock(
            room.layout_request(
                machine.clone(),
                LayoutLaunch {
                    ask: LayoutAsk::fresh(
                        crate::harness::seat::SeatRequest::for_profile("duo"),
                        LaunchKnobs::default(),
                    ),
                    cohort: CohortRequest {
                        worktree: Some("feat".into()),
                        existing,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ),
            &mut RecordingInteraction::default(),
            &FakeGateClock::now(),
        )
        .expect("reconcile-only prepare must succeed while cohort is live") else {
            panic!("expected prepared");
        };
        let PreparedState::Layout(layout) = prepared.state else {
            panic!("expected layout");
        };
        layout
    };

    let prepared_existing = prepare_reconcile(true);
    let prepared_clean = prepare_reconcile(false);
    let prepared_dirty = prepare_reconcile(false);
    assert!(launch_reservation_files().is_empty());

    for (kind, session, launch_id) in [
        ("claude", "live-feat-lead", "launch_feat-lead"),
        ("codex", "live-feat-worker", "launch_feat-worker"),
    ] {
        let mut end = crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from(session)),
            crate::agents::LifecycleSignal::Ended,
        );
        end.launch_id = Some(AgentSessionId::from(launch_id));
        end.worktree_path = Some(wt.cwd.display().to_string());
        room.store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: &room.workspace.session_name,
                agent_kind: AgentKind::new_unchecked(kind),
                event_name: "SessionEnd",
                observation: &end,
                spawned_subagents: &[],
            })
            .unwrap();
    }

    for (label, prepared) in [
        ("closed with --existing", prepared_existing),
        ("closed clean worktree", prepared_clean),
    ] {
        let mut interaction = RecordingInteraction::default();
        let err = match super::super::settle_layout(*prepared, &mut interaction) {
            Ok(_) => panic!("{label}: closed cohort after reconcile-only must fail closed"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("ended while") && err.to_string().contains("again"),
            "{label}: expected member-ended bail, got: {err:#}"
        );
        assert!(
            interaction.notices.is_empty(),
            "{label}: fail-closed bail must precede every notice: {:?}",
            interaction.notices
        );
    }

    std::fs::write(wt.cwd.join("wip.txt"), "uncommitted\n").unwrap();
    let mut dirty_interaction = RecordingInteraction::default();
    let dirty_err = match super::super::settle_layout(*prepared_dirty, &mut dirty_interaction) {
        Ok(_) => panic!("closed dirty cohort after reconcile-only must fail closed"),
        Err(err) => err,
    };
    assert!(
        dirty_err.to_string().contains("ended while") && dirty_err.to_string().contains("again"),
        "closed dirty cohort must fail with member-ended bail before EntryRefusal, got: {dirty_err:#}"
    );
    assert!(
        dirty_err
            .downcast_ref::<super::super::worktree_entry::EntryRefusal>()
            .is_none(),
        "must not run worktree entry refusal ahead of fail-closed bail"
    );
    assert!(
        dirty_interaction.notices.is_empty(),
        "dirty closed cohort must emit no notice before bail: {:?}",
        dirty_interaction.notices
    );
}

#[test]
fn cohort_reissue_at_or_below_limit_reconciles_while_readd_still_holds_and_ctx_count_stays_true() {
    let name = concat!(
        module_path!(),
        "::cohort_reissue_at_or_below_limit_reconciles_while_readd_still_holds_and_ctx_count_stays_true"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_R1_REISSUE", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.install_tmux_shim();
    room.write_duo_team();
    room.write_middleware(
        "limit-at-team",
        r#"
        export default (req, ctx, next) => {
            const seen = ctx.count("heavy");
            return note(limit(next(req), "heavy", 2), `count=${seen}`);
        };
        "#,
    );
    room.write_middleware(
        "limit-below-team",
        "export default (req, _ctx, next) => limit(next(req), 'heavy', 1);\n",
    );
    let at_limit_machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"limit-at-team\"]\n",
    );
    let below_limit_machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"limit-below-team\"]\n",
    );
    let wt = crate::worktree::resolve_launch_checkout(
        &room.workspace,
        &at_limit_machine.agents.worktree,
        Some("feat"),
        None,
        crate::worktree::LaunchBase::Team,
    )
    .unwrap();
    room.setup_provider("claude", "default", &at_limit_machine);
    room.setup_provider("codex", "default", &at_limit_machine);
    room.trust_dir("claude", "default", &at_limit_machine, &wt.cwd);
    room.trust_dir("codex", "default", &at_limit_machine, &wt.cwd);

    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt.cwd.to_string_lossy().into_owned(),
    );
    let heavy_labels: BTreeSet<String> = ["heavy".to_owned()].into_iter().collect();
    room.seed_agent_at(
        "claude",
        "launch_feat-lead",
        "lead",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("lead".to_owned()),
            profile: Some("lead_prof".to_owned()),
            lane: Some(lane.clone()),
            labels: heavy_labels.clone(),
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "claude",
        &AgentSessionId::from("launch_feat-lead"),
        "live-feat-lead",
        &wt.cwd,
    );
    room.seed_agent_at(
        "codex",
        "launch_feat-worker",
        "worker",
        LaunchLogin::RoomDefault,
        LaunchParams {
            team: Some("duo".to_owned()),
            role: Some("worker".to_owned()),
            profile: Some("worker_prof".to_owned()),
            lane: Some(lane),
            labels: heavy_labels,
            ..Default::default()
        },
        &wt.cwd,
    );
    room.adopt_launch(
        "codex",
        &AgentSessionId::from("launch_feat-worker"),
        "live-feat-worker",
        &wt.cwd,
    );

    let at_limit_clock = FakeGateClock::now();
    let Preparation::Prepared(at_limit) = super::super::prepare_layout_with_clock(
        room.layout_request(
            at_limit_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &at_limit_clock,
    )
    .expect("re-issue onto live cohort at its limit must not hold or reject") else {
        panic!("expected prepared");
    };
    assert_eq!(at_limit_clock.sleep_count(), 0);
    assert!(launch_reservation_files().is_empty());
    let PreparedState::Layout(at_limit_layout) = at_limit.state else {
        panic!("expected layout");
    };
    let notes: Vec<Vec<String>> = at_limit_layout
        .layout
        .agent_cells()
        .map(|cell| {
            cell.launch
                .middleware
                .as_ref()
                .map(|stamp| stamp.notes.clone())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        notes,
        vec![vec!["count=2".to_owned()], vec!["count=3".to_owned()]],
        "ctx.count on re-issue must still count the live cohort members"
    );
    assert!(
        matches!(
            super::super::settle_layout(*at_limit_layout, &mut RecordingInteraction::default())
                .expect("at-limit re-issue must reconcile"),
            super::super::execute::SettledLayout::Handled(
                super::super::LaunchOutcome::Existing { .. }
            )
        ),
        "at-limit re-issue must settle as Existing"
    );

    let below_clock = FakeGateClock::now();
    let Preparation::Prepared(below_limit) = super::super::prepare_layout_with_clock(
        room.layout_request(
            below_limit_machine.clone(),
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &below_clock,
    )
    .expect("re-issue onto live cohort below team-size limit must not hold or reject") else {
        panic!("expected prepared");
    };
    assert_eq!(below_clock.sleep_count(), 0);
    assert!(launch_reservation_files().is_empty());
    let PreparedState::Layout(below_layout) = below_limit.state else {
        panic!("expected layout");
    };
    assert!(
        matches!(
            super::super::settle_layout(*below_layout, &mut RecordingInteraction::default())
                .expect("below-limit re-issue must reconcile"),
            super::super::execute::SettledLayout::Handled(
                super::super::LaunchOutcome::Existing { .. }
            )
        ),
        "below-limit re-issue must settle as Existing"
    );

    let mut end_worker = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("live-feat-worker")),
        crate::agents::LifecycleSignal::Ended,
    );
    end_worker.launch_id = Some(AgentSessionId::from("launch_feat-worker"));
    end_worker.worktree_path = Some(wt.cwd.display().to_string());
    room.store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: AgentKind::new_unchecked("codex"),
            event_name: "SessionEnd",
            observation: &end_worker,
            spawned_subagents: &[],
        })
        .unwrap();

    let readd_clock = FakeGateClock::now();
    let readd_err = super::super::prepare_layout_with_clock(
        room.layout_request(
            below_limit_machine,
            LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("duo.worker"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("feat".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        &mut RecordingInteraction::default(),
        &readd_clock,
    )
    .err()
    .expect("re-add under max=1 with live labeled peer must still hold");
    assert_eq!(readd_clock.elapsed_ms(), 2_000);
    assert!(
        matches!(
            readd_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::HoldTimeout { key, hold, .. })
                if key == "limit:heavy" && hold.contains("limit `heavy` reached (1/1 running)")
        ),
        "expected limit:heavy HoldTimeout on re-add, got: {readd_err:#}"
    );
}

#[test]
fn stale_lock_race_re_evaluates_with_fresh_census_into_balancer_fallback() {
    let name = concat!(
        module_path!(),
        "::stale_lock_race_re_evaluates_with_fresh_census_into_balancer_fallback"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_STALE_BALANCER", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_middleware(
        "balancer",
        r#"
        export default function (req, _ctx, next) {
            const first = attempt(() => limit(next({ ...req, model: "sonnet" }), "slot:a", 1));
            if (first.plan) return note(first.plan, "picked=a");
            if (first.hold) {
                return note(limit(next({ ...req, model: "haiku" }), "slot:b", 1), "picked=b");
            }
            return reject("unexpected");
        }
        "#,
    );
    let machine = room
        .write_config("[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"balancer\"]\n");
    room.setup_provider("claude", "default", &machine);
    let effective = crate::config::effective::load(&machine, &room.repo).unwrap();
    let seat_req = crate::harness::seat::SeatRequest::for_profile("claude");
    let knobs = LaunchKnobs::default();
    let pass_req = super::super::seat_resolver::LayoutPassRequest {
        seat: &seat_req,
        knobs: &knobs,
        scope: crate::config::effective::ProfileScope::Agents,
        prompt: None,
        budget: None,
        lane: None,
        enforce_name_cardinality: false,
        embedded: crate::harness::plan::EmbeddedAdmission::None,
        teams_scene: false,
        one_seat: false,
        single_agent_only: false,
        call: None,
        leader_default_mode: None,
        disallow_team: false,
        cohort_probe: None,
    };
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        super::super::Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx = GateContext {
        throttle: &machine.throttle,
        root: &room.repo,
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };
    let clock = FakeGateClock::now();
    let mut competitor_guard: Option<crate::harness::throttle::LaunchReservationGuard> = None;
    let mut admit_calls = 0usize;
    let mut attempts = 0usize;
    let (picked_note, admitted) = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &clock,
        None,
        |_cfg, call| {
            admit_calls += 1;
            let AdmissionCall::ReserveOnly {
                reservations,
                limits,
                exclude_launch,
            } = call
            else {
                panic!("expected ReserveOnly for typed limited launch");
            };
            if admit_calls == 1 {
                let crate::harness::throttle::AdmitOutcome::Admitted(comp) =
                    crate::harness::throttle::admit_reservations(
                        &[crate::harness::throttle::LaunchReservationSeat {
                            seat_id: AgentSessionId::from("competitor-slot-a"),
                            workspace_id: room.workspace.workspace_id.clone(),
                            labels: vec!["slot:a".to_owned()],
                        }],
                        &[crate::harness::throttle::LabelLimit {
                            key: "slot:a".to_owned(),
                            max: 1,
                            per: None,
                        }],
                        None,
                    )
                    .expect("competitor reserves slot:a before victim reaches lock")
                else {
                    panic!("expected competitor admitted");
                };
                competitor_guard = comp.reservations;
            }
            crate::harness::throttle::admit_reservations(reservations, limits, exclude_launch)
                .map(AdmissionResult::from)
        },
        |attempt_now, _| {
            attempts += 1;
            let chain = super::super::middleware::load_launch_chain(&machine.middleware)
                .map_err(AttemptError::load)?;
            let facts = super::super::seat_resolver::ResolveFacts::read(
                room.store.runtime_paths(),
                room.store.paths(),
                &room.repo,
                &machine,
                attempt_now,
            );
            let ctx_input = super::super::middleware::build_launch_ctx_input(
                &chain,
                super::super::middleware::LaunchCtxParams {
                    origin: &origin,
                    caller: None,
                    paths: super::super::middleware::LaunchCtxPaths::Settled {
                        checkout: &room.repo,
                        worktree_name: None,
                    },
                    facts: super::super::middleware::LaunchFactScope {
                        runtime: room.store.runtime_paths(),
                        state: room.store.paths(),
                        workspace: &room.workspace,
                        machine: &machine,
                        room_accounts: &facts.room_accounts,
                    },
                    fact_memo: None,
                    now: attempt_now,
                    context_override: None,
                    exclude_launch: None,
                },
            )?;
            let super::super::seat_resolver::LayoutPassOutcome::Ready(mut pass) =
                super::super::seat_resolver::resolve_layout_pass_with_chain(
                    &pass_req,
                    None,
                    &machine,
                    &effective,
                    &facts,
                    &chain,
                    ctx_input.as_ref(),
                )
                .map_err(|err| AttemptError::with_traces(err.error.source, err.traces))?
            else {
                panic!("balancer must not surface hold while slot:b is free");
            };
            let reservations = prepare_cell_reservations(
                &room.workspace.workspace_id,
                pass.layout.agent_cells_mut(),
            );
            let note = pass
                .layout
                .agent_cells()
                .next()
                .unwrap()
                .launch
                .middleware
                .as_ref()
                .unwrap()
                .notes[0]
                .clone();
            Ok(AttemptStep::Ready {
                value: note,
                admission: None,
                reservations,
                limits: std::mem::take(&mut pass.limits),
                exclude_launch: None,
                census: ctx_input
                    .as_ref()
                    .and_then(|input| input.take_label_census()),
                starts: ctx_input
                    .as_ref()
                    .and_then(|input| input.take_launch_starts()),
                headroom_hold: None,
                traces: std::mem::take(&mut pass.traces),
            })
        },
    )
    .expect("stale victim must re-evaluate immediately into slot:b");

    assert_eq!(picked_note, "picked=b");
    assert_eq!(
        attempts, 2,
        "attempt 1 lost race on slot:a, attempt 2 picked slot:b"
    );
    assert_eq!(admit_calls, 2);
    assert_eq!(clock.sleep_count(), 0, "stale retry must not sleep");
    assert_eq!(
        launch_reservation_files().len(),
        2,
        "competitor slot:a + victim slot:b reservations both live"
    );
    drop(admitted);
    drop(competitor_guard);
    assert!(launch_reservation_files().is_empty());
}

#[test]
fn asymmetric_launch_at_capacity_holds_off_lock_once_per_tick_with_demand_reason() {
    let name = concat!(
        module_path!(),
        "::asymmetric_launch_at_capacity_holds_off_lock_once_per_tick_with_demand_reason"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_A1_ASYM_HOLD", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_duo_team();
    room.write_middleware(
        "asym-gpu",
        r#"
        export default function (req, ctx, next) {
            const p = next(req);
            if (ctx.seat.index === 0) {
                log("asym-seat0");
                return limit(p, "gpu", 3);
            }
            return label(p, "gpu");
        }
        "#,
    );
    room.write_middleware(
        "asym-gpu-custom",
        r#"
        export default function (req, ctx, next) {
            const p = next(req);
            if (ctx.seat.index === 0) {
                return limit(p, "gpu", 3, { reason: "gpu cluster busy" });
            }
            return label(p, "gpu");
        }
        "#,
    );
    let machine = room
        .write_config("[throttle]\nwait-timeout = \"1s\"\n[middleware]\nlaunch = [\"asym-gpu\"]\n");
    let custom_machine = room.write_config(
        "[throttle]\nwait-timeout = \"1s\"\n[middleware]\nlaunch = [\"asym-gpu-custom\"]\n",
    );
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("codex", "default", &machine);

    let gpu_labels: BTreeSet<String> = ["gpu".to_owned()].into_iter().collect();
    for (kind, id, session_id, name, pane) in [
        (
            "claude",
            "launch_gpu-live-1",
            "sess-gpu-1",
            "gpu-one",
            "%11",
        ),
        ("codex", "launch_gpu-live-2", "sess-gpu-2", "gpu-two", "%12"),
    ] {
        room.seed_agent(
            kind,
            id,
            name,
            LaunchLogin::RoomDefault,
            LaunchParams {
                labels: gpu_labels.clone(),
                ..Default::default()
            },
        );
        let mut obs = crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from(session_id)),
            crate::agents::LifecycleSignal::Registered,
        );
        let pid = std::process::id();
        obs.launch_id = Some(AgentSessionId::from(id));
        obs.agent_pid = Some(pid);
        obs.agent_process_start = crate::proc::process_start_token(pid);
        obs.pane_id = Some(crate::PaneId::from_parts(crate::ids::MuxName::Tmux, pane));
        obs.worktree_path = Some(room.repo.to_string_lossy().into_owned());
        room.store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: &room.workspace.session_name,
                agent_kind: AgentKind::new_unchecked(kind),
                event_name: "SessionStart",
                observation: &obs,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    assert_eq!(
        crate::harness::throttle::label_census(None).count("gpu"),
        2,
        "test fixture must have 2 live gpu agents"
    );

    let mut wf_req = room.layout_request(
        machine.clone(),
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    let _ = std::fs::remove_file(super::super::middleware::log_path());
    wf_req.starter = Starter::Workflow;
    let wf_err = match super::super::prepare_layout_with_clock(
        wf_req,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
    ) {
        Ok(prep) => {
            let census = crate::harness::throttle::label_census(None);
            panic!(
                "asymmetric launch 2 live + 2 needed vs max 3 must hold (census gpu={}, handled={})",
                census.count("gpu"),
                matches!(prep, Preparation::Handled(_)),
            );
        }
        Err(err) => err,
    };
    assert!(
        matches!(
            wf_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Hold { key, reason })
                if key == "limit:gpu"
                    && reason.contains("limit `gpu` reached (2/3 running, this launch needs 2)")
        ),
        "expected limit:gpu hold naming launch demand, got: {wf_err:#}"
    );
    let hold_records = read_middleware_log_records();
    let hold_trace = hold_records
        .iter()
        .find_map(|record| record.trace.as_ref())
        .expect("off-lock whole-launch hold must log its rewritten trace");
    assert!(
        matches!(
            hold_trace.result,
            crate::harness::middleware::TraceOutcome::Hold { ref key, ref reason, .. }
                if key == "limit:gpu"
                    && reason == "limit `gpu` reached (2/3 running, this launch needs 2)"
        ),
        "expected rewritten Hold trace, got: {hold_trace:#?}"
    );
    assert!(
        hold_trace.next_calls.iter().all(|call| !call.returned)
            && hold_trace.logs.iter().all(|entry| !entry.returned),
        "rewritten off-lock hold trace must clear returned marks: {hold_trace:#?}"
    );

    let mut custom_wf_req = room.layout_request(
        custom_machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("duo"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    custom_wf_req.starter = Starter::Workflow;
    let custom_err = match super::super::prepare_layout_with_clock(
        custom_wf_req,
        &mut RecordingInteraction::default(),
        &FakeGateClock::now(),
    ) {
        Ok(_) => panic!("custom asymmetric hold must hold"),
        Err(err) => err,
    };
    assert!(
        matches!(
            custom_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::Hold { key, reason })
                if key == "limit:gpu" && reason.ends_with(": gpu cluster busy")
        ),
        "custom options.reason must replace default reason: {custom_err:#}"
    );

    let effective = crate::config::effective::load(&machine, &room.repo).unwrap();
    let seat_req = crate::harness::seat::SeatRequest::for_profile("duo");
    let knobs = LaunchKnobs::default();
    let pass_req = super::super::seat_resolver::LayoutPassRequest {
        seat: &seat_req,
        knobs: &knobs,
        scope: crate::config::effective::ProfileScope::Agents,
        prompt: None,
        budget: None,
        lane: None,
        enforce_name_cardinality: false,
        embedded: crate::harness::plan::EmbeddedAdmission::None,
        teams_scene: false,
        one_seat: false,
        single_agent_only: false,
        call: None,
        leader_default_mode: None,
        disallow_team: false,
        cohort_probe: None,
    };
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx = GateContext {
        throttle: &machine.throttle,
        root: &room.repo,
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };
    let clock = FakeGateClock::now();
    let mut attempts = 0usize;
    let mut admit_calls = 0usize;
    let typed_err = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &clock,
        None,
        |_cfg, call| {
            admit_calls += 1;
            let AdmissionCall::ReserveOnly {
                reservations,
                limits,
                exclude_launch,
            } = call
            else {
                panic!("expected ReserveOnly");
            };
            crate::harness::throttle::admit_reservations(reservations, limits, exclude_launch)
                .map(AdmissionResult::from)
        },
        |attempt_now, _| {
            attempts += 1;
            let chain = super::super::middleware::load_launch_chain(&machine.middleware)
                .map_err(AttemptError::load)?;
            let facts = super::super::seat_resolver::ResolveFacts::read(
                room.store.runtime_paths(),
                room.store.paths(),
                &room.repo,
                &machine,
                attempt_now,
            );
            let ctx_input = super::super::middleware::build_launch_ctx_input(
                &chain,
                super::super::middleware::LaunchCtxParams {
                    origin: &origin,
                    caller: None,
                    paths: super::super::middleware::LaunchCtxPaths::Settled {
                        checkout: &room.repo,
                        worktree_name: None,
                    },
                    facts: super::super::middleware::LaunchFactScope {
                        runtime: room.store.runtime_paths(),
                        state: room.store.paths(),
                        workspace: &room.workspace,
                        machine: &machine,
                        room_accounts: &facts.room_accounts,
                    },
                    fact_memo: None,
                    now: attempt_now,
                    context_override: None,
                    exclude_launch: None,
                },
            )?;
            let super::super::seat_resolver::LayoutPassOutcome::Ready(mut pass) =
                super::super::seat_resolver::resolve_layout_pass_with_chain(
                    &pass_req,
                    None,
                    &machine,
                    &effective,
                    &facts,
                    &chain,
                    ctx_input.as_ref(),
                )
                .map_err(|err| AttemptError::with_traces(err.error.source, err.traces))?
            else {
                panic!("seat 0 passes off-lock (2+0+1 <= 3) and seat 1 only labels");
            };
            let reservations = prepare_cell_reservations(
                &room.workspace.workspace_id,
                pass.layout.agent_cells_mut(),
            );
            let census = ctx_input
                .as_ref()
                .and_then(|input| input.take_label_census());
            let starts = ctx_input
                .as_ref()
                .and_then(|input| input.take_launch_starts());
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations,
                limits: std::mem::take(&mut pass.limits),
                exclude_launch: None,
                census,
                starts,
                headroom_hold: None,
                traces: std::mem::take(&mut pass.traces),
            })
        },
    )
    .expect_err("typed asymmetric launch at capacity must time out as HoldTimeout");

    assert_eq!(
        admit_calls, 0,
        "off-lock whole-launch capacity check must hold without acquiring the lock"
    );
    assert_eq!(clock.sleep_count(), 2);
    assert_eq!(
        attempts, 2,
        "must evaluate once per 500ms tick, not 4 stale retries per tick"
    );
    assert!(
        matches!(
            typed_err.downcast_ref::<super::super::MiddlewareError>(),
            Some(super::super::MiddlewareError::HoldTimeout { key, hold, .. })
                if key == "limit:gpu"
                    && hold.contains("limit `gpu` reached (2/3 running, this launch needs 2)")
        ),
        "expected limit:gpu HoldTimeout naming launch demand, got: {typed_err:#}"
    );
}

#[test]
fn whole_launch_reject_fix_offers_fewer_seats_only_above_a_zero_limit() {
    let make_limit = |max: u32| SeatLimit {
        seat: "claude".to_owned(),
        trace_index: None,
        key: "gpu".to_owned(),
        max,
        per: None,
        file: PathBuf::from("/mw/lim.js"),
        reason: None,
    };
    let (_, zero_fixes) = whole_launch_reject_detail(&make_limit(0), 1);
    assert_eq!(
        zero_fixes,
        vec!["raise the `gpu` limit in /mw/lim.js to at least 1".to_owned()]
    );
    let (_, two_fixes) = whole_launch_reject_detail(&make_limit(2), 3);
    assert_eq!(
        two_fixes,
        vec![
            "raise the `gpu` limit in /mw/lim.js to at least 3, or launch fewer seats under `gpu`"
                .to_owned()
        ]
    );
}

#[test]
fn windowed_and_concurrent_limits_coexist_with_distinct_hold_keys_in_start_gate() {
    use crate::harness::middleware::LimitWindow;
    use crate::harness::throttle::{LabelCensus, LabelLimit, LaunchStarts};

    let throttle = throttle_config_from_toml("wait-timeout = '1s'\n");
    let ctx = GateContext {
        throttle: &throttle,
        root: Path::new("/repo"),
        task: "wf",
        automation_stamped: false,
        skip_capacity: false,
    };
    let ws = crate::ids::WorkspaceId::from_project_root(Path::new("/repo"));
    let mw_file = PathBuf::from("/mw/lim.js");
    let one_hour = LimitWindow::parse("1h").unwrap();
    let one_day = LimitWindow::parse("1d").unwrap();
    let base_ms: u64 = 10 * 86_400_000;

    let seats = || {
        vec![
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("s0"),
                workspace_id: ws.clone(),
                labels: vec!["claude".to_owned()],
            },
            crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("s1"),
                workspace_id: ws.clone(),
                labels: vec!["claude".to_owned()],
            },
        ]
    };
    let coexisting_limits = || {
        vec![
            SeatLimit {
                seat: "seat 0".to_owned(),
                trace_index: None,
                key: "claude".to_owned(),
                max: 4,
                per: None,
                file: mw_file.clone(),
                reason: Some("looser concurrent".to_owned()),
            },
            SeatLimit {
                seat: "seat 0".to_owned(),
                trace_index: None,
                key: "claude".to_owned(),
                max: 2,
                per: None,
                file: mw_file.clone(),
                reason: None,
            },
            SeatLimit {
                seat: "seat 0".to_owned(),
                trace_index: None,
                key: "claude".to_owned(),
                max: 5,
                per: Some(one_hour),
                file: mw_file.clone(),
                reason: None,
            },
            SeatLimit {
                seat: "seat 0".to_owned(),
                trace_index: None,
                key: "claude".to_owned(),
                max: 10,
                per: Some(one_day),
                file: mw_file.clone(),
                reason: Some("daily cap".to_owned()),
            },
        ]
    };

    let mut forwarded_limits = Vec::new();
    let _ = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &FakeGateClock::at(base_ms),
        None,
        |_cfg, call| {
            let AdmissionCall::ReserveOnly { limits, .. } = call else {
                panic!("expected ReserveOnly");
            };
            forwarded_limits = limits.to_vec();
            Ok(AdmissionResult::Admitted(AdmittedStart::default()))
        },
        |_now, _| {
            Ok(AttemptStep::Ready {
                value: (),
                admission: None,
                reservations: seats(),
                limits: coexisting_limits(),
                exclude_launch: None,
                census: Some(LabelCensus::from_counts(BTreeMap::new())),
                starts: Some(LaunchStarts::default()),
                headroom_hold: None,
                traces: Vec::new(),
            })
        },
    )
    .expect("three coexisting limits must forward all tightest (key, per) pairs");
    assert_eq!(
        forwarded_limits,
        vec![
            LabelLimit {
                key: "claude".to_owned(),
                max: 2,
                per: None,
            },
            LabelLimit {
                key: "claude".to_owned(),
                max: 5,
                per: Some(one_hour.as_duration()),
            },
            LabelLimit {
                key: "claude".to_owned(),
                max: 10,
                per: Some(one_day.as_duration()),
            },
        ]
    );

    for (case, conc_count, hr_starts, day_only_starts, expected_key, expected_sub) in [
        (
            "concurrent off-lock",
            1usize,
            0usize,
            0usize,
            "limit:claude",
            "limit `claude` reached (1/2 running, this launch needs 2)",
        ),
        (
            "1h off-lock",
            0,
            4,
            0,
            "limit:claude/1h",
            "limit `claude` reached (4/5 started in 1h, this launch needs 2)",
        ),
        (
            "1d off-lock custom reason",
            0,
            0,
            9,
            "limit:claude/1d",
            ": daily cap",
        ),
    ] {
        let mut started = Vec::new();
        for i in 0..hr_starts {
            started.push((
                "claude",
                AgentSessionId::from(format!("hr-{i}")),
                base_ms - 600_000,
            ));
        }
        for i in 0..day_only_starts {
            started.push((
                "claude",
                AgentSessionId::from(format!("day-{i}")),
                base_ms - 7_200_000,
            ));
        }
        let err = run_attempts_with(
            StartClass::WorkflowStep,
            &ctx,
            &mut RecordingInteraction::default(),
            &FakeGateClock::at(base_ms),
            None,
            |_cfg, _call| panic!("{case}: off-lock capacity check must hold before lock"),
            |_now, _| {
                Ok(AttemptStep::Ready {
                    value: (),
                    admission: None,
                    reservations: seats(),
                    limits: coexisting_limits(),
                    exclude_launch: None,
                    census: (conc_count > 0).then(|| {
                        LabelCensus::from_counts(BTreeMap::from([(
                            "claude".to_owned(),
                            conc_count,
                        )]))
                    }),
                    starts: Some(LaunchStarts::from_entries(&[], &started)),
                    headroom_hold: None,
                    traces: Vec::new(),
                })
            },
        )
        .expect_err(&format!("{case}: expected Hold"));
        assert!(
            matches!(
                err.downcast_ref::<super::super::MiddlewareError>(),
                Some(super::super::MiddlewareError::Hold { key, reason })
                    if key == expected_key && reason.contains(expected_sub)
            ),
            "{case}: expected key={expected_key} with {expected_sub:?}, got {err:#}"
        );
    }

    for (case, per, max, count, expected_key, expected_sub) in [
        (
            "stale concurrent",
            None,
            2u32,
            1usize,
            "limit:claude",
            "limit `claude` reached (1/2 running, this launch needs 2)",
        ),
        (
            "stale 1h",
            Some(one_hour.as_duration()),
            5,
            4,
            "limit:claude/1h",
            "limit `claude` reached (4/5 started in 1h, this launch needs 2)",
        ),
        (
            "stale 1d custom",
            Some(one_day.as_duration()),
            10,
            9,
            "limit:claude/1d",
            ": daily cap",
        ),
    ] {
        let err = run_attempts_with(
            StartClass::WorkflowStep,
            &ctx,
            &mut RecordingInteraction::default(),
            &FakeGateClock::at(base_ms),
            None,
            |_cfg, _call| {
                Ok(AdmissionResult::OverLimit {
                    key: "claude".to_owned(),
                    max,
                    per,
                    count,
                })
            },
            |_now, _| {
                Ok(AttemptStep::Ready {
                    value: (),
                    admission: None,
                    reservations: seats(),
                    limits: coexisting_limits(),
                    exclude_launch: None,
                    census: None,
                    starts: None,
                    headroom_hold: None,
                    traces: Vec::new(),
                })
            },
        )
        .expect_err(&format!("{case}: expected fallback Hold"));
        assert!(
            matches!(
                err.downcast_ref::<super::super::MiddlewareError>(),
                Some(super::super::MiddlewareError::Hold { key, reason })
                    if key == expected_key && reason.contains(expected_sub)
            ),
            "{case}: expected key={expected_key} with {expected_sub:?}, got {err:#}"
        );
    }

    let win_zero = SeatLimit {
        seat: "claude".to_owned(),
        trace_index: None,
        key: "claude".to_owned(),
        max: 0,
        per: Some(one_hour),
        file: mw_file.clone(),
        reason: None,
    };
    let (reason0, fixes0) = whole_launch_reject_detail(&win_zero, 1);
    assert_eq!(
        reason0,
        "limit `claude` (per 1h) allows at most 0, but this launch needs 1 seat"
    );
    assert_eq!(
        fixes0,
        vec!["raise the `claude` (per 1h) limit in /mw/lim.js to at least 1".to_owned()]
    );

    let win_two = SeatLimit {
        seat: "claude".to_owned(),
        trace_index: None,
        key: "claude".to_owned(),
        max: 1,
        per: Some(one_hour),
        file: mw_file,
        reason: None,
    };
    let (reason2, fixes2) = whole_launch_reject_detail(&win_two, 2);
    assert_eq!(
        reason2,
        "limit `claude` (per 1h) allows at most 1, but this launch needs 2 seats"
    );
    assert_eq!(
        fixes2,
        vec![
            "raise the `claude` (per 1h) limit in /mw/lim.js to at least 2, or launch fewer seats under `claude`"
                .to_owned()
        ]
    );
}

#[test]
fn windowed_hold_clears_when_only_time_passes() {
    let name = concat!(
        module_path!(),
        "::windowed_hold_clears_when_only_time_passes"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WINDOW_TIME_CLEAR", &[]) {
        return;
    }

    struct PinnedGateClock {
        start_ms: u64,
        now_ms: std::sync::atomic::AtomicU64,
        sleeps: std::sync::Mutex<Vec<Duration>>,
        pin: std::cell::RefCell<Option<crate::utils::time::ReplayClockGuard>>,
    }

    impl PinnedGateClock {
        fn at(start_ms: u64) -> Self {
            let ts = jiff::Timestamp::from_millisecond(start_ms as i64).unwrap();
            let guard = crate::utils::time::pin_clock(ts);
            Self {
                start_ms,
                now_ms: std::sync::atomic::AtomicU64::new(start_ms),
                sleeps: std::sync::Mutex::new(Vec::new()),
                pin: std::cell::RefCell::new(Some(guard)),
            }
        }

        fn elapsed_ms(&self) -> u64 {
            self.now_ms
                .load(std::sync::atomic::Ordering::SeqCst)
                .saturating_sub(self.start_ms)
        }
    }

    impl GateClock for PinnedGateClock {
        fn now_ms(&self) -> u64 {
            self.now_ms.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn sleep(&self, duration: Duration) {
            self.sleeps.lock().unwrap().push(duration);
            let delta = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
            let next = self
                .now_ms
                .fetch_add(delta, std::sync::atomic::Ordering::SeqCst)
                .saturating_add(delta);
            let ts = jiff::Timestamp::from_millisecond(next as i64).unwrap();
            let mut slot = self.pin.borrow_mut();
            *slot = None;
            *slot = Some(crate::utils::time::pin_clock(ts));
        }
    }

    let room = TestRoom::new();
    room.write_middleware(
        "win-2s",
        r#"
        export default function (req, _ctx, next) {
            return limit(next(req), "burst", 1, { per: "2s" });
        }
        "#,
    );
    let machine = room
        .write_config("[throttle]\nwait-timeout = \"5s\"\n[middleware]\nlaunch = [\"win-2s\"]\n");
    room.setup_provider("claude", "default", &machine);

    let start_ms: u64 = 1_770_000_000_000;
    let clock = PinnedGateClock::at(start_ms);

    let crate::harness::throttle::AdmitOutcome::Admitted(seeded) =
        crate::harness::throttle::admit_reservations(
            &[crate::harness::throttle::LaunchReservationSeat {
                seat_id: AgentSessionId::from("seed-burst-1"),
                workspace_id: room.workspace.workspace_id.clone(),
                labels: vec!["burst".to_owned()],
            }],
            &[],
            None,
        )
        .expect("seed reservation")
    else {
        panic!("expected seeded reservation");
    };
    seeded
        .reservations
        .expect("guard")
        .commit()
        .expect("commit seed start");
    assert!(
        launch_reservation_files().is_empty(),
        "seed start committed; no live reservations or agents remain"
    );

    let mut interaction = RecordingInteraction::default();
    let req = room.layout_request(
        machine,
        LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("claude"),
                LaunchKnobs::default(),
            ),
            ..Default::default()
        },
    );
    let prep = super::super::prepare_layout_with_clock(req, &mut interaction, &clock)
        .expect("windowed hold must clear once 2s elapses");
    let Preparation::Prepared(prepared) = prep else {
        panic!("expected Prepared launch after windowed hold cleared");
    };
    assert_eq!(
        clock.elapsed_ms(),
        2_000,
        "must wait exactly until T0 + 2s without any other state change"
    );
    assert_eq!(
        interaction.notices.len(),
        1,
        "notices: {:?}",
        interaction.notices
    );
    assert!(
        interaction.notices[0].contains("limit `burst` reached (1/1 started in 2s)"),
        "hold notice must report windowed count: {:?}",
        interaction.notices
    );
    assert_eq!(
        launch_reservation_files().len(),
        1,
        "admitted launch must hold its live reservation file"
    );
    drop(prepared);
    assert!(
        launch_reservation_files().is_empty(),
        "dropping prepared launch must release reservation"
    );
}

#[test]
fn windowed_stale_over_limit_reroutes_immediately_through_outer_attempt_balancer() {
    let name = concat!(
        module_path!(),
        "::windowed_stale_over_limit_reroutes_immediately_through_outer_attempt_balancer"
    );
    if !run_isolated(name, "RIMZ_TEST_MW_WINDOW_STALE_RETRY", &[]) {
        return;
    }

    let room = TestRoom::new();
    room.write_middleware(
        "win-balancer",
        r#"
        export default function (req, _ctx, next) {
            for (const slot of ["a", "b"]) {
                const res = attempt(() => {
                    const p = next(req);
                    return limit(p, `slot:${slot}`, 1, { per: "1h" });
                });
                if (res.plan) return note(res.plan, `picked=${slot}`);
                if (!res.hold || res.hold.key !== `limit:slot:${slot}/1h`) {
                    throw new Error(`unexpected attempt result: ${JSON.stringify(res)}`);
                }
            }
            hold("all windowed slots busy", { key: "slots:all" });
        }
        "#,
    );
    let machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"win-balancer\"]\n",
    );
    room.setup_provider("claude", "default", &machine);

    let effective = crate::config::effective::load(&machine, &room.repo).unwrap();
    let seat_req = crate::harness::seat::SeatRequest::for_profile("claude");
    let knobs = LaunchKnobs::default();
    let pass_req = super::super::seat_resolver::LayoutPassRequest {
        seat: &seat_req,
        knobs: &knobs,
        scope: crate::config::effective::ProfileScope::Agents,
        prompt: None,
        budget: None,
        lane: None,
        enforce_name_cardinality: false,
        embedded: crate::harness::plan::EmbeddedAdmission::None,
        teams_scene: false,
        one_seat: false,
        single_agent_only: false,
        call: None,
        leader_default_mode: None,
        disallow_team: false,
        cohort_probe: None,
    };
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx = GateContext {
        throttle: &machine.throttle,
        root: &room.repo,
        task: "",
        automation_stamped: false,
        skip_capacity: false,
    };
    let clock = FakeGateClock::now();
    let mut admit_calls = 0usize;
    let mut attempts = 0usize;
    let (picked_note, admitted) = run_attempts_with(
        StartClass::Typed,
        &ctx,
        &mut RecordingInteraction::default(),
        &clock,
        None,
        |_cfg, call| {
            admit_calls += 1;
            let AdmissionCall::ReserveOnly {
                reservations,
                limits,
                exclude_launch,
            } = call
            else {
                panic!("expected ReserveOnly for typed windowed launch");
            };
            if admit_calls == 1 {
                let crate::harness::throttle::AdmitOutcome::Admitted(comp) =
                    crate::harness::throttle::admit_reservations(
                        &[crate::harness::throttle::LaunchReservationSeat {
                            seat_id: AgentSessionId::from("competitor-win-slot-a"),
                            workspace_id: room.workspace.workspace_id.clone(),
                            labels: vec!["slot:a".to_owned()],
                        }],
                        &[crate::harness::throttle::LabelLimit {
                            key: "slot:a".to_owned(),
                            max: 1,
                            per: Some(Duration::from_secs(3_600)),
                        }],
                        None,
                    )
                    .expect("competitor reserves slot:a before victim reaches lock")
                else {
                    panic!("expected competitor admitted");
                };
                comp.reservations
                    .expect("guard")
                    .commit()
                    .expect("commit competitor start");
            }
            crate::harness::throttle::admit_reservations(reservations, limits, exclude_launch)
                .map(AdmissionResult::from)
        },
        |attempt_now, _| {
            attempts += 1;
            let chain = super::super::middleware::load_launch_chain(&machine.middleware)
                .map_err(AttemptError::load)?;
            let facts = super::super::seat_resolver::ResolveFacts::read(
                room.store.runtime_paths(),
                room.store.paths(),
                &room.repo,
                &machine,
                attempt_now,
            );
            let ctx_input = super::super::middleware::build_launch_ctx_input(
                &chain,
                super::super::middleware::LaunchCtxParams {
                    origin: &origin,
                    caller: None,
                    paths: super::super::middleware::LaunchCtxPaths::Settled {
                        checkout: &room.repo,
                        worktree_name: None,
                    },
                    facts: super::super::middleware::LaunchFactScope {
                        runtime: room.store.runtime_paths(),
                        state: room.store.paths(),
                        workspace: &room.workspace,
                        machine: &machine,
                        room_accounts: &facts.room_accounts,
                    },
                    fact_memo: None,
                    now: attempt_now,
                    context_override: None,
                    exclude_launch: None,
                },
            )?;
            let super::super::seat_resolver::LayoutPassOutcome::Ready(mut pass) =
                super::super::seat_resolver::resolve_layout_pass_with_chain(
                    &pass_req,
                    None,
                    &machine,
                    &effective,
                    &facts,
                    &chain,
                    ctx_input.as_ref(),
                )
                .map_err(|err| AttemptError::with_traces(err.error.source, err.traces))?
            else {
                panic!("balancer must not surface hold while slot:b is free");
            };
            let reservations = prepare_cell_reservations(
                &room.workspace.workspace_id,
                pass.layout.agent_cells_mut(),
            );
            let note = pass
                .layout
                .agent_cells()
                .next()
                .unwrap()
                .launch
                .middleware
                .as_ref()
                .unwrap()
                .notes[0]
                .clone();
            Ok(AttemptStep::Ready {
                value: note,
                admission: None,
                reservations,
                limits: std::mem::take(&mut pass.limits),
                exclude_launch: None,
                census: ctx_input
                    .as_ref()
                    .and_then(|input| input.take_label_census()),
                starts: ctx_input
                    .as_ref()
                    .and_then(|input| input.take_launch_starts()),
                headroom_hold: None,
                traces: std::mem::take(&mut pass.traces),
            })
        },
    )
    .expect("stale windowed victim must re-evaluate immediately into slot:b");

    assert_eq!(picked_note, "picked=b");
    assert_eq!(attempts, 2);
    assert_eq!(admit_calls, 2);
    assert_eq!(clock.sleep_count(), 0);
    drop(admitted);
}

#[test]
fn partly_live_team_fill_limits_and_settle_recheck_races() {
    if !run_isolated(
        "launcher::start_gate::tests::partly_live_team_fill_limits_and_settle_recheck_races",
        "RIMZ_TEST_PARTLY_LIVE_FILL_LIMITS",
        &[],
    ) {
        return;
    }
    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/claude_prof.md"),
        "---\ndescription: Claude seat\nmodel: sonnet\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/forge.md"),
        "---\ndescription: Three-seat team\nstages: [Plan, Build, Review]\nroles:\n  - role: planner\n    profile: claude_prof\n    owns: [Plan]\n  - role: coder\n    profile: claude_prof\n    owns: [Build]\n  - role: reviewer\n    profile: claude_prof\n    owns: [Review]\nleader: planner\n---\nForge.\n",
    )
    .unwrap();
    room.write_middleware(
        "fill-limits",
        r#"
        export default function (req, ctx, next) {
            const p = next(req);
            if (req.profile === "forge.planner") {
                return limit(p, "live-planner-cap", 1);
            }
            return limit(p, "claude-fill-cap", 1);
        }
        "#,
    );
    let machine = room.write_config(
        "[throttle]\nwait-timeout = \"2s\"\n[middleware]\nlaunch = [\"fill-limits\"]\n",
    );
    room.setup_provider("claude", "default", &machine);

    let wt_path =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "partial").unwrap();
    std::fs::create_dir_all(&wt_path).unwrap();
    room.trust_dir("claude", "default", &machine, &wt_path);
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt_path.to_string_lossy().into_owned(),
    );
    let seed_seat = |role: &str, ordinal: u32, labels: &[&str]| {
        let mut req = AgentLaunchRequest {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from(format!("launch_{role}")),
            name: AgentLaunchName::Explicit(format!("live-{role}")),
            login: LaunchLogin::Pinned(LoginName::default()),
            launch: LaunchParams {
                team: Some("forge".into()),
                role: Some(role.into()),
                profile: Some("claude".into()),
                launch_ordinal: Some(ordinal),
                lane: Some(lane.clone()),
                labels: labels.iter().map(|s| (*s).to_owned()).collect(),
                ..Default::default()
            },
            prompt: None,
            run_id: None,
        };
        req.launch.channel = Some("partial".into());
        let batch = room
            .store
            .begin_agent_launch_batch(
                &[req],
                AgentLaunchScope {
                    session_name: room.workspace.session_name.clone(),
                    cwd: wt_path.clone(),
                    branch: Some("partial".into()),
                    description: None,
                },
            )
            .unwrap();
        let identity = &batch.identities()[0];
        let sess = format!("sess-{role}");
        room.adopt_launch("claude", identity.launch_id(), &sess, &wt_path);
        (identity.launch_id().clone(), sess)
    };
    let (planner_launch_id, _planner_sess) = seed_seat("planner", 0, &["live-planner-cap"]);

    let make_req = |prompt: Option<&str>| LayoutRequest {
        context: LaunchContext {
            workspace: room.workspace.clone(),
            store: room.store.clone(),
            machine: machine.clone(),
            mux: Some(crate::ids::MuxName::Tmux),
            root: None,
            channel: None,
        },
        launch: LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest::for_profile("forge"),
                LaunchKnobs::default(),
            ),
            prompt: prompt.map(str::to_owned),
            cohort: CohortRequest {
                worktree: Some("partial".into()),
                ..Default::default()
            },
            teams_scene: true,
            ..Default::default()
        },
        cwd: None,
        allow_in_place: false,
        entry: RoomEntry::Live,
        starter: Starter::Human,
        automation: None,
        leader_run: None,
        workflow_scope: Default::default(),
        skip_capacity: false,
        workflow_base: None,
        prior_middleware_hold: None,
    };

    let err_with_prompt = match prepare_layout(
        make_req(Some("ship it")),
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("expected whole-launch limit refusal for 2 missing seats under max=1"),
        Err(err) => err,
    };
    assert!(
        crate::launcher::is_launch_refusal_error(&err_with_prompt),
        "MiddlewareError must stay intact: {err_with_prompt:#}"
    );
    let rendered = crate::utils::distinct_error_messages(&err_with_prompt).join(": ");
    assert!(rendered.contains("2 seats"), "{rendered}");
    assert!(
        rendered.contains("forge#partial keeps its live seats; no prompt was sent"),
        "{rendered}"
    );
    assert!(room.store.list_messages().unwrap().is_empty());

    let err_no_prompt = match prepare_layout(make_req(None), &mut RecordingInteraction::default()) {
        Ok(_) => panic!("expected whole-launch limit refusal without prompt"),
        Err(err) => err,
    };
    let rendered_no_prompt = crate::utils::distinct_error_messages(&err_no_prompt).join(": ");
    assert!(
        rendered_no_prompt.contains("forge#partial keeps its live seats")
            && !rendered_no_prompt.contains("no prompt was sent"),
        "{rendered_no_prompt}"
    );

    let (_coder_launch_id, coder_sess) = seed_seat("coder", 1, &[]);
    let prepared_for_race = prepare_layout(make_req(None), &mut RecordingInteraction::default())
        .expect("1 missing seat must pass even while live planner uses up live-planner-cap=1");
    let Preparation::Prepared(prepared_started_race) = prepared_for_race else {
        panic!("expected prepared fill");
    };

    let (_reviewer_launch_id, reviewer_sess) = seed_seat("reviewer", 2, &[]);
    let started_race_err = match crate::launcher::execute(
        *prepared_started_race,
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("expected settle re-check refusal when another launch started reviewer"),
        Err(err) => err,
    };
    assert!(
        started_race_err
            .to_string()
            .contains("another launch just started these seats; run the launch again"),
        "{started_race_err:#}"
    );

    let mut end_rev = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from(reviewer_sess)),
        crate::agents::LifecycleSignal::Ended,
    );
    end_rev.worktree_path = Some(wt_path.to_string_lossy().into_owned());
    room.store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionEnd",
            observation: &end_rev,
            spawned_subagents: &[],
        })
        .unwrap();

    let prepared_for_ended_race =
        prepare_layout(make_req(None), &mut RecordingInteraction::default())
            .expect("second prepared fill before seat ends");
    let Preparation::Prepared(prepared_ended_race) = prepared_for_ended_race else {
        panic!("expected prepared fill");
    };

    for (sess, launch_id) in [
        (coder_sess, None),
        ("sess-planner".to_owned(), Some(planner_launch_id)),
    ] {
        let mut obs = crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from(sess)),
            crate::agents::LifecycleSignal::Ended,
        );
        obs.launch_id = launch_id;
        obs.worktree_path = Some(wt_path.to_string_lossy().into_owned());
        room.store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: &room.workspace.session_name,
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "SessionEnd",
                observation: &obs,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let ended_race_err = match crate::launcher::execute(
        *prepared_ended_race,
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("expected settle re-check refusal when live seats ended"),
        Err(err) => err,
    };
    assert!(
        ended_race_err
            .to_string()
            .contains("a cohort member ended while this launch was starting; run the launch again"),
        "{ended_race_err:#}"
    );
}

#[test]
fn partly_live_multi_provider_team_fill_checks_account_on_starting_seats_only() {
    if !run_isolated(
        "launcher::start_gate::tests::partly_live_multi_provider_team_fill_checks_account_on_starting_seats_only",
        "RIMZ_TEST_PARTLY_LIVE_FILL_ACCOUNT",
        &[],
    ) {
        return;
    }
    let room = TestRoom::new();
    room.install_tmux_shim();
    let codex_work = room._dir.path().join("codex-work");
    let claude_only = room._dir.path().join("claude-only");
    std::fs::create_dir_all(&codex_work).unwrap();
    std::fs::create_dir_all(&claude_only).unwrap();
    let machine = room.write_config(&format!(
        "[accounts.codex.work]\nhome = {:?}\n\n[accounts.claude.only_claude]\nhome = {:?}\n",
        codex_work.display().to_string(),
        claude_only.display().to_string()
    ));
    room.setup_provider("claude", "default", &machine);
    room.setup_provider("claude", "only_claude", &machine);
    room.setup_provider("codex", "default", &machine);
    room.setup_provider("codex", "work", &machine);

    let wt_path =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "topic").unwrap();
    std::fs::create_dir_all(&wt_path).unwrap();
    room.trust_dir("claude", "default", &machine, &wt_path);
    room.trust_dir("codex", "default", &machine, &wt_path);
    room.trust_dir("codex", "work", &machine, &wt_path);
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt_path.to_string_lossy().into_owned(),
    );
    let seed_peer_seat = |kind: &str, ordinal: u32| {
        let mut req = AgentLaunchRequest {
            kind: AgentKind::new_unchecked(kind),
            agent_id: AgentSessionId::from(format!("launch_{kind}_{ordinal}")),
            name: AgentLaunchName::Explicit(format!("live-{kind}")),
            login: LaunchLogin::Pinned(LoginName::default()),
            launch: LaunchParams {
                team: Some("peer".into()),
                launch_ordinal: Some(ordinal),
                lane: Some(lane.clone()),
                ..Default::default()
            },
            prompt: None,
            run_id: None,
        };
        req.launch.channel = Some("topic".into());
        let batch = room
            .store
            .begin_agent_launch_batch(
                &[req],
                AgentLaunchScope {
                    session_name: room.workspace.session_name.clone(),
                    cwd: wt_path.clone(),
                    branch: Some("topic".into()),
                    description: None,
                },
            )
            .unwrap();
        let identity = &batch.identities()[0];
        room.adopt_launch(
            kind,
            identity.launch_id(),
            &format!("sess-{kind}"),
            &wt_path,
        );
    };
    seed_peer_seat("claude", 0);

    let make_req = |account: Option<&str>, name: Option<&str>| LayoutRequest {
        context: LaunchContext {
            workspace: room.workspace.clone(),
            store: room.store.clone(),
            machine: machine.clone(),
            mux: Some(crate::ids::MuxName::Tmux),
            root: None,
            channel: None,
        },
        launch: LayoutLaunch {
            ask: LayoutAsk::fresh(
                crate::harness::seat::SeatRequest {
                    profile: Some("peer".into()),
                    account: account.map(|a| a.parse().unwrap()),
                    ..Default::default()
                },
                LaunchKnobs::default(),
            ),
            name: name.map(str::to_owned),
            cohort: CohortRequest {
                worktree: Some("topic".into()),
                ..Default::default()
            },
            teams_scene: true,
            ..Default::default()
        },
        cwd: None,
        allow_in_place: false,
        entry: RoomEntry::Live,
        starter: Starter::Human,
        automation: None,
        leader_run: None,
        workflow_scope: Default::default(),
        skip_capacity: false,
        workflow_base: None,
        prior_middleware_hold: None,
    };

    let prepared = prepare_layout(
        make_req(Some("work"), None),
        &mut RecordingInteraction::default(),
    )
    .expect("codex --account must pass when only codex is starting in peer");
    let Preparation::Prepared(prepared) = prepared else {
        panic!("expected prepared fill for peer");
    };
    let crate::launcher::execute::PreparedState::Layout(layout) = &prepared.state else {
        panic!("expected prepared layout for peer fill");
    };
    let kinds: Vec<&str> = layout
        .layout
        .agent_cells()
        .map(|cell| cell.kind.as_str())
        .collect();
    assert_eq!(kinds, vec!["codex"]);
    assert_eq!(
        layout.preflighted_logins,
        vec!["work".parse::<LoginName>().unwrap()],
        "starting codex seat must receive --account work"
    );

    let live_provider_err = match prepare_layout(
        make_req(Some("only_claude"), None),
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("account belonging only to live claude seat must refuse"),
        Err(err) => err,
    };
    assert_eq!(
        live_provider_err.to_string(),
        "unknown codex account `only_claude`; configured: default, work; run `rimz accounts add codex only_claude`"
    );

    let name_err = match prepare_layout(
        make_req(None, Some("custom")),
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("--name on multi-seat team fill must still refuse"),
        Err(err) => err,
    };
    assert!(
        format!("{name_err:#}").contains("--name requires a layout with exactly one agent cell"),
        "{name_err:#}"
    );

    seed_peer_seat("codex", 1);
    let full_err = match prepare_layout(
        make_req(Some("work"), None),
        &mut RecordingInteraction::default(),
    ) {
        Ok(_) => panic!("--account on fully live multi-provider peer must refuse"),
        Err(err) => err,
    };
    assert!(
        format!("{full_err:#}").contains("--account names one provider's account"),
        "{full_err:#}"
    );
}

#[test]
fn plain_fully_live_team_launch_reports_member_ended_when_seat_exits_before_settle() {
    if !run_isolated(
        "launcher::start_gate::tests::plain_fully_live_team_launch_reports_member_ended_when_seat_exits_before_settle",
        "RIMZ_TEST_PLAIN_LIVE_MEMBER_ENDED",
        &[],
    ) {
        return;
    }
    let room = TestRoom::new();
    room.install_tmux_shim();
    std::fs::create_dir_all(room.rimz_home.join("agents")).unwrap();
    std::fs::create_dir_all(room.rimz_home.join("teams")).unwrap();
    std::fs::write(
        room.rimz_home.join("agents/claude_prof.md"),
        "---\ndescription: Claude seat\nmodel: sonnet\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        room.rimz_home.join("teams/forge.md"),
        "---\ndescription: Two-seat team\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: claude_prof\n    owns: [Plan]\n  - role: coder\n    profile: claude_prof\n    owns: [Build]\nleader: planner\n---\nForge.\n",
    )
    .unwrap();
    let machine = room.write_config("");
    room.setup_provider("claude", "default", &machine);

    let wt_path =
        crate::worktree::worktree_path(&room.repo, &machine.agents.worktree, "full").unwrap();
    std::fs::create_dir_all(&wt_path).unwrap();
    room.trust_dir("claude", "default", &machine, &wt_path);
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        wt_path.to_string_lossy().into_owned(),
    );
    let seed_seat = |role: &str, ordinal: u32| {
        let mut req = AgentLaunchRequest {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from(format!("launch_{role}")),
            name: AgentLaunchName::Explicit(format!("live-{role}")),
            login: LaunchLogin::Pinned(LoginName::default()),
            launch: LaunchParams {
                team: Some("forge".into()),
                role: Some(role.into()),
                profile: Some("claude".into()),
                launch_ordinal: Some(ordinal),
                lane: Some(lane.clone()),
                ..Default::default()
            },
            prompt: None,
            run_id: None,
        };
        req.launch.channel = Some("full".into());
        let batch = room
            .store
            .begin_agent_launch_batch(
                &[req],
                AgentLaunchScope {
                    session_name: room.workspace.session_name.clone(),
                    cwd: wt_path.clone(),
                    branch: Some("full".into()),
                    description: None,
                },
            )
            .unwrap();
        let identity = &batch.identities()[0];
        let sess = format!("sess-{role}");
        room.adopt_launch("claude", identity.launch_id(), &sess, &wt_path);
        (identity.launch_id().clone(), sess)
    };
    let (_planner_id, _planner_sess) = seed_seat("planner", 0);
    let (coder_id, coder_sess) = seed_seat("coder", 1);

    let prepared = prepare_layout(
        LayoutRequest {
            context: LaunchContext {
                workspace: room.workspace.clone(),
                store: room.store.clone(),
                machine,
                mux: Some(crate::ids::MuxName::Tmux),
                root: None,
                channel: None,
            },
            launch: LayoutLaunch {
                ask: LayoutAsk::fresh(
                    crate::harness::seat::SeatRequest::for_profile("forge"),
                    LaunchKnobs::default(),
                ),
                cohort: CohortRequest {
                    worktree: Some("full".into()),
                    ..Default::default()
                },
                teams_scene: true,
                ..Default::default()
            },
            cwd: None,
            allow_in_place: false,
            entry: RoomEntry::Live,
            starter: Starter::Human,
            automation: None,
            leader_run: None,
            workflow_scope: Default::default(),
            skip_capacity: false,
            workflow_base: None,
            prior_middleware_hold: None,
        },
        &mut RecordingInteraction::default(),
    )
    .expect("plain human launch onto fully live lane must prepare");
    let Preparation::Prepared(prepared) = prepared else {
        panic!("expected prepared launch");
    };

    let mut obs = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from(coder_sess)),
        crate::agents::LifecycleSignal::Ended,
    );
    obs.launch_id = Some(coder_id);
    obs.worktree_path = Some(wt_path.to_string_lossy().into_owned());
    room.store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: AgentKind::new_unchecked("claude"),
            event_name: "SessionEnd",
            observation: &obs,
            spawned_subagents: &[],
        })
        .unwrap();

    let err = match crate::launcher::execute(*prepared, &mut RecordingInteraction::default()) {
        Ok(_) => panic!("expected settle refusal when member ended before settle"),
        Err(err) => err,
    };
    assert!(
        err.to_string()
            .contains("a cohort member ended while this launch was starting; run the launch again"),
        "{err:#}"
    );
}

#[test]
fn supervised_prepare_discards_generated_worktree_on_launch_blocker_and_keeps_named() {
    let name = concat!(
        module_path!(),
        "::supervised_prepare_discards_generated_worktree_on_launch_blocker_and_keeps_named"
    );
    if !run_isolated(
        name,
        "RIMZ_TEST_SUPERVISED_PREPARE_DISCARDS_BLOCKED_WT",
        &[],
    ) {
        return;
    }

    let room = TestRoom::new();
    let machine = room.write_config("");
    room.setup_provider("qwen", "default", &machine);

    let make_request = |worktree: &str| {
        let mut req = SupervisedRunRequest::new(
            crate::harness::seat::SeatRequest::for_profile("qwen"),
            "check blocker".into(),
            crate::agents::ManagedLaunchState::PendingResolution,
        );
        req.worktree = Some(worktree.to_owned());
        req.passthrough = vec!["--safe-mode".to_owned()];
        req.workflow_step = Some(crate::store::workflow_run::Pin {
            run: crate::ids::WorkflowRunId::new(),
            step: 1,
            attempt: 1,
        });
        req
    };

    let err = prepare_supervised(
        &make_request(""),
        room.supervised_context(Arc::clone(&machine)),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("qwen --safe-mode must fail preflight_launch_blocker");
    assert!(format!("{err:#}").contains("--safe-mode"), "{err:#}");
    assert!(
        crate::worktree::discover_owned(&room.repo)
            .expect("discover owned worktrees")
            .is_empty(),
        "generated-name worktree must be discarded after launch blocker refusal"
    );

    let err = prepare_supervised(
        &make_request("named"),
        room.supervised_context(machine),
        None,
        &mut RecordingInteraction::default(),
    )
    .err()
    .expect("qwen --safe-mode must fail preflight_launch_blocker for named tree");
    assert!(format!("{err:#}").contains("--safe-mode"), "{err:#}");
    let owned = crate::worktree::discover_owned(&room.repo).expect("discover owned worktrees");
    assert_eq!(
        owned.len(),
        1,
        "named worktree must stay on disk: {owned:?}"
    );
    assert_eq!(owned[0].marker.name, "named");
}
