//! End-to-end tmux tests for manual hibernation, hook fencing, wake,
//! close/stop/restart while stopping or hibernating, a lazy kind's raw-send readiness, failed
//! resume recovery, refusals, and memory budget.

#![allow(clippy::print_stdout)]

use super::support::*;
use crate::common::git::{git_missing, init_repo};
use crate::common::{path_with_front, write_path_shim};
use rimz::agents::AgentStatus;
use rimz::store::hibernate::Stage;

struct HibernateFixture {
    env: Env,
    workspace: rimz::ResolvedWorkspace,
    server: TmuxServer,
    control_pane: PaneId,
    agent_pane: PaneId,
    wrapper_pid: u32,
    agent_bin: PathBuf,
    provider_pid_file: PathBuf,
    starts_log: PathBuf,
    refuse_file: PathBuf,
    skip_start_hook_file: PathBuf,
    inbox_log: PathBuf,
    early_input_log: PathBuf,
    worktree: PathBuf,
    session_id: String,
    handle: String,
    _client: Option<AttachedTmuxClient>,
}

impl HibernateFixture {
    fn rimz(&self) -> Command {
        let mut cmd = self.env.rimz();
        cmd.env("PATH", path_with_front(&self.agent_bin));
        cmd
    }

    fn hibernate(&self) {
        self.rimz()
            .args(["--mux", "tmux", "agents", "hibernate", &self.handle])
            .assert_success_within_timeout("hibernate");
        wait_until("the rest screen", || {
            self.screen().contains("otter is hibernating")
        });
    }

    fn type_bytes(&self, bytes: &[u8]) {
        let hex: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut args = vec!["send-keys", "-t", self.agent_pane.raw(), "-H"];
        args.extend(hex.iter().map(String::as_str));
        self.server.tmux(&args);
    }

    fn screen(&self) -> String {
        self.server
            .stdout(&["capture-pane", "-p", "-t", self.agent_pane.raw()])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn wake_error(&self) -> Option<String> {
        rimz::store::hibernate::read(self.env.store().paths())
            .into_iter()
            .find(|entry| {
                entry.agent_id.as_str() == self.session_id
                    && entry.pane_id == self.agent_pane
                    && entry.stage() == Stage::Hibernating
                    && entry.wrapper_pid == Some(self.wrapper_pid)
            })?
            .wake_error
    }

    fn restart(&self) -> std::process::Output {
        self.rimz()
            .args(["--mux", "tmux", "agents", "restart", &self.handle])
            .bounded_output()
            .expect("agents restart")
    }

    fn assert_restarted_in_place(&self, starts: usize) {
        self.env.drain_hooks();
        assert_eq!(start_count(&self.starts_log), starts);
        assert_eq!(
            rimz::proc::process_liveness(provider_pid(&self.provider_pid_file), None),
            rimz::proc::ProcessLiveness::Live
        );
        assert!(rimz::store::hibernate::read(self.env.store().paths()).is_empty());
        let rows = self
            .env
            .store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let live: Vec<_> = rows
            .iter()
            .filter(|row| !row.session_over())
            .map(|row| {
                (
                    row.agent_id.as_str(),
                    row.pane.as_ref().map(|pane| pane.pane_id.clone()),
                )
            })
            .collect();
        assert_eq!(
            live,
            [(self.session_id.as_str(), Some(self.agent_pane.clone()))]
        );
        let panes = self.server.stdout(&[
            "list-panes",
            "-s",
            "-t",
            &self.workspace.session_name,
            "-F",
            "#{pane_id}",
        ]);
        assert_eq!(
            panes.lines().collect::<Vec<_>>(),
            [self.control_pane.raw(), self.agent_pane.raw()]
        );
    }

    fn refusals(&self) -> u32 {
        rimz::store::hibernate::read(self.env.store().paths())
            .iter()
            .find(|entry| entry.agent_id.as_str() == self.session_id)
            .and_then(|entry| entry.wake_retry)
            .map_or(0, |retry| retry.refusals)
    }

    fn recoveries(&self) -> Vec<u32> {
        rimz::harness::assist_log::recent(&self.env.rimz_home().join("logs"), None)
            .into_iter()
            .filter_map(|record| match record.assist {
                rimz::harness::assist_log::Assist::WakeRecovery {
                    agent_id, refusals, ..
                } if agent_id.as_str() == self.session_id => Some(refusals),
                _ => None,
            })
            .collect()
    }

    fn focus(&self, pane: &PaneId) {
        self.server.tmux(&["select-pane", "-t", pane.raw()]);
    }

    fn assert_recovered_once(&self, refusals: u32) {
        wait_until("the recovery assist", || !self.recoveries().is_empty());
        thread::sleep(Duration::from_secs(6));
        assert_eq!(self.recoveries(), [refusals]);
        assert!(rimz::store::hibernate::read(self.env.store().paths()).is_empty());
    }

    fn assert_stays_asleep(&self, what: &str) {
        let before = start_count(&self.starts_log);
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(
            start_count(&self.starts_log),
            before,
            "{what} woke the agent"
        );
        assert!(
            rimz::store::hibernate::read(self.env.store().paths())
                .iter()
                .any(|entry| entry.agent_id.as_str() == self.session_id
                    && entry.stage() == Stage::Hibernating),
            "{what} withdrew the entry"
        );
    }

    fn key_wakes_for_good(&self) {
        let before = start_count(&self.starts_log);
        self.type_bytes(b"x");
        wait_until("the provider to resume", || {
            start_count(&self.starts_log) > before
                && rimz::store::hibernate::read(self.env.store().paths()).is_empty()
                && self
                    .server
                    .display(self.agent_pane.raw(), "#{alternate_on}")
                    == "0"
        });
        let provider = provider_pid(&self.provider_pid_file);
        thread::sleep(Duration::from_millis(500));
        assert_ne!(
            rimz::proc::process_liveness(provider, None),
            rimz::proc::ProcessLiveness::Dead
        );
    }

    fn queue_message(&self) -> rimz::ids::MessageId {
        let message = rimz::store::message::MessageRecord::new_for_card(
            self.workspace.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            self.session_id.clone().into(),
            Some("otter".to_owned()),
            "hello after wake".to_owned(),
            rimz::store::message::DeliveryGate::Done,
        );
        self.env
            .store()
            .queue_message(&message, &self.workspace.session_name)
            .unwrap();
        message.message_id
    }
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[derive(Default)]
struct ShimOptions {
    kind: Option<&'static str>,
    extra_args: Vec<String>,
    wrapper_env: Vec<(&'static str, String)>,
    ignore_sigterm: bool,
    fire_end_hook_on_term: bool,
    complete_turn: bool,
    busy_after_start: bool,
    resume_start_delay_ms: u64,
    read_inbox: bool,
    banner: Option<&'static str>,
    start_provisional: bool,
    own_binary: bool,
    retried: bool,
    restarts_itself: bool,
    new_session_when_fresh: bool,
    loses_its_worktree_when_stopped: bool,
}

const REFUSAL: &str = "This session is in Code Mode, which isn't available right now: \
                       couldn't read your organization's settings or policy";

const RETRY_GAP_MS: &str = "1500";

fn spawn_hibernate_fixture(opts: ShimOptions) -> Option<HibernateFixture> {
    if which::which("tmux").is_err() || git_missing() {
        return None;
    }
    let kind_name = opts.kind.unwrap_or("claude");
    let hook_source = if kind_name == "codex" {
        "codex"
    } else {
        "claude"
    };
    let version = if kind_name == "codex" {
        "codex 0.163.0"
    } else {
        "claude 2.0.0"
    };
    let native_resume = match kind_name {
        "pi" => "printf '%s ' \"$@\" | grep -q -- '--session'",
        "codex" => "[ \"${1:-}\" = resume ]",
        _ => "printf '%s ' \"$@\" | grep -q -- '--resume'",
    };
    let resumed = if opts.new_session_when_fresh {
        "[ -n \"$again\" ]"
    } else {
        native_resume
    };
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n\n[agents.hibernate]\nenabled = true\n",
    )
    .unwrap();
    env.rimz()
        .args(["worktree", "new", "hibernate-lane"])
        .assert_success_within_timeout("create hibernate worktree");
    let worktree = env.home_root.join("project-worktrees/hibernate-lane");
    env.install_agent_hooks(kind_name);
    if kind_name == "codex" {
        crate::common::trust_codex_hooks(&env);
    }
    let workspace = env.resolve_workspace(&env.project_root);
    let session_id = "native-hibernate-sess-1".to_owned();
    let transcript = env.home_root.join("hibernate-transcript.jsonl");
    std::fs::write(&transcript, "{\"type\":\"assistant\",\"text\":\"ok\"}\n").unwrap();
    let provider_pid_file = env.home_root.join("provider.pid");
    let starts_log = env.home_root.join("provider-starts.log");
    let refuse_file = env.home_root.join("refuse");
    let skip_start_hook_file = env.home_root.join("skip-start-hook");
    let skipped_start_hook = env.home_root.join("skipped-start-hook");
    let inbox_log = env.home_root.join("provider-inbox.log");
    let early_input_log = env.home_root.join("provider-early-input.log");
    let ready = env.home_root.join("provider-ready");

    let agent_bin = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&agent_bin).unwrap();
    let shim = agent_bin.join(kind_name);
    let rimz_bin = env.rimz_bin();
    let start_hook_cmd = if kind_name == "pi" {
        format!(
            "printf '{{\"hook_event_name\":\"session_start\",\"session_id\":\"{session_id}\",\"cwd\":\"{}\"}}' \
             | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source pi >/dev/null 2>&1 || true\n",
            worktree.display(),
            rimz_bin.display(),
        )
    } else if kind_name == "codex" {
        // Codex reports no start: a launch registers on its first prompt, and a resume reports
        // nothing until one.
        String::new()
    } else {
        format!(
            "printf '{{\"hook_event_name\":\"SessionStart\",\"session_id\":\"{session_id}\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
             | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n",
            transcript.display(),
            worktree.display(),
            rimz_bin.display(),
        )
    };
    let complete_turn_cmd = if opts.complete_turn {
        if kind_name == "pi" {
            format!(
                "if ! {resumed}; then\n\
                   printf '{{\"hook_event_name\":\"before_agent_start\",\"session_id\":\"{session_id}\",\"prompt\":\"work\",\"cwd\":\"{}\"}}' \
                   | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source pi >/dev/null 2>&1 || true\n\
                   printf '{{\"hook_event_name\":\"agent_settled\",\"session_id\":\"{session_id}\",\"stop_reason\":\"stop\",\"cwd\":\"{}\"}}' \
                   | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source pi >/dev/null 2>&1 || true\n\
                 fi\n",
                worktree.display(),
                rimz_bin.display(),
                worktree.display(),
                rimz_bin.display(),
            )
        } else {
            format!(
                "if ! {resumed}; then\n\
                   printf '{{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"{session_id}\",\"prompt\":\"work\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
                   | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n\
                   printf '{{\"hook_event_name\":\"Stop\",\"session_id\":\"{session_id}\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
                   | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n\
                 fi\n",
                transcript.display(),
                worktree.display(),
                rimz_bin.display(),
                transcript.display(),
                worktree.display(),
                rimz_bin.display(),
            )
        }
    } else if opts.busy_after_start {
        format!(
            "if ! {resumed}; then\n\
               printf '{{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"{session_id}\",\"prompt\":\"work\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
               | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n\
             fi\n",
            transcript.display(),
            worktree.display(),
            rimz_bin.display(),
        )
    } else {
        String::new()
    };
    let term_trap = if opts.ignore_sigterm {
        "trap '' TERM\n".to_owned()
    } else if opts.fire_end_hook_on_term {
        format!(
            "on_term() {{\n\
               printf '{{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"{session_id}\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
               | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n\
               exit 0\n\
             }}\n\
             trap on_term TERM\n",
            transcript.display(),
            worktree.display(),
            rimz_bin.display(),
        )
    } else if opts.loses_its_worktree_when_stopped {
        format!(
            "trap 'mv \"{}\" \"{}\"; exit 0' TERM\n",
            worktree.display(),
            env.home_root.join("moved-worktree").display(),
        )
    } else {
        String::new()
    };
    let resume_delay_cmd = if opts.resume_start_delay_ms > 0 {
        let secs = format!("{:.3}", opts.resume_start_delay_ms as f64 / 1000.0);
        format!(
            "if {resumed}; then\n\
               if IFS= read -r -N 1 -t {secs} early_ch; then\n\
                 printf '%s' \"$early_ch\" >> \"{}\"\n\
                 sleep {secs}\n\
               fi\n\
             fi\n",
            early_input_log.display(),
        )
    } else {
        String::new()
    };
    let self_restart_cmd = if opts.restarts_itself {
        format!(
            "if ! {resumed}; then \"{}\" --mux tmux agents restart @otter >\"{}\" 2>&1; fi\n",
            rimz_bin.display(),
            env.home_root.join("self-restart.log").display(),
        )
    } else {
        String::new()
    };
    let main_loop = if opts.read_inbox {
        format!(
            "while IFS= read -r line; do\n\
               clean=$(printf '%s' \"$line\" | tr -d '\\r')\n\
               [ -z \"$clean\" ] && continue\n\
               printf '{{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"{session_id}\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
               | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n\
               printf '{{\"hook_event_name\":\"Stop\",\"session_id\":\"{session_id}\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}' \
               | RIMZ_AGENT_PID=$$ \"{}\" hooks feed --source {hook_source} >/dev/null 2>&1 || true\n\
               printf '%s\\n' \"$clean\" >> \"{}\"\n\
             done\n",
            transcript.display(),
            worktree.display(),
            rimz_bin.display(),
            transcript.display(),
            worktree.display(),
            rimz_bin.display(),
            inbox_log.display(),
        )
    } else {
        "while true; do sleep 60 & wait $!; done\n".to_owned()
    };
    let banner_cmd = opts.banner.map_or_else(String::new, |line| {
        format!("if ! {resumed}; then printf '%s\\n' '{line}'; fi\n")
    });
    let script = format!(
        "#!/bin/bash\n\
         case \"${{1:-}}\" in\n\
           --version) printf '{version}\\n'; exit 0;;\n\
           app-server) exit 0;;\n\
           auth|login) exit 1;;\n\
         esac\n\
         printf 'START|%s\\n' \"$(printf '%s ' \"$@\" | tr '\\n' ' ')\" >> \"{}\"\n\
         if [ -f \"{}\" ]; then\n\
           cat \"{}\" >&2\n\
           exit 1\n\
         fi\n\
         printf '%s' \"$$\" > \"{}\"\n\
         {term_trap}\
         {banner_cmd}\
         {resume_delay_cmd}\
         if [ -f \"{}\" ]; then\n\
           printf skipped > \"{}\"\n\
           while IFS= read -r -N 1 -t 5 early_ch; do\n\
             printf '%s' \"$early_ch\" >> \"{}\"\n\
           done\n\
           while true; do sleep 60 & wait $!; done\n\
         fi\n\
         {start_hook_cmd}\
         {complete_turn_cmd}\
         printf ready > \"{}\"\n\
         {self_restart_cmd}\
         {main_loop}",
        starts_log.display(),
        refuse_file.display(),
        refuse_file.display(),
        provider_pid_file.display(),
        skip_start_hook_file.display(),
        skipped_start_hook.display(),
        early_input_log.display(),
        ready.display(),
    );
    let script = if opts.new_session_when_fresh {
        script.replace(&session_id, "'\"$sid\"'").replacen(
            "#!/bin/bash\n",
            &format!(
                "#!/bin/bash\n\
                     sid={session_id}\n\
                     again=\n\
                     if [ -s \"{}\" ]; then\n\
                       again=1\n\
                       {native_resume} || sid=fresh-sess\n\
                     fi\n",
                starts_log.display()
            ),
            1,
        )
    } else {
        script
    };
    std::fs::write(&shim, script).unwrap();
    chmod_executable(&shim);

    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let client = if opts.retried {
        env.rimz()
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "3000")
            .args(["--mux", "tmux", "start", "--no-attach"])
            .assert_success_within_timeout("start a room with a real producer");
        Some(AttachedTmuxClient::attach(
            &server.socket,
            &workspace.session_name,
            200,
            50,
        ))
    } else {
        server
            .backend
            .ensure_session(&session_opts(
                &workspace.session_name,
                workspace.workspace_id.clone(),
                &workspace.project_root,
                &workspace.worktree_root,
                Some((160, 40)),
            ))
            .expect("ensure tmux room");
        None
    };
    let control_pane = PaneId::from_parts(
        MuxName::Tmux,
        server.display(&workspace.session_name, "#{pane_id}"),
    );

    let path_str = path_with_front(&agent_bin).to_string_lossy().into_owned();
    for (key, value) in [
        ("RIMZ_HOME", env.rimz_home().display().to_string()),
        ("XDG_STATE_HOME", env.state_root().display().to_string()),
        ("XDG_RUNTIME_DIR", env.runtime_root.display().to_string()),
        ("XDG_CONFIG_HOME", env.config_root().display().to_string()),
        ("HOME", env.home_root.display().to_string()),
        ("PATH", path_str.clone()),
        ("RIMZ_BIN", env.rimz_bin().display().to_string()),
    ] {
        server.tmux(&[
            "set-environment",
            "-t",
            &workspace.session_name,
            key,
            &value,
        ]);
    }
    let trust_cfg = toml::to_string(&serde_json::json!({
        "agents": [{
            "name": kind_name,
            "env": { "PATH": path_str },
        }],
    }))
    .unwrap();
    env.write_config(&env.project_root, &trust_cfg);
    env.rimz()
        .args(["trust", "grant"])
        .assert_success_within_timeout("trust hibernate fixture PATH");

    let request = rimz::harness::launch::ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: Some(rimz::config::Isolation::Host),
        kind: AgentKind::new_unchecked(kind_name),
        action: rimz::harness::launch::ExecAction::Launch {
            prompt: None,
            extra_args: opts.extra_args,
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        allowed_tools: None,
        tools: None,
        provider_account: rimz::harness::launch::ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: Some(worktree.clone()),
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: rimz::harness::launch::ExecIdentity {
            name: Some("otter".into()),
            name_explicit: true,
            launch_id: Some("launch_hibernate_1".into()),
            ..Default::default()
        },
        rimz_capabilities: None,
    };
    let exec = rimz::harness::launch::exec_argv(&env.rimz_bin(), &env.runtime_paths(), &request)
        .expect("exec argv");
    let mut command = vec![
        "/usr/bin/env".to_owned(),
        format!("RIMZ_HOME={}", env.rimz_home().display()),
        format!("XDG_STATE_HOME={}", env.state_root().display()),
        format!("XDG_RUNTIME_DIR={}", env.runtime_root.display()),
        format!("XDG_CONFIG_HOME={}", env.config_root().display()),
        format!("HOME={}", env.home_root.display()),
        format!("PATH={}", path_with_front(&agent_bin).to_string_lossy()),
        format!("RIMZ_BIN={}", env.rimz_bin().display()),
    ];
    if opts.retried {
        command.push(format!("RIMZ_TEST_WAKE_RETRY_GAP_MS={RETRY_GAP_MS}"));
    }
    for (key, value) in opts.wrapper_env {
        command.push(format!("{key}={value}"));
    }
    let wrapper_bin = if opts.own_binary {
        let own = env.home_root.join("installed/rimz");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        install_binary(&env.rimz_bin(), &own);
        own
    } else {
        env.rimz_bin()
    };
    command.push(wrapper_bin.to_string_lossy().into_owned());
    command.extend(exec.into_iter().skip(1));

    // Arm the shim's existing skip-start-hook switch before spawn so start #1 stays provisional.
    if opts.start_provisional {
        std::fs::write(&skip_start_hook_file, "1").unwrap();
    }

    // Open in an unfocused split beside control_pane so control_pane remains focused.
    let agent_pane = server
        .backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: workspace.session_name.clone(),
                pane_id: control_pane.clone(),
            },
            cwd: Some(worktree.display().to_string()),
            command: Some(command),
            title: Some(kind_name.into()),
            close_on_exit: false,
            env: Default::default(),
            placement: SplitPlacement::Rejoin(rimz::mux::SplitDirection::Right),
            focus: false,
        })
        .expect("split agent pane")
        .expect("new pane id");

    let store = env.store();
    if opts.start_provisional {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !skipped_start_hook.exists() {
            assert!(
                Instant::now() < deadline,
                "provisional stub provider did not reach skipped-start-hook hold: {}",
                server.stdout(&["capture-pane", "-p", "-t", agent_pane.raw()])
            );
            thread::sleep(Duration::from_millis(25));
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snap = store.snapshot_cached().unwrap();
            if snap
                .agents
                .iter()
                .any(|a| a.agent_id.as_str() == "launch_hibernate_1" && a.launch_bound)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "provisional launch row never bound: {:?}",
                snap.agents
            );
            thread::sleep(Duration::from_millis(25));
        }
    } else {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "stub provider did not start: {}",
                server.stdout(&["capture-pane", "-p", "-t", agent_pane.raw()])
            );
            thread::sleep(Duration::from_millis(25));
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            env.drain_hooks();
            let snap = store.snapshot_cached().unwrap();
            if let Some(row) = snap
                .agents
                .iter()
                .find(|a| a.agent_id.as_str() == session_id)
            {
                let ready_state = if opts.complete_turn {
                    row.turn_ended_at.is_some() && row.status == AgentStatus::Success
                } else if opts.busy_after_start {
                    row.status == AgentStatus::Running
                } else {
                    true
                };
                if ready_state {
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "session {session_id} never reached expected state"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    let pane_pid: u32 = server
        .display(agent_pane.raw(), "#{pane_pid}")
        .parse()
        .expect("pane pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    let wrapper_pid = loop {
        let mut stack = vec![pane_pid];
        let mut found = None;
        while let Some(pid) = stack.pop() {
            if rimz::proc::argv(pid).is_some_and(|argv| argv.iter().any(|arg| arg == "--supervise"))
            {
                found = Some(pid);
                break;
            }
            stack.extend(rimz::proc::children(pid));
        }
        if let Some(pid) = found {
            break pid;
        }
        assert!(Instant::now() < deadline, "wrapper never entered supervise");
        thread::sleep(Duration::from_millis(25));
    };

    Some(HibernateFixture {
        env,
        workspace,
        server,
        control_pane,
        agent_pane,
        wrapper_pid,
        agent_bin,
        provider_pid_file,
        starts_log,
        refuse_file,
        skip_start_hook_file,
        inbox_log,
        early_input_log,
        worktree,
        session_id,
        handle: "@otter".into(),
        _client: client,
    })
}

fn install_binary(from: &Path, to: &Path) {
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).unwrap();
    }
}

fn provider_pid(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .expect("provider pid file")
        .trim()
        .parse()
        .expect("numeric provider pid")
}

fn start_count(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

#[test]
fn manual_hibernate_stops_provider_keeps_wrapper_and_resumes_on_wake() {
    for ignore_sigterm in [false, true] {
        let Some(fx) = spawn_hibernate_fixture(ShimOptions {
            ignore_sigterm,
            complete_turn: true,
            ..Default::default()
        }) else {
            return;
        };
        let initial_provider = provider_pid(&fx.provider_pid_file);
        assert_eq!(
            rimz::proc::process_liveness(initial_provider, None),
            rimz::proc::ProcessLiveness::Live
        );

        let out = fx
            .rimz()
            .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
            .bounded_output()
            .expect("manual hibernate");
        assert!(
            out.status.success(),
            "manual hibernate failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.to_ascii_lowercase().contains("hibernated"),
            "command must report hibernated: {stdout}"
        );

        assert_eq!(
            rimz::proc::process_liveness(initial_provider, None),
            rimz::proc::ProcessLiveness::Dead,
            "provider must be gone after hibernation (ignore_sigterm={ignore_sigterm})"
        );
        assert_eq!(
            rimz::proc::process_liveness(fx.wrapper_pid, None),
            rimz::proc::ProcessLiveness::Live,
            "wrapper must remain alive at the same PID while holding the hibernating pane"
        );
        assert!(
            list_session_panes(&fx.server, &fx.workspace.session_name)
                .iter()
                .any(|p| p.pane_id == fx.agent_pane),
            "hibernating pane must stay open"
        );

        let store = fx.env.store();
        let entries = rimz::store::hibernate::read(store.paths());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].stage(), Stage::Hibernating);
        assert_eq!(entries[0].wrapper_pid, Some(fx.wrapper_pid));

        let row = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|a| a.agent_id.as_str() == fx.session_id)
            .unwrap();
        assert_eq!(row.ended_at, None, "hibernating row must stay unended");
        assert_eq!(
            row.status,
            AgentStatus::Success,
            "hibernating row must keep its last resting status"
        );
        assert_eq!(row.name.as_deref(), Some("otter"));

        let show = fx
            .env
            .rimz()
            .args(["--mux", "tmux", "agents", "show", &fx.handle])
            .bounded_output()
            .expect("agents show while hibernating");
        assert!(
            show.status.success(),
            "agents show failed: {}",
            String::from_utf8_lossy(&show.stderr)
        );
        let show_text = String::from_utf8_lossy(&show.stdout);
        assert!(
            show_text.contains("hibernating since"),
            "agents show must report hibernating state: {show_text}"
        );

        let show_json_out = fx
            .rimz()
            .args(["--mux", "tmux", "agents", "show", &fx.handle, "--json"])
            .bounded_output()
            .expect("agents show --json while hibernating");
        assert!(
            show_json_out.status.success(),
            "agents show --json failed: {}",
            String::from_utf8_lossy(&show_json_out.stderr)
        );
        let show_json: serde_json::Value = serde_json::from_slice(&show_json_out.stdout).unwrap();
        assert!(
            show_json["agent"]["hibernation"]["since"].is_string(),
            "show --json must carry agent.hibernation.since: {show_json}"
        );

        // Publish a live pane frame from the real tmux panes so `agents list` binds the
        // hibernating pane just as the running sidebar host does.
        let frame = rimz::sidebar::frame::assemble_frame(
            list_session_panes(&fx.server, &fx.workspace.session_name),
            rimz::utils::time::unix_now_ms(),
            &fx.workspace.session_name,
        );
        let frame_path = store.runtime_paths().pane_frame_path();
        std::fs::create_dir_all(frame_path.parent().unwrap()).unwrap();
        std::fs::write(&frame_path, serde_json::to_vec(&frame).unwrap()).unwrap();

        let list = fx
            .rimz()
            .args(["--mux", "tmux", "agents", "list", "--all", "--json"])
            .bounded_output()
            .expect("agents list --json while hibernating");
        assert!(
            list.status.success(),
            "agents list --json failed: {}",
            String::from_utf8_lossy(&list.stderr)
        );
        let list_json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
        let card = list_json["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == fx.session_id)
            .expect("hibernating agent in list --json");
        assert!(
            card["hibernation"]["since"].is_string(),
            "list --json must carry hibernation.since: {card}"
        );

        // Wake via synchronous wake_pane and verify exact-ID Resume at the same wrapper PID.
        let before_starts = start_count(&fx.starts_log);
        let woken = rimz::harness::hibernate::wake_pane(
            &store,
            &fx.agent_pane,
            rimz::harness::hibernate::WakeCause::Command,
        )
        .unwrap();
        assert_eq!(
            woken,
            rimz::harness::hibernate::Woken::Resuming {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: fx.session_id.clone().into(),
            }
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        while start_count(&fx.starts_log) <= before_starts {
            assert!(
                Instant::now() < deadline,
                "hibernating wrapper did not resume provider after wake: {}",
                fx.server
                    .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()])
            );
            thread::sleep(Duration::from_millis(25));
        }
        let log = std::fs::read_to_string(&fx.starts_log).unwrap();
        let last_args = log.lines().last().unwrap();
        assert!(
            last_args.contains("--resume") && last_args.contains(&fx.session_id),
            "wake must resume by exact session ID: {last_args}"
        );
        assert_eq!(
            rimz::proc::process_liveness(fx.wrapper_pid, None),
            rimz::proc::ProcessLiveness::Live,
            "wake must replace the wrapper image at the same PID"
        );
        assert!(rimz::store::hibernate::read(store.paths()).is_empty());
    }
}

#[test]
fn hibernate_fences_provider_session_end_hook_and_preserves_session_state() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        fire_end_hook_on_term: true,
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.model_id = Some("fence-sentinel-model".to_owned());
    rimz::store::agent_context::merge_observed(
        store.runtime_paths(),
        "claude",
        &fx.session_id,
        context,
    )
    .unwrap();
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate with SessionEnd hook on SIGTERM");

    fx.env.drain_hooks();
    let row = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|a| a.agent_id.as_str() == fx.session_id)
        .unwrap();
    assert_eq!(
        row.ended_at, None,
        "provider SessionEnd hook during hibernation must be fenced"
    );
    assert_eq!(
        rimz::store::agent_context::read_one(store.runtime_paths(), "claude", &fx.session_id)
            .and_then(|record| record.context.model_id),
        Some("fence-sentinel-model".to_owned()),
        "a fenced SessionEnd must leave the context sidecar"
    );
    assert!(fx.worktree.is_dir(), "worktree must not be cleaned up");
    assert!(
        list_session_panes(&fx.server, &fx.workspace.session_name)
            .iter()
            .any(|p| p.pane_id == fx.agent_pane),
        "pane must stay open"
    );
    let entries = rimz::store::hibernate::read(store.paths());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stage(), Stage::Hibernating);
}

#[test]
fn stop_pane_close_and_restart_while_hibernating_start_no_provider() {
    // 1. `rimz agents stop` while hibernating.
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate before stop");
    let before = start_count(&fx.starts_log);
    fx.env
        .rimz()
        .args(["--mux", "tmux", "agents", "stop", &fx.handle])
        .assert_success_within_timeout("agents stop while hibernating");
    assert_eq!(
        start_count(&fx.starts_log),
        before,
        "agents stop while hibernating must not start a provider"
    );
    let store = fx.env.store();
    assert!(rimz::store::hibernate::read(store.paths()).is_empty());
    let row = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|a| a.agent_id.as_str() == fx.session_id)
        .unwrap();
    assert!(row.ended_at.is_some(), "stop must record normal end");

    // 2. Direct pane close in tmux while hibernating.
    let Some(fx2) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    fx2.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx2.handle])
        .assert_success_within_timeout("hibernate before pane close");
    let before2 = start_count(&fx2.starts_log);
    fx2.server
        .backend
        .close_pane(&fx2.workspace.session_name, &fx2.agent_pane)
        .unwrap();
    let store2 = fx2.env.store();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ended = store2
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|a| a.agent_id.as_str() == fx2.session_id)
            .is_some_and(|a| a.ended_at.is_some());
        if ended && rimz::store::hibernate::read(store2.paths()).is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane close while hibernating did not record normal end and withdraw entry"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        start_count(&fx2.starts_log),
        before2,
        "closing hibernating pane must not start a provider"
    );

    // 3. `rimz agents restart` while hibernating starts one provider, in the same pane.
    let Some(fx3) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    fx3.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx3.handle])
        .assert_success_within_timeout("hibernate before restart");
    let before3 = start_count(&fx3.starts_log);
    fx3.rimz()
        .args(["--mux", "tmux", "agents", "restart", &fx3.handle])
        .assert_success_within_timeout("agents restart while hibernating");
    let deadline = Instant::now() + Duration::from_secs(10);
    while start_count(&fx3.starts_log) <= before3 {
        assert!(
            Instant::now() < deadline,
            "provider never started after restart"
        );
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_millis(300));
    let log3 = std::fs::read_to_string(&fx3.starts_log).unwrap_or_default();
    let new_starts: Vec<&str> = log3.lines().skip(before3).collect();
    assert_eq!(
        new_starts.len(),
        1,
        "restart while hibernating must start one provider: {new_starts:?}"
    );
    fx3.assert_restarted_in_place(before3 + 1);
}

#[test]
fn a_restart_keeps_its_pane_and_a_refused_one_leaves_the_agent_asleep_in_it() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        fire_end_hook_on_term: true,
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();
    let first = provider_pid(&fx.provider_pid_file);
    let restarted = fx.restart();
    assert!(restarted.status.success(), "{restarted:?}");
    let receipt = String::from_utf8_lossy(&restarted.stdout).into_owned();
    assert_eq!(
        receipt.trim(),
        format!(
            "restarted @otter#hibernate-lane (resumed session {})",
            fx.session_id
        )
    );
    fx.assert_restarted_in_place(2);
    assert_ne!(provider_pid(&fx.provider_pid_file), first);

    let message = fx.queue_message();
    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();
    for attempt in 1..=2 {
        let refused = fx.restart();
        assert!(!refused.status.success(), "{refused:?}");
        let words = String::from_utf8_lossy(&refused.stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            words.contains(&format!("Claude refused: \"{REFUSAL}\""))
                && words.contains(&format!(
                    "@otter#hibernate-lane is asleep in its pane {}",
                    fx.agent_pane
                ))
                && words.contains("RimZ tries again in"),
            "{words}"
        );
        assert_eq!(start_count(&fx.starts_log), 2 + attempt);
        assert_eq!(fx.refusals() as usize, attempt);
        assert!(fx.wake_error().is_some(), "asleep under its own wrapper");
        wait_until("the words on the pane", || fx.screen().contains(REFUSAL));
        assert!(
            store
                .list_pending_messages()
                .unwrap()
                .iter()
                .any(|pending| pending.message_id == message)
        );
    }
    fx.assert_stays_asleep("a refused restart");

    std::fs::remove_file(&fx.refuse_file).unwrap();
    let recovered = fx.restart();
    assert!(recovered.status.success(), "{recovered:?}");
    fx.assert_restarted_in_place(5);

    let log = std::fs::read_to_string(store.paths().audit_path("hibernate.log.jsonl")).unwrap();
    let wakes: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|record: &serde_json::Value| record["event"] == "wake")
        .collect();
    assert_eq!(wakes.len(), 4, "{log}");
    assert!(
        wakes.iter().all(|wake| wake["trigger"] == "restart"),
        "{log}"
    );
}

#[test]
fn an_agent_whose_conversation_is_gone_comes_back_fresh_in_its_pane() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        fire_end_hook_on_term: true,
        ..Default::default()
    }) else {
        return;
    };
    std::fs::remove_file(fx.env.home_root.join("hibernate-transcript.jsonl")).unwrap();
    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();
    let refused = fx.restart();
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(fx.refusals(), 1);
    assert!(fx.wake_error().is_some(), "asleep under its own wrapper");

    std::fs::remove_file(&fx.refuse_file).unwrap();
    fx.key_wakes_for_good();
    fx.assert_restarted_in_place(3);
    let restarted = fx.restart();
    assert!(restarted.status.success(), "{restarted:?}");
    assert_eq!(
        String::from_utf8_lossy(&restarted.stdout).trim(),
        "restarted @otter#hibernate-lane fresh — no recorded conversation"
    );
    fx.assert_restarted_in_place(4);
    assert!(
        fx.screen()
            .contains("otter starts a fresh session: no recorded conversation"),
        "{}",
        fx.screen()
    );
    let starts = std::fs::read_to_string(&fx.starts_log).unwrap();
    assert!(
        starts
            .lines()
            .skip(1)
            .all(|args| !args.contains("--resume")),
        "{starts}"
    );
}

#[test]
fn an_agent_that_restarts_itself_comes_back_in_its_pane() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        fire_end_hook_on_term: true,
        restarts_itself: true,
        ..Default::default()
    }) else {
        return;
    };
    wait_until("the restarted provider", || {
        start_count(&fx.starts_log) == 2
            && rimz::store::hibernate::read(fx.env.store().paths()).is_empty()
    });
    thread::sleep(Duration::from_millis(500));
    fx.assert_restarted_in_place(2);
}

#[test]
fn a_kind_that_reports_no_start_is_restarted_after_ten_seconds_running() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        kind: Some("codex"),
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    let asked = Instant::now();
    let restarted = fx.restart();
    assert!(restarted.status.success(), "{restarted:?}");
    assert!(asked.elapsed() >= Duration::from_secs(10));
    assert_eq!(
        String::from_utf8_lossy(&restarted.stdout).trim(),
        format!(
            "restarted @otter#hibernate-lane (resumed session {})",
            fx.session_id
        )
    );
    fx.assert_restarted_in_place(2);
}

#[test]
fn a_restart_whose_provider_never_reports_says_so_and_succeeds() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    std::fs::write(&fx.skip_start_hook_file, "1").unwrap();
    let restarted = fx
        .rimz()
        .env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "3000")
        .args(["--mux", "tmux", "agents", "restart", &fx.handle])
        .bounded_output()
        .unwrap();
    assert!(restarted.status.success(), "{restarted:?}");
    let receipt = String::from_utf8_lossy(&restarted.stdout).into_owned();
    assert!(
        receipt.contains(&format!(
            "it is running but has not reported yet, so look at its pane {}",
            fx.agent_pane
        )),
        "{receipt}"
    );
    fx.assert_restarted_in_place(2);
}

fn restart_room() -> (
    crate::backend::restart_room::RestartRoom,
    String,
    TmuxServer,
    AttachedTmuxClient,
) {
    let seats = crate::backend::restart_room::RestartRoom::new();
    let session = seats
        .env
        .resolve_workspace(&seats.env.project_root)
        .session_name;
    let server = TmuxServer::in_runtime_root(&seats.env.runtime_root);
    seats
        .env
        .rimz()
        .env("PATH", path_with_front(&seats.agent_bin))
        .args(["--mux", "tmux", "start", "--no-attach"])
        .assert_success_within_timeout("start the room");
    let client = AttachedTmuxClient::attach(&server.socket, &session, 200, 50);
    (seats, session, server, client)
}

#[test]
fn a_team_restart_keeps_the_layout_and_a_refused_seat_sleeps_in_its_pane() {
    require_tmux!();
    let (seats, _session, server, _client) = restart_room();
    let rimz = || {
        let mut command = seats.env.rimz();
        command
            .env("PATH", path_with_front(&seats.agent_bin))
            .args(["--mux", "tmux"]);
        command
    };
    seats.a_team_restart_keeps_the_layout(&rimz, &|seat| {
        server.stdout(&[
            "list-panes",
            "-t",
            seat.raw(),
            "-F",
            "#{pane_id} #{pane_left},#{pane_top} #{pane_width}x#{pane_height}",
        ])
    });
}

#[test]
fn a_child_restarted_in_the_middle_of_its_run_keeps_the_run_open() {
    require_tmux!();
    let (seats, _session, _server, _client) = restart_room();
    let rimz = || {
        let mut command = seats.env.rimz();
        command
            .env("PATH", path_with_front(&seats.agent_bin))
            .args(["--mux", "tmux"]);
        command
    };
    rimz()
        .args(["agents", "worker", "--new-tab"])
        .assert_success_within_timeout("launch the parent");
    let parent = seats
        .wait_for_seats("the parent's turn", |seats| {
            seats.len() == 1 && seats[0].status == AgentStatus::Success
        })
        .remove(0);
    seats.keep_turns_open();
    rimz()
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", parent.launch_id.as_ref().unwrap().as_str())
        .env("RIMZ_AGENT_NAME", parent.name.as_deref().unwrap())
        .args(["subagents", "helper", "hold the turn open"])
        .assert_success_within_timeout("launch the child");
    let child = || {
        seats
            .live_seats()
            .into_iter()
            .find(|seat| seat.agent_id != parent.agent_id)
            .unwrap()
    };
    seats.wait_for_seats("the child's open turn", |seats| {
        seats.len() == 2
            && seats
                .iter()
                .any(|seat| seat.agent_id != parent.agent_id && seat.status == AgentStatus::Running)
    });
    let first = child();
    let pane = first.pane.clone().unwrap().pane_id;
    let session = first.agent_id.to_string();
    let run = || {
        let mut runs = rimz::harness::run::list(seats.env.store().paths()).unwrap();
        assert_eq!(runs.len(), 1);
        runs.remove(0)
    };
    let restart = |args: &[&str]| {
        let mut command = rimz();
        command
            .args(["agents", "restart", &pane.to_string()])
            .args(args);
        thread::spawn(move || {
            command
                .bounded_output_within(Duration::from_secs(90))
                .unwrap()
        })
    };

    seats.refuse(&session);
    let refused = restart(&[]).join().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(seats.asleep(), [(session.clone(), pane.clone())]);
    thread::sleep(Duration::from_secs(5));
    assert!(!run().status.is_terminal(), "{:?}", run());

    seats.accept(&session);
    seats.hold_start(&session);
    let first = restart(&[]);
    seats.wait_for_seats("the restarted child to be starting", |_| {
        seats.starts(&session) == 3
    });
    let stamped = run().handed_over_from;
    let second = restart(&[]).join().unwrap();
    assert!(!second.status.success(), "{second:?}");
    let words = crate::backend::restart_room::words(&second);
    assert!(
        words.contains("the agent already has a restart starting"),
        "{words}"
    );
    assert_eq!(run().handed_over_from, stamped);
    seats.release_start(&session);
    let restarted = first.join().unwrap();
    assert!(restarted.status.success(), "{restarted:?}");
    assert_eq!(seats.asleep(), []);
    assert_eq!(child().pane.unwrap().pane_id, pane);
    thread::sleep(Duration::from_secs(5));
    assert!(!run().status.is_terminal(), "{:?}", run());
    assert_eq!(seats.starts(&session), 3);

    let abandoned = restart(&["--no-continue"]).join().unwrap();
    assert!(abandoned.status.success(), "{abandoned:?}");
    let settled = run();
    assert_eq!(settled.status, rimz::store::run::RunStatus::Failed);
    assert!(
        settled
            .failure_tail
            .as_deref()
            .is_some_and(|failure| failure.contains("its interrupted turn was abandoned")),
        "{settled:?}"
    );
}

fn start_by_hand(
    seats: &crate::backend::restart_room::RestartRoom,
    server: &TmuxServer,
    session: &str,
) -> (PaneId, String) {
    let control = PaneId::from_parts(MuxName::Tmux, server.display(session, "#{pane_id}"));
    let old = server
        .backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::SessionPane {
                session_name: session.to_owned(),
                pane_id: control,
            },
            cwd: Some(seats.env.project_root.display().to_string()),
            command: Some(vec![seats.agent_bin.join("claude").display().to_string()]),
            title: Some("claude".into()),
            close_on_exit: true,
            env: Default::default(),
            placement: SplitPlacement::Rejoin(rimz::mux::SplitDirection::Right),
            focus: false,
        })
        .unwrap()
        .unwrap();
    let agent = seats
        .wait_for_seats("the hand-started agent's turn", |seats| {
            seats.len() == 1
                && seats[0].status == AgentStatus::Success
                && seats[0]
                    .pane
                    .as_ref()
                    .is_some_and(|pane| pane.pane_id == old)
        })
        .remove(0);
    (old, agent.agent_id.to_string())
}

#[test]
fn a_replacement_that_starts_after_its_restart_gave_up_closes_and_starts_nothing() {
    require_tmux!();
    let (seats, session, server, _client) = restart_room();
    let (old, conversation) = start_by_hand(&seats, &server, &session);
    let panes = || server.stdout(&["list-panes", "-s", "-t", &session, "-F", "#{pane_id}"]);
    let before = panes();
    let open = seats.env.home_root.join("open-late-pane");
    let late = seats.env.home_root.join("late-bin");
    write_path_shim(
        &late,
        "rimz",
        &format!(
            "case \"$*\" in *--hibernate-hold*) while [ ! -f '{}' ]; do sleep 0.1; done;; esac\nexec '{}' \"$@\"",
            open.display(),
            seats.env.rimz_bin().display()
        ),
    );
    let failed = seats
        .env
        .rimz()
        .env("PATH", path_with_front(&seats.agent_bin))
        .env("RIMZ_BIN", late.join("rimz"))
        .env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "300")
        .args(["--mux", "tmux", "agents", "restart", &old.to_string()])
        .bounded_output_within(Duration::from_secs(90))
        .unwrap();
    assert!(!failed.status.success(), "{failed:?}");
    let words = crate::backend::restart_room::words(&failed);
    assert!(
        words.contains("is still running in its old session"),
        "{words}"
    );
    assert_eq!(panes().lines().count(), before.lines().count() + 1);

    std::fs::write(&open, "").unwrap();
    seats.wait_for_seats("the late pane to close", |_| panes() == before);
    assert_eq!(seats.asleep(), []);
    assert_eq!(seats.starts(&conversation), 1);
    let live: Vec<_> = seats
        .live_seats()
        .into_iter()
        .map(|seat| (seat.agent_id.to_string(), seat.pane.unwrap().pane_id))
        .collect();
    assert_eq!(live, [(conversation, old)]);
}

#[test]
fn an_agent_with_no_wrapper_restarts_into_a_pane_that_keeps_it_when_refused() {
    require_tmux!();
    let (seats, session, server, _client) = restart_room();
    let (old, conversation) = start_by_hand(&seats, &server, &session);
    let restart = |pane: &PaneId| {
        seats
            .env
            .rimz()
            .env("PATH", path_with_front(&seats.agent_bin))
            .args(["--mux", "tmux", "agents", "restart", &pane.to_string()])
            .bounded_output_within(Duration::from_secs(90))
            .unwrap()
    };
    let panes = || server.stdout(&["list-panes", "-s", "-t", &session, "-F", "#{pane_id}"]);
    let count = panes().lines().count();

    seats.refuse(&conversation);
    let refused = restart(&old);
    assert!(!refused.status.success(), "{refused:?}");
    let asleep = seats.asleep();
    assert_eq!(asleep.len(), 1, "{refused:?}");
    let (rested, pane) = asleep[0].clone();
    assert_eq!(rested, conversation);
    assert_ne!(pane, old);
    let words = crate::backend::restart_room::words(&refused);
    assert!(
        words.contains(&format!("is asleep in its pane {pane}")),
        "{words}"
    );
    assert!(!panes().lines().any(|open| open == old.raw()));
    assert_eq!(panes().lines().count(), count);
    seats.wait_for_an_end(&conversation);
    assert_eq!(seats.live_seats().len(), 1, "the old process's end is late");

    seats.accept(&conversation);
    let restarted = restart(&pane);
    assert!(restarted.status.success(), "{restarted:?}");
    assert_eq!(seats.asleep(), []);
    let live: Vec<_> = seats
        .live_seats()
        .into_iter()
        .map(|seat| (seat.agent_id.to_string(), seat.pane.unwrap().pane_id))
        .collect();
    assert_eq!(live, [(conversation, pane)]);
    assert_eq!(panes().lines().count(), count);
}

#[test]
fn a_report_never_wakes_and_a_refused_key_wake_loses_nothing() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();
    fx.hibernate();
    let message = fx.queue_message();
    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();

    fx.type_bytes(b"\x1b[?997;1n");
    fx.assert_stays_asleep("a theme report");

    for attempt in 1..=2 {
        fx.type_bytes(b"x");
        let refusal = format!("Claude refused: \"{REFUSAL}\"");
        wait_until("the refusal", || {
            start_count(&fx.starts_log) == 1 + attempt
                && fx.wake_error().as_deref() == Some(refusal.as_str())
        });
        wait_until("the words on the pane", || fx.screen().contains(&refusal));
        let screen = fx.screen();
        assert!(screen.contains("otter is hibernating"), "{screen}");
        assert!(screen.contains("or press any key."), "{screen}");
        let shown = fx
            .rimz()
            .args(["--mux", "tmux", "agents", "show", "--json", &fx.handle])
            .bounded_output()
            .expect("agents show");
        assert!(
            String::from_utf8_lossy(&shown.stdout).contains("Code Mode"),
            "{shown:?}"
        );
        let row = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id.as_str() == fx.session_id)
            .unwrap();
        assert_eq!(row.ended_at, None);
        assert!(
            store
                .list_pending_messages()
                .unwrap()
                .iter()
                .any(|pending| pending.message_id == message),
            "the queued message must survive a refused wake"
        );
    }

    std::fs::remove_file(&fx.refuse_file).unwrap();
    fx.key_wakes_for_good();

    let log = std::fs::read_to_string(store.paths().audit_path("hibernate.log.jsonl")).unwrap();
    let wakes: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|record: &serde_json::Value| record["event"] == "wake")
        .collect();
    assert_eq!(wakes.len(), 3, "one record per wake: {log}");
    assert!(
        wakes
            .iter()
            .all(|wake| wake["trigger"] == "key" && wake["input_bytes"] == 1),
        "{log}"
    );
}

#[test]
fn a_refused_wake_is_retried_only_while_its_pane_is_focused_and_recovers_by_itself() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        retried: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.hibernate();
    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();

    fx.focus(&fx.agent_pane);
    wait_until("a second refusal", || fx.refusals() >= 2);
    assert_eq!(
        fx.recoveries(),
        [] as [u32; 0],
        "a refused try recovers nothing"
    );

    fx.focus(&fx.control_pane);
    thread::sleep(Duration::from_secs(4));
    let refusals = fx.refusals();
    std::fs::remove_file(&fx.refuse_file).unwrap();
    thread::sleep(Duration::from_secs(4));
    assert_eq!(
        fx.refusals(),
        refusals,
        "an unfocused pane with no message must not be retried"
    );

    fx.focus(&fx.agent_pane);
    fx.assert_recovered_once(refusals);
}

#[test]
fn a_waiting_message_retries_a_refused_wake_and_is_delivered_once() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        read_inbox: true,
        retried: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.hibernate();
    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();

    let token = "retried-wake-payload-7";
    fx.rimz()
        .args(["--mux", "tmux", "message", &fx.handle, token])
        .assert_success_within_timeout("message to a refused agent");
    wait_until("a second refusal", || fx.refusals() >= 2);
    let pending = fx.env.store().list_pending_messages().unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|message| (message.status, message.attempts))
            .collect::<Vec<_>>(),
        [(rimz::store::message::MessageStatus::Queued, 0)],
        "a held message stays queued and uses no attempt"
    );

    std::fs::remove_file(&fx.refuse_file).unwrap();
    let inbox = || std::fs::read_to_string(&fx.inbox_log).unwrap_or_default();
    wait_until("the message to arrive", || inbox().contains(token));
    wait_until("the recovery assist", || !fx.recoveries().is_empty());
    let refusals = fx.recoveries()[0];
    assert!(refusals >= 2, "{refusals}");
    fx.assert_recovered_once(refusals);
    assert_eq!(inbox().matches(token).count(), 1, "{}", inbox());
    assert_eq!(
        fx.server.display(&fx.workspace.session_name, "#{pane_id}"),
        fx.control_pane.raw(),
        "a message wakes the agent without moving the focus"
    );
}

#[test]
fn a_refusal_that_cannot_be_recorded_rests_and_is_written_back_later() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.hibernate();
    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();
    let record = fx.env.store().paths().hibernation.clone();
    std::fs::write(&record, "broken").unwrap();

    fx.type_bytes(b"x");
    let refusal = format!("Claude refused: \"{REFUSAL}\"");
    wait_until("the refusal on the rest screen", || {
        let screen = fx.screen();
        screen.contains("otter is hibernating") && screen.contains(&refusal)
    });
    let starts = start_count(&fx.starts_log);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "broken");
    assert_eq!(start_count(&fx.starts_log), starts);

    std::fs::remove_file(&record).unwrap();
    wait_until("the refusal to be written back", || {
        fx.wake_error().as_deref() == Some(refusal.as_str())
    });
    assert_eq!(fx.refusals(), 1);
}

#[test]
fn a_wake_that_fails_before_the_provider_starts_returns_to_rest_in_its_pane() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        own_binary: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.hibernate();
    let message = fx.queue_message();
    let starts = start_count(&fx.starts_log);
    let refused = |what: &str, reason: &str| {
        fx.type_bytes(b"x");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (error, screen) = (fx.wake_error(), fx.screen());
            if error.as_ref().is_some_and(|error| error.contains(reason))
                && screen.contains("Waking failed:")
            {
                break;
            }
            assert!(Instant::now() < deadline, "{what}: {error:?}\n{screen}");
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(start_count(&fx.starts_log), starts, "{what}");
        assert!(
            fx.env
                .store()
                .list_pending_messages()
                .unwrap()
                .iter()
                .any(|pending| pending.message_id == message),
            "{what}"
        );
    };

    let moved = fx.env.home_root.join("moved-worktree");
    std::fs::rename(&fx.worktree, &moved).unwrap();
    refused("a failed build", "does not exist");
    if cfg!(target_os = "linux") {
        thread::sleep(Duration::from_secs(5));
        let budget_kib = crate::common::WRAPPER_BUDGET_MIB * 1024;
        crate::common::measure_wrapper_memory(
            "hold after a failed build",
            fx.wrapper_pid,
            budget_kib,
        )
        .assert_within(budget_kib);
    }
    std::fs::rename(&moved, &fx.worktree).unwrap();

    let shim = fx.agent_bin.join("claude");
    let script = std::fs::read(&shim).unwrap();
    std::fs::write(&shim, "#!/nonexistent/interpreter\n").unwrap();
    refused(
        "a wrapper that cannot start its provider",
        "could not exec provider `claude`",
    );
    std::fs::write(&shim, script).unwrap();

    let installed = fx.env.home_root.join("installed/rimz");
    std::fs::remove_file(&installed).unwrap();
    std::fs::write(&installed, "not executable").unwrap();
    refused("a failed exec", "installed/rimz");
    std::fs::remove_file(&installed).unwrap();
    install_binary(&fx.env.rimz_bin(), &installed);

    fx.key_wakes_for_good();
}

#[test]
fn manual_hibernate_refuses_busy_owed_focused_and_unresumable_agents() {
    // 1. Busy agent refuses.
    let Some(busy) = spawn_hibernate_fixture(ShimOptions {
        busy_after_start: true,
        ..Default::default()
    }) else {
        return;
    };
    let out = busy
        .rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &busy.handle])
        .bounded_output()
        .expect("refuse busy agent");
    assert!(!out.status.success(), "busy agent must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("busy") || stderr.contains("running"),
        "refusal must name busy hold: {stderr}"
    );

    let Some(no_turn) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: false,
        ..Default::default()
    }) else {
        return;
    };
    let transcript = no_turn.env.home_root.join("hibernate-transcript.jsonl");
    let saved = std::fs::read(&transcript).expect("read fixture transcript");
    std::fs::remove_file(&transcript).expect("remove fixture transcript");
    let out = no_turn
        .rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &no_turn.handle])
        .bounded_output()
        .expect("refuse missing-transcript agent");
    assert!(
        !out.status.success(),
        "agent with missing saved conversation must be refused"
    );
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("resume")
            || stderr.contains("conversation")
            || stderr.contains("transcript"),
        "refusal must name resume preflight: {stderr}"
    );
    std::fs::write(&transcript, &saved).expect("restore fixture transcript");
    let out = no_turn
        .rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &no_turn.handle])
        .bounded_output()
        .expect("hibernate no-turn agent with saved transcript");
    assert!(
        out.status.success(),
        "agent without completed turn but with saved conversation must hibernate: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 3. Focused pane, owed message, and disabled config all refuse on an otherwise eligible agent.
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    // Attach a real client so tmux `list-clients` reports live focus, then focus the agent pane.
    let _client =
        AttachedTmuxClient::attach(&fx.server.socket, &fx.workspace.session_name, 160, 40);
    fx.server
        .backend
        .focus_pane(&fx.agent_pane, Some(&fx.workspace.session_name))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fx
        .server
        .backend
        .client_view(ClientFocusOptions {
            session_name: Some(fx.workspace.session_name.clone()),
            command_timeout: Some(Duration::from_secs(2)),
        })
        .is_ok_and(|view| view.viewed_panes.contains(&fx.agent_pane))
    {
        assert!(
            Instant::now() < deadline,
            "attached client never reported agent pane as focused"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let out = fx
        .rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .bounded_output()
        .expect("refuse focused agent");
    assert!(!out.status.success(), "focused pane must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("focus"),
        "refusal must name focused-pane hold: {stderr}"
    );

    // Move focus back to control pane, queue a message so agent is owed.
    fx.server
        .backend
        .focus_pane(&fx.control_pane, Some(&fx.workspace.session_name))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fx
        .server
        .backend
        .client_view(ClientFocusOptions {
            session_name: Some(fx.workspace.session_name.clone()),
            command_timeout: Some(Duration::from_secs(2)),
        })
        .is_ok_and(|view| view.viewed_panes.contains(&fx.control_pane))
    {
        assert!(
            Instant::now() < deadline,
            "attached client never returned focus to control pane"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let store = fx.env.store();
    let owed = rimz::store::message::MessageRecord::new_for_card(
        fx.workspace.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        fx.session_id.clone().into(),
        Some("otter".to_owned()),
        "still owed".to_owned(),
        rimz::store::message::DeliveryGate::Done,
    );
    store
        .queue_message(&owed, &fx.workspace.session_name)
        .unwrap();
    let out = fx
        .rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .bounded_output()
        .expect("refuse owed agent");
    assert!(
        !out.status.success(),
        "agent with pending message must be refused"
    );
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("message"),
        "refusal must name pending-message hold: {stderr}"
    );
}

#[test]
fn hibernating_wrapper_holds_under_4_mib() {
    if !cfg!(target_os = "linux") {
        crate::common::skip("Linux smaps_rollup not available");
        return;
    }
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };
    let budget_mib = std::env::var("RIMZ_TEST_PARK_BUDGET_MIB")
        .map_or(crate::common::WRAPPER_BUDGET_MIB, |value| {
            value.parse::<u64>().expect("park budget in MiB")
        });
    let budget_kib = budget_mib * 1024;
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate before memory budget measurement");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rimz::proc::argv(fx.wrapper_pid)
        .is_some_and(|argv| argv.iter().any(|arg| arg == "--hibernate-hold"))
    {
        assert!(
            Instant::now() < deadline,
            "wrapper did not enter thin --hibernate-hold image"
        );
        thread::sleep(Duration::from_millis(25));
    }
    thread::sleep(Duration::from_secs(5));
    let memory = crate::common::measure_wrapper_memory(
        "hibernating wrapper hold",
        fx.wrapper_pid,
        budget_kib,
    );
    memory.assert_within(budget_kib);
}

#[test]
fn an_agent_resumed_after_its_sleeping_wrapper_died_is_awake_and_gets_its_messages() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        read_inbox: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.hibernate();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(fx.wrapper_pid.cast_signed()),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    wait_until("the wrapper to die", || {
        rimz::proc::process_liveness(fx.wrapper_pid, None) == rimz::proc::ProcessLiveness::Dead
    });

    fx.rimz()
        .args(["--mux", "tmux", "agents", "resume", &fx.handle])
        .assert_success_within_timeout("resume after the wrapper died");
    wait_until("the resumed provider", || start_count(&fx.starts_log) == 2);
    wait_until("the dead wrapper's entry to go", || {
        rimz::store::hibernate::read(fx.env.store().paths()).is_empty()
    });

    fx.rimz()
        .args(["--mux", "tmux", "message", &fx.handle, "hello-resumed"])
        .assert_success_within_timeout("message to the resumed agent");
    wait_until("the message to arrive", || {
        fx.env.drain_hooks();
        std::fs::read_to_string(&fx.inbox_log)
            .is_ok_and(|inbox| inbox.lines().any(|line| line.contains("hello-resumed")))
    });
}

#[test]
fn message_to_hibernating_agent_resumes_and_delivers_once_after_provider_ready() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        resume_start_delay_ms: 800,
        read_inbox: true,
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();

    for (case, args, token) in [
        (
            "boundary",
            vec!["--mux", "tmux", "message", "@otter", "hello-boundary"],
            "hello-boundary",
        ),
        (
            "steer",
            vec![
                "--mux",
                "tmux",
                "message",
                "--steer",
                "@otter",
                "hello-steer",
            ],
            "hello-steer",
        ),
        (
            "interrupt",
            vec![
                "--mux",
                "tmux",
                "message",
                "--interrupt",
                "--force",
                "@otter",
                "hello-interrupt",
            ],
            "hello-interrupt",
        ),
    ] {
        // Wait until the agent is resting before hibernating.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            fx.env.drain_hooks();
            let snap = store.snapshot_cached().unwrap();
            let resting = snap
                .agents
                .iter()
                .find(|a| a.agent_id.as_str() == fx.session_id)
                .is_some_and(|a| matches!(a.status, AgentStatus::Idle | AgentStatus::Success));
            if resting && store.list_messages().unwrap().is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{case}: agent never returned to resting state"
            );
            thread::sleep(Duration::from_millis(25));
        }

        fx.rimz()
            .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
            .assert_success_within_timeout(&format!("{case}: hibernate"));
        assert!(
            rimz::store::hibernate::read(store.paths())
                .iter()
                .any(|e| e.agent_id.as_str() == fx.session_id && e.stage() == Stage::Hibernating),
            "{case}: agent must be hibernating before sending"
        );

        let before_starts = start_count(&fx.starts_log);
        let out = fx
            .rimz()
            .args(&args)
            .bounded_output()
            .expect("send message to hibernating agent");
        assert!(
            out.status.success(),
            "{case}: message command failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let inbox = std::fs::read_to_string(&fx.inbox_log).unwrap_or_default();
            if inbox.contains(token) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{case}: resumed provider never received `{token}` (starts={}, early={:?}, inbox={:?}, pane={})",
                start_count(&fx.starts_log),
                std::fs::read_to_string(&fx.early_input_log).unwrap_or_default(),
                inbox,
                fx.server
                    .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()])
            );
            thread::sleep(Duration::from_millis(25));
        }

        // Allow any stray duplicate delivery attempt to settle, then verify exact-once delivery
        // and zero premature bytes before SessionStart.
        thread::sleep(Duration::from_millis(400));
        let early = std::fs::read_to_string(&fx.early_input_log).unwrap_or_default();
        assert!(
            early.is_empty(),
            "{case}: bytes were typed before the resumed provider emitted SessionStart: {early:?}"
        );
        let inbox = std::fs::read_to_string(&fx.inbox_log).unwrap_or_default();
        assert_eq!(
            inbox.matches(token).count(),
            1,
            "{case}: `{token}` must be delivered exactly once: {inbox:?}"
        );
        assert!(
            start_count(&fx.starts_log) > before_starts,
            "{case}: message must wake and resume the hibernating provider"
        );
        assert_eq!(
            rimz::proc::process_liveness(fx.wrapper_pid, None),
            rimz::proc::ProcessLiveness::Live,
            "{case}: wrapper PID must stay identical across resume"
        );

        // Drain acknowledgment so the delivered message clears the live queue before the next case.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !store.list_messages().unwrap().is_empty() {
            fx.env.drain_hooks();
            assert!(
                Instant::now() < deadline,
                "{case}: delivered message never acknowledged: {:?}",
                store.list_messages().unwrap()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[test]
fn pane_send_to_hibernating_pane_waits_for_readiness_and_refuses_on_failure_or_timeout() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        resume_start_delay_ms: 800,
        read_inbox: true,
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();

    // 1. Both `@handle` and raw `<pane_id>` wait until the resumed provider emits SessionStart.
    for (case, target, token) in [
        ("handle", fx.handle.clone(), "raw-handle-ping"),
        ("pane-id", fx.agent_pane.to_string(), "raw-paneid-ping"),
    ] {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            fx.env.drain_hooks();
            let snap = store.snapshot_cached().unwrap();
            let resting = snap
                .agents
                .iter()
                .find(|a| a.agent_id.as_str() == fx.session_id)
                .is_some_and(|a| matches!(a.status, AgentStatus::Idle | AgentStatus::Success));
            if resting {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{case}: agent never returned to resting state before hibernation"
            );
            thread::sleep(Duration::from_millis(25));
        }

        fx.rimz()
            .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
            .assert_success_within_timeout(&format!("{case}: hibernate"));
        let out = fx
            .rimz()
            .args(["--mux", "tmux", "pane", "send", &target, "--enter", token])
            .bounded_output()
            .expect("pane send to hibernating pane");
        assert!(
            out.status.success(),
            "{case}: pane send failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(&fx.inbox_log)
            .unwrap_or_default()
            .contains(token)
        {
            assert!(
                Instant::now() < deadline,
                "{case}: resumed provider never received `{token}`"
            );
            thread::sleep(Duration::from_millis(25));
        }
        let early = std::fs::read_to_string(&fx.early_input_log).unwrap_or_default();
        assert!(
            early.is_empty(),
            "{case}: pane send wrote bytes before provider was ready: {early:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            fx.env.drain_hooks();
            let snap = store.snapshot_cached().unwrap();
            if snap
                .agents
                .iter()
                .find(|a| a.agent_id.as_str() == fx.session_id)
                .is_some_and(|a| matches!(a.status, AgentStatus::Idle | AgentStatus::Success))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{case}: agent never returned to resting"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    // 2. Resume failure refuses with the wake error and writes nothing.
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate before failure pane send");
    std::fs::write(&fx.refuse_file, "login expired\n").unwrap();
    let failed = fx
        .rimz()
        .args([
            "--mux",
            "tmux",
            "pane",
            "send",
            &fx.handle,
            "--enter",
            "must-not-write-fail",
        ])
        .bounded_output()
        .expect("pane send on failing resume");
    assert!(
        !failed.status.success(),
        "pane send must refuse when hibernating resume fails: stdout={} stderr={}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("Claude refused: \"login expired\""),
        "failure must carry the provider's words: {stderr}"
    );
    assert!(
        !std::fs::read_to_string(&fx.inbox_log)
            .unwrap_or_default()
            .contains("must-not-write-fail"),
        "failed pane send must write nothing"
    );

    // 3. Resume timeout refuses with timeout reason and writes nothing before readiness.
    std::fs::remove_file(&fx.refuse_file).unwrap();
    std::fs::write(&fx.skip_start_hook_file, "1").unwrap();
    let timed_out = fx
        .rimz()
        .env("RIMZ_TEST_HIBERNATE_WAKE_TIMEOUT_MS", "900")
        .args([
            "--mux",
            "tmux",
            "pane",
            "send",
            &fx.agent_pane.to_string(),
            "--enter",
            "must-not-write-timeout",
        ])
        .bounded_output()
        .expect("pane send on slow resume timeout");
    assert!(
        !timed_out.status.success(),
        "pane send must refuse on wake readiness timeout"
    );
    let timeout_stderr = String::from_utf8_lossy(&timed_out.stderr).to_ascii_lowercase();
    assert!(
        timeout_stderr.contains("timed out") || timeout_stderr.contains("not ready"),
        "timeout must name the timeout reason: {timeout_stderr}"
    );
    let early = std::fs::read_to_string(&fx.early_input_log).unwrap_or_default();
    assert!(
        early.is_empty(),
        "timed-out pane send must not write bytes into the unready pane: {early:?}"
    );
}

#[test]
fn pane_send_to_an_agent_whose_conversation_is_gone_waits_for_its_new_provider() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        resume_start_delay_ms: 800,
        read_inbox: true,
        new_session_when_fresh: true,
        ..Default::default()
    }) else {
        return;
    };
    let send = |text: &str| {
        fx.rimz()
            .args(["--mux", "tmux", "pane", "send", &fx.handle, "--enter", text])
            .bounded_output()
            .expect("pane send")
    };
    let typed = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    fx.hibernate();
    std::fs::remove_file(fx.env.home_root.join("hibernate-transcript.jsonl")).unwrap();

    std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();
    let refused = send("must-not-write");
    assert!(!refused.status.success(), "{refused:?}");
    let words = String::from_utf8_lossy(&refused.stderr);
    assert!(words.contains(REFUSAL), "{words}");
    assert_eq!(fx.refusals(), 1);
    fx.assert_stays_asleep("a refused pane send");
    assert_eq!(start_count(&fx.starts_log), 2);

    std::fs::remove_file(&fx.refuse_file).unwrap();
    let sent = send("fresh-ping");
    assert!(sent.status.success(), "{sent:?}");
    wait_until("the new provider's input", || {
        !typed(&fx.inbox_log).is_empty()
    });
    assert_eq!(typed(&fx.inbox_log), "fresh-ping\n");
    assert_eq!(typed(&fx.early_input_log), "");
    let starts = typed(&fx.starts_log);
    assert_eq!(starts.lines().count(), 3, "{starts}");
    assert!(!starts.contains("--resume"), "{starts}");
}

#[test]
fn a_message_reaches_the_new_session_of_an_agent_whose_conversation_is_gone() {
    for kind in ["claude", "codex"] {
        let Some(fx) = spawn_hibernate_fixture(ShimOptions {
            kind: Some(kind),
            complete_turn: true,
            resume_start_delay_ms: 800,
            read_inbox: true,
            retried: true,
            new_session_when_fresh: true,
            ..Default::default()
        }) else {
            return;
        };
        fx.hibernate();
        std::fs::remove_file(fx.env.home_root.join("hibernate-transcript.jsonl")).unwrap();
        let typed = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        fx.rimz()
            .args(["--mux", "tmux", "message", &fx.handle, "fresh-payload"])
            .assert_success_within_timeout("message an agent whose conversation is gone");
        wait_until("the message to arrive", || {
            fx.screen().contains("fresh-payload")
        });
        thread::sleep(Duration::from_millis(400));
        assert_eq!(typed(&fx.early_input_log), "", "{kind}");
        if kind == "claude" {
            assert_eq!(typed(&fx.inbox_log).matches("fresh-payload").count(), 1);
        }
        assert_eq!(start_count(&fx.starts_log), 2, "{kind}");
    }
}

#[test]
fn a_message_retries_the_wake_of_an_agent_refused_in_the_middle_of_its_turn() {
    for (conversation_gone, worktree_gone) in [(false, false), (true, false), (false, true)] {
        let Some(fx) = spawn_hibernate_fixture(ShimOptions {
            busy_after_start: true,
            read_inbox: true,
            retried: true,
            new_session_when_fresh: true,
            loses_its_worktree_when_stopped: worktree_gone,
            ..Default::default()
        }) else {
            return;
        };
        if conversation_gone {
            std::fs::remove_file(fx.env.home_root.join("hibernate-transcript.jsonl")).unwrap();
        }
        if !worktree_gone {
            std::fs::write(&fx.refuse_file, format!("{REFUSAL}\n")).unwrap();
        }
        let refused = fx.restart();
        assert!(!refused.status.success(), "{refused:?}");
        fx.focus(&fx.control_pane);
        if worktree_gone {
            let rows = fx
                .env
                .store()
                .runtime_projection(rimz::RuntimeScope::Audit)
                .unwrap()
                .agents;
            assert_eq!(rows[0].status, AgentStatus::Running);
        }
        fx.rimz()
            .args(["--mux", "tmux", "message", &fx.handle, "mid-turn-payload"])
            .assert_success_within_timeout("message a refused agent");
        wait_until("a second refusal", || fx.refusals() >= 2);
        assert!(fx.recoveries().is_empty(), "a refused wake is no recovery");
        if worktree_gone {
            std::fs::rename(fx.env.home_root.join("moved-worktree"), &fx.worktree).unwrap();
        } else {
            std::fs::remove_file(&fx.refuse_file).unwrap();
        }
        wait_until("the message to arrive", || {
            std::fs::read_to_string(&fx.inbox_log)
                .unwrap_or_default()
                .contains("mid-turn-payload")
        });
        wait_until("the recovery assist", || fx.recoveries().len() == 1);
    }
}

#[test]
fn rebirth_holds_hibernating_agent_in_new_pane_and_wakes_on_message() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        read_inbox: true,
        ..Default::default()
    }) else {
        return;
    };

    // Hibernate the resting agent in the live tmux room.
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("manual hibernate before mux crash");
    let state_paths = fx.env.state_path_for(&fx.env.project_root);
    let before_entries = rimz::store::hibernate::read(&state_paths);
    assert_eq!(before_entries.len(), 1);
    let before_entry = before_entries[0].clone();
    assert_eq!(before_entry.stage(), Stage::Hibernating);
    assert_eq!(before_entry.pane_id, fx.agent_pane);
    let starts_before = std::fs::read_to_string(&fx.starts_log)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(starts_before, 1);

    // Record live roster (as the sidebar does) plus a stale WakePending marker
    // on the old pane so rebirth must clear it.
    let runtime_paths = fx.env.runtime_paths();
    rimz::store::live_roster::publish(
        &state_paths.live_roster,
        std::collections::BTreeSet::from([(
            AgentKind::new_unchecked("claude"),
            rimz::ids::AgentSessionId::from(fx.session_id.as_str()),
        )]),
    )
    .expect("publish live roster");
    rimz::harness::hibernate::record_wake_pending(
        &runtime_paths,
        &fx.agent_pane,
        &AgentKind::new_unchecked("claude"),
        &rimz::ids::AgentSessionId::from(fx.session_id.as_str()),
        Some(fx.wrapper_pid),
        rimz::proc::process_start_token(fx.wrapper_pid),
        false,
        None,
    );

    // Simulate a mux crash: kill the tmux server and wait for the old wrapper to exit.
    fx.server.tmux(&["kill-server"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while rimz::proc::process_liveness(fx.wrapper_pid, before_entry.wrapper_start.as_deref())
        == rimz::proc::ProcessLiveness::Live
    {
        assert!(
            Instant::now() < deadline,
            "old hibernating wrapper pid {} did not exit after tmux kill-server",
            fx.wrapper_pid
        );
        thread::sleep(Duration::from_millis(25));
    }

    // Non-deliberate mux death must leave the hibernating entry intact and the row unended.
    let after_crash_entries = rimz::store::hibernate::read(&state_paths);
    assert_eq!(
        after_crash_entries.len(),
        1,
        "mux crash must not withdraw the standing hibernating entry: {after_crash_entries:?}"
    );
    assert_eq!(after_crash_entries[0].stage(), Stage::Hibernating);

    // Rebirth the room unattended (`rimz --mux tmux start --no-attach`).
    let mut start_cmd = fx.rimz();
    start_cmd
        .current_dir(&fx.env.project_root)
        .stdin(std::process::Stdio::null())
        .args(["--mux", "tmux", "start", "--no-attach"]);
    start_cmd.assert_success_within_timeout("rebirth room after mux crash");

    // Wait for the reborn --hibernate-hold wrapper to attach ownership and re-point the entry.
    let store = fx.env.store();
    let deadline = Instant::now() + Duration::from_secs(15);
    let reborn_entry = loop {
        let entries = rimz::store::hibernate::read(&state_paths);
        if let Some(entry) = entries.into_iter().find(|e| {
            e.agent_id.as_str() == fx.session_id
                && e.stage() == Stage::Hibernating
                && e.wrapper_pid.is_some_and(|pid| {
                    pid != fx.wrapper_pid
                        && rimz::proc::process_liveness(pid, e.wrapper_start.as_deref())
                            == rimz::proc::ProcessLiveness::Live
                })
        }) {
            let snap = store.snapshot_cached().unwrap();
            let attached = snap.agents.iter().any(|a| {
                a.agent_id.as_str() == fx.session_id
                    && a.ended_at.is_none()
                    && a.pane.as_ref().is_some_and(|p| p.pane_id == entry.pane_id)
            });
            if attached {
                break entry;
            }
        }
        assert!(
            Instant::now() < deadline,
            "reborn hibernating wrapper never attached and re-pointed entry; entries={:?}",
            rimz::store::hibernate::read(&state_paths)
        );
        thread::sleep(Duration::from_millis(50));
    };

    // No provider process should have started during rebirth.
    let starts_after_rebirth = std::fs::read_to_string(&fx.starts_log)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        starts_after_rebirth, 1,
        "rebirth must keep the hibernating agent in the hold without starting a provider"
    );
    assert_eq!(reborn_entry.since, before_entry.since);
    assert_eq!(reborn_entry.reclaimed_bytes, before_entry.reclaimed_bytes);

    // Sending a message wakes the reborn hibernating agent in its new pane and delivers once.
    let token = "rebirth-wake-payload-42";
    fx.rimz()
        .args(["--mux", "tmux", "message", &fx.handle, token])
        .assert_success_within_timeout("message to reborn hibernating agent");

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let inbox = std::fs::read_to_string(&fx.inbox_log).unwrap_or_default();
        if inbox.contains(token) {
            assert_eq!(
                inbox.matches(token).count(),
                1,
                "message must be delivered once: {inbox:?}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reborn hibernating agent did not wake and receive `{token}`; starts={:?}",
            std::fs::read_to_string(&fx.starts_log).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let starts_after_wake = std::fs::read_to_string(&fx.starts_log).unwrap_or_default();
    assert!(
        starts_after_wake.contains(&format!("--resume {}", fx.session_id)),
        "woken reborn agent must resume by exact session ID: {starts_after_wake}"
    );
    assert!(
        rimz::store::hibernate::read(&state_paths).is_empty(),
        "waking the reborn hibernating agent must withdraw its hibernation entry"
    );
}

#[test]
fn hibernate_refuses_pi_launched_with_cli_no_session_flag_and_leaves_provider_running() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        kind: Some("pi"),
        extra_args: vec!["--no-session".into()],
        complete_turn: true,
        ..Default::default()
    }) else {
        return;
    };

    let provider_pid: u32 = std::fs::read_to_string(&fx.provider_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let provider_start = rimz::proc::process_start_token(provider_pid);

    let out = fx
        .rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .bounded_output()
        .expect("hibernate pi with --no-session");
    assert!(
        !out.status.success(),
        "hibernation must refuse pi launched with --no-session; stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--no-session"),
        "refusal must name --no-session: {stderr}"
    );
    assert_eq!(
        rimz::proc::process_liveness(provider_pid, provider_start.as_deref()),
        rimz::proc::ProcessLiveness::Live,
        "refused hibernation must leave the provider process running"
    );
    let state_paths = fx.env.state_path_for(&fx.env.project_root);
    assert!(
        rimz::store::hibernate::read(&state_paths).is_empty(),
        "refused hibernation must leave no hibernation entry"
    );
}

#[test]
fn hibernate_timeout_during_slow_drain_keeps_fence_and_finishes_hibernating() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        fire_end_hook_on_term: true,
        wrapper_env: vec![("RIMZ_TEST_HIBERNATE_DRAIN_DELAY_MS", "1500".into())],
        ..Default::default()
    }) else {
        return;
    };

    let wrapper_start = rimz::proc::process_start_token(fx.wrapper_pid);
    let out = fx
        .rimz()
        .env("RIMZ_TEST_HIBERNATE_STOP_TIMEOUT_MS", "250")
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .bounded_output()
        .expect("hibernate with short timeout during slow wrapper drain");
    assert!(
        !out.status.success(),
        "requester must hit timeout when wrapper drain exceeds stop timeout"
    );

    // While the wrapper is still in its slow drain after the requester's timeout,
    // a late SessionEnd hook must still meet a standing fence (never withdrawn).
    let state_paths = fx.env.state_path_for(&fx.env.project_root);
    let mid_entries = rimz::store::hibernate::read(&state_paths);
    assert_eq!(
        mid_entries.len(),
        1,
        "requester timeout must not withdraw Stage::Stopping while wrapper is still finishing: {mid_entries:?}"
    );
    let late_end = format!(
        "{{\"hook_event_name\":\"SessionEnd\",\"session_id\":\"{}\",\"cwd\":\"{}\"}}",
        fx.session_id,
        fx.worktree.display()
    );
    let mut feed = fx.rimz();
    feed.args(["hooks", "feed", "--source", "claude"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = feed.spawn().expect("spawn late SessionEnd feed");
    use std::io::Write as _;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(late_end.as_bytes())
        .unwrap();
    let _ = child.wait();

    // Wait for the wrapper to finish its slow drain and settle the pane.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let entries = rimz::store::hibernate::read(&state_paths);
        if entries
            .iter()
            .any(|e| e.agent_id.as_str() == fx.session_id && e.stage() == Stage::Hibernating)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "wrapper did not finish publishing Stage::Hibernating after slow drain; entries={entries:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }

    // Drain any residual hooks and confirm the hook fence never dropped while
    // SessionEnd fired during the slow drain.
    let store = fx.env.store();
    fx.env.drain_hooks();
    let snap = store.snapshot_cached().unwrap();
    let row = snap
        .agents
        .iter()
        .find(|a| a.agent_id.as_str() == fx.session_id)
        .expect("agent row present");
    assert!(
        row.ended_at.is_none(),
        "hibernation timeout must never drop the hook fence and end the row: ended_at={:?}",
        row.ended_at
    );
    assert_eq!(
        rimz::proc::process_liveness(fx.wrapper_pid, wrapper_start.as_deref()),
        rimz::proc::ProcessLiveness::Live,
        "wrapper must stay alive in --hibernate-hold at the same PID"
    );
}

#[test]
fn stop_and_restart_while_stopping_leave_no_entry_and_restart_keeps_the_pane() {
    for verb in ["stop", "restart"] {
        let Some(fx) = spawn_hibernate_fixture(ShimOptions {
            complete_turn: true,
            fire_end_hook_on_term: true,
            wrapper_env: vec![("RIMZ_TEST_HIBERNATE_DRAIN_DELAY_MS", "6000".into())],
            ..Default::default()
        }) else {
            return;
        };
        let out = fx
            .rimz()
            .env("RIMZ_TEST_HIBERNATE_STOP_TIMEOUT_MS", "250")
            .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
            .bounded_output()
            .expect("hibernate with a short timeout during the slow drain");
        assert!(
            !out.status.success(),
            "{verb}: the requester must time out while the wrapper drains"
        );
        let state_paths = fx.env.state_path_for(&fx.env.project_root);
        let entries = rimz::store::hibernate::read(&state_paths);
        assert!(
            entries.iter().any(|entry| entry.stage() == Stage::Stopping),
            "{verb}: hibernation must still be draining: {entries:?}"
        );
        let before = start_count(&fx.starts_log);
        // The drain knob holds the wrapper past the suite's short stop bound.
        fx.rimz()
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "15000")
            .args(["--mux", "tmux", "agents", verb, &fx.handle])
            .assert_success_within_timeout(&format!("agents {verb} while stopping"));

        let store = fx.env.store();
        let row = || {
            fx.env.drain_hooks();
            store
                .runtime_projection(rimz::RuntimeScope::Audit)
                .unwrap()
                .agents
                .into_iter()
                .find(|agent| agent.agent_id.as_str() == fx.session_id)
                .expect("agent row")
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let entries = rimz::store::hibernate::read(&state_paths);
            if entries.is_empty() && (verb == "restart" || row().ended_at.is_some()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{verb}: an entry still stands, or the stop never ended \
                 the row: {entries:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
        if verb == "stop" {
            assert_eq!(
                start_count(&fx.starts_log),
                before,
                "stop while stopping must not start a provider"
            );
            continue;
        }

        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            start_count(&fx.starts_log),
            before + 1,
            "restart while stopping must start one provider"
        );
        fx.assert_restarted_in_place(before + 1);
        let prompt = format!(
            "{{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"{}\",\"prompt\":\"next\",\"cwd\":\"{}\"}}",
            fx.session_id,
            fx.worktree.display()
        );
        let mut feed = fx.rimz();
        feed.args(["hooks", "feed", "--source", "claude"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = feed
            .spawn()
            .expect("spawn the restarted provider's prompt hook");
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(prompt.as_bytes())
            .unwrap();
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(10);
        while row().status != AgentStatus::Running {
            assert!(
                Instant::now() < deadline,
                "the restarted provider's prompt hook never folded: {:?}",
                row().status
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn raw_send_to_a_lazy_kinds_hibernating_pane_waits_out_its_delivery_window() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        kind: Some("codex"),
        complete_turn: true,
        read_inbox: true,
        ..Default::default()
    }) else {
        return;
    };
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate the codex stand-in");
    // The resumed stand-in reports nothing until its first prompt, so it reads ready only once
    // the delivery window has passed since its resume stamp, well after the wake timeout.
    let out = fx
        .rimz()
        .env("RIMZ_TEST_HIBERNATE_WAKE_TIMEOUT_MS", "900")
        .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "2500")
        .args([
            "--mux",
            "tmux",
            "pane",
            "send",
            &fx.agent_pane.to_string(),
            "--enter",
            "lazy-raw-ping",
        ])
        .bounded_output()
        .expect("pane send to the hibernating codex pane");
    assert!(
        out.status.success(),
        "pane send must wait for the lazy kind's readiness: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&fx.inbox_log)
        .unwrap_or_default()
        .contains("lazy-raw-ping")
    {
        assert!(
            Instant::now() < deadline,
            "the resumed stand-in never received the send"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(start_count(&fx.starts_log), 2, "one launch and one resume");
}

#[test]
fn hibernating_rest_screen_waking_block_and_single_error_block() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        banner: Some("OLD_PROVIDER_FRAME_SENTINEL"),
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();

    // Verify the provider's frame is on the main screen before hibernating.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let before = fx
            .server
            .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()]);
        if before.contains("OLD_PROVIDER_FRAME_SENTINEL") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "provider banner never reached the pane: {before:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }

    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate to show rest screen");

    // 1. Alternate screen is active and shows the rest screen with the card handle.
    let deadline = Instant::now() + Duration::from_secs(10);
    let rest_screen = loop {
        let alt = fx.server.display(fx.agent_pane.raw(), "#{alternate_on}");
        let screen = fx
            .server
            .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()]);
        if alt == "1" && screen.contains("otter is hibernating") {
            break screen;
        }
        assert!(
            Instant::now() < deadline,
            "hibernating pane did not enter alternate screen with rest screen (alt={alt:?}):\n{screen}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert!(
        rest_screen.contains("claude session saved"),
        "rest screen missing details line:\n{rest_screen}"
    );
    assert!(
        rest_screen.contains("Focus this pane or press any key to wake it."),
        "rest screen missing primary wake hint:\n{rest_screen}"
    );
    assert!(
        rest_screen.contains("The key that wakes it is not sent to claude."),
        "rest screen missing swallowed-key hint:\n{rest_screen}"
    );
    assert!(
        !rest_screen.contains("OLD_PROVIDER_FRAME_SENTINEL"),
        "alternate screen must cover the prior provider output:\n{rest_screen}"
    );

    // 2. Two consecutive failed resumes each return to the alternate screen with one replacing
    // error block — errors never stack.
    for attempt in 1..=2 {
        std::fs::write(&fx.refuse_file, "login expired\n").unwrap();
        let before_starts = start_count(&fx.starts_log);
        assert!(matches!(
            rimz::harness::hibernate::wake_pane(
                &store,
                &fx.agent_pane,
                rimz::harness::hibernate::WakeCause::Command,
            )
            .unwrap(),
            rimz::harness::hibernate::Woken::Resuming { .. }
        ));
        let deadline = Instant::now() + Duration::from_secs(15);
        let err_screen = loop {
            let entries = rimz::store::hibernate::read(store.paths());
            let returned = start_count(&fx.starts_log) > before_starts
                && entries.iter().any(|e| {
                    e.agent_id.as_str() == fx.session_id
                        && e.stage() == Stage::Hibernating
                        && e.wake_error.is_some()
                });
            let alt = fx.server.display(fx.agent_pane.raw(), "#{alternate_on}");
            let screen = fx
                .server
                .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()]);
            if returned && alt == "1" && screen.contains("Claude refused:") {
                break screen;
            }
            assert!(
                Instant::now() < deadline,
                "failed wake #{attempt} did not return to alternate screen with error block \
                 (alt={alt:?}):\n{screen}"
            );
            thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(
            err_screen
                .matches("Claude refused: \"login expired\"")
                .count(),
            1,
            "failed wake #{attempt} must show a single replacing error block:\n{err_screen}"
        );
        assert!(
            err_screen.contains(&format!(
                "Stay here to try again in {attempt}m, or press any key."
            )),
            "failed wake #{attempt} missing retry hint:\n{err_screen}"
        );
        assert!(
            !err_screen.contains("rimz: wake resume failed")
                && !err_screen.contains("rimz: last wake failed"),
            "failed wake #{attempt} must not leak legacy stderr lines:\n{err_screen}"
        );
    }

    std::fs::remove_file(&fx.refuse_file).unwrap();

    // 3. A successful wake leaves the alternate screen, draws the waking block on the main
    // screen, and preserves the old provider output in scrollback history.
    let before_starts = start_count(&fx.starts_log);
    assert!(matches!(
        rimz::harness::hibernate::wake_pane(
            &store,
            &fx.agent_pane,
            rimz::harness::hibernate::WakeCause::Command,
        )
        .unwrap(),
        rimz::harness::hibernate::Woken::Resuming { .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let alt = fx.server.display(fx.agent_pane.raw(), "#{alternate_on}");
        let entries = rimz::store::hibernate::read(store.paths());
        if start_count(&fx.starts_log) > before_starts && entries.is_empty() && alt == "0" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "successful wake did not leave alternate screen and resume provider (alt={alt:?}):\n{}",
            fx.server
                .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()])
        );
        thread::sleep(Duration::from_millis(25));
    }
    let main_screen = fx
        .server
        .stdout(&["capture-pane", "-p", "-t", fx.agent_pane.raw()]);
    assert!(
        main_screen.contains("otter is waking")
            && main_screen.contains("resuming its claude session…"),
        "main screen after wake must show the waking block:\n{main_screen}"
    );
    let history = fx
        .server
        .stdout(&["capture-pane", "-p", "-S", "-", "-t", fx.agent_pane.raw()]);
    assert!(
        history.contains("OLD_PROVIDER_FRAME_SENTINEL"),
        "old provider frame must be preserved in scrollback history:\n{history}"
    );
}

#[test]
fn restart_while_provisional_then_hibernate_and_wake_resumes_provider() {
    let Some(fx) = spawn_hibernate_fixture(ShimOptions {
        complete_turn: true,
        start_provisional: true,
        ..Default::default()
    }) else {
        return;
    };
    let store = fx.env.store();

    // Disarm skip-start-hook so the restarted agent registers and completes a turn.
    std::fs::remove_file(&fx.skip_start_hook_file).unwrap();
    fx.rimz()
        .args(["--mux", "tmux", "agents", "restart", &fx.handle])
        .assert_success_within_timeout("restart provisional agent");

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        fx.env.drain_hooks();
        let in_place =
            rimz::proc::process_liveness(fx.wrapper_pid, None) == rimz::proc::ProcessLiveness::Live;
        let ready = store.snapshot_cached().unwrap().agents.iter().any(|a| {
            a.agent_id.as_str() == fx.session_id
                && a.epoch == 1
                && a.turn_ended_at.is_some()
                && matches!(a.status, AgentStatus::Idle | AgentStatus::Success)
        });
        if in_place && ready {
            break;
        }
        if Instant::now() >= deadline {
            let starts = std::fs::read_to_string(&fx.starts_log)
                .unwrap_or_else(|err| format!("<unreadable: {err}>"));
            let panes = fx.server.stdout(&[
                "list-panes",
                "-s",
                "-t",
                &fx.workspace.session_name,
                "-F",
                "#{pane_id}",
            ]);
            let captures: Vec<String> = panes
                .lines()
                .filter(|pane| !pane.is_empty())
                .map(|pane| {
                    let body = fx
                        .server
                        .stdout(&["capture-pane", "-p", "-S", "-", "-t", pane]);
                    format!("--- pane {pane} ---\n{body}")
                })
                .collect();
            panic!(
                "restarted agent never settled; in_place={in_place}, audit={:?}\nstarts_log:\n{starts}\npanes:\n{}",
                store.audit_rows().unwrap(),
                captures.join("\n"),
            );
        }
        thread::sleep(Duration::from_millis(25));
    }

    assert_eq!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .filter_map(|a| a.pane.as_ref())
            .map(|pane| pane.pane_id.clone())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&fx.agent_pane),
        "the fresh session takes the pane of the one it replaced"
    );

    rimz::mux::focus_anchor::execute_action(
        &fx.server.backend,
        store.runtime_paths(),
        &fx.workspace.session_name,
        fx.control_pane.clone(),
    )
    .unwrap();
    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("hibernate after provisional restart");
    let entry = rimz::store::hibernate::read(store.paths())
        .pop()
        .expect("hibernating entry");
    assert_eq!(entry.stage(), Stage::Hibernating);

    let before_wake = start_count(&fx.starts_log);
    assert_eq!(
        rimz::harness::hibernate::wake_pane(
            &store,
            &entry.pane_id,
            rimz::harness::hibernate::WakeCause::Command,
        )
        .unwrap(),
        rimz::harness::hibernate::Woken::Resuming {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: fx.session_id.clone().into(),
        }
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let entries = rimz::store::hibernate::read(store.paths());
        if let Some(err) = entries.iter().find_map(|e| e.wake_error.as_deref()) {
            panic!("wake failed: {err}");
        }
        if start_count(&fx.starts_log) > before_wake && entries.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "provider did not resume after wake; entries={entries:?}; pane={}",
            fx.server
                .stdout(&["capture-pane", "-p", "-t", entry.pane_id.raw()])
        );
        thread::sleep(Duration::from_millis(25));
    }

    let log = std::fs::read_to_string(&fx.starts_log).unwrap();
    let last_args = log.lines().last().unwrap();
    assert!(
        last_args.contains("--resume") && last_args.contains(&fx.session_id),
        "wake must resume by exact session ID: {last_args}"
    );

    // Wait for the resumed SessionStart hook to drain, then confirm the woken agent keeps
    // its completed-turn clock and can be hibernated again without a new prompt.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        fx.env.drain_hooks();
        let snap = store.snapshot_cached().unwrap();
        let row = snap
            .agents
            .iter()
            .find(|a| a.agent_id.as_str() == fx.session_id)
            .expect("woken agent row");
        if row.resumed_at.is_none()
            && matches!(row.status, AgentStatus::Idle | AgentStatus::Success)
            && row.turn_ended_at.is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "woken agent lost turn_ended_at or never settled: status={:?} resumed_at={:?} turn_ended_at={:?}",
            row.status,
            row.resumed_at,
            row.turn_ended_at
        );
        thread::sleep(Duration::from_millis(25));
    }

    fx.rimz()
        .args(["--mux", "tmux", "agents", "hibernate", &fx.handle])
        .assert_success_within_timeout("re-hibernate after wake without a new prompt");
}
