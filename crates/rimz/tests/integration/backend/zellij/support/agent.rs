use std::path::{Path, PathBuf};

use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};

use crate::common::{Env, write_path_shim};

/// A Claude stand-in that echoes what reaches its pane. Claude reads its tty raw, so the shim
/// turns flow control off: Claude's send-now ends in Ctrl+S, which a cooked tty takes as XOFF
/// and stops the pane's output on.
pub(in crate::backend::zellij) fn write_sleeping_agent_shim(env: &Env, agent: &str) -> PathBuf {
    let dir = env.home_root.join("zellij-agent-bin");
    write_path_shim(
        &dir,
        agent,
        "if [ \"$1\" = --version ]; then printf '2.1.296 (Claude Code)\\n'; exit 0; fi\n\
         stty -ixon 2>/dev/null\n\
         printf ready > \"$RIMZ_TEST_AGENT_READY\"\n\
         trap 'exit 0' HUP TERM INT\n\
         while :; do sleep 1; done",
    );
    dir
}

pub(in crate::backend::zellij) fn zellij_agent_exec_command(
    env: &Env,
    zellij_runtime: &Path,
    agent_bin: &Path,
    ready: &Path,
    action: ExecAction,
) -> Vec<String> {
    let original = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![agent_bin.to_path_buf()];
    paths.extend(std::env::split_paths(&original));
    let path = std::env::join_paths(paths).expect("join PATH");
    let request = ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: rimz::ids::AgentKind::new_unchecked("claude"),
        action,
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
        provider_account: ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: true,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity::default(),
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    };
    let exec = rimz::harness::launch::exec_argv(&env.rimz_bin(), &env.runtime_paths(), &request)
        .expect("exec argv");
    let mut argv = vec![
        "/usr/bin/env".to_owned(),
        format!("RIMZ_HOME={}", env.rimz_home().display()),
        format!("XDG_STATE_HOME={}", env.state_root().display()),
        format!("XDG_RUNTIME_DIR={}", zellij_runtime.display()),
        format!("XDG_CONFIG_HOME={}", env.config_root().display()),
        format!("HOME={}", env.home_root.display()),
        "SHELL=/definitely/not/a/shell".to_owned(),
        format!("PATH={}", path.to_string_lossy()),
        format!("RIMZ_TEST_AGENT_READY={}", ready.display()),
        env.rimz_bin().to_string_lossy().into_owned(),
        "--mux".to_owned(),
        "zellij".to_owned(),
    ];
    argv.extend(exec.into_iter().skip(1));
    argv
}
