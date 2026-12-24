use std::collections::BTreeSet;

use crate::ids::AgentSessionId;

const CODEX_BINARY_MARKER: &str = "codex";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexProcessRole {
    Interactive,
    Service,
    Other,
}

pub(super) fn codex_daemon_pids() -> BTreeSet<u32> {
    crate::proc::list_processes()
        .into_iter()
        .filter(|process| is_codex_daemon_cmdline(&process.cmdline))
        .map(|process| process.pid)
        .collect()
}

pub(super) fn pid_is_codex_daemon(pid: u32) -> bool {
    crate::proc::cmdline(pid).is_some_and(|cmdline| is_codex_daemon_cmdline(&cmdline))
}

fn is_codex_daemon_cmdline(cmdline: &str) -> bool {
    codex_process_role(cmdline) == CodexProcessRole::Service
}

pub(super) fn codex_resumed_session_id_from_cmdline(cmdline: &str) -> Option<AgentSessionId> {
    if codex_process_role(cmdline) != CodexProcessRole::Interactive {
        return None;
    }
    let info = crate::proc::command::effective_program_info(cmdline);
    if info.from_exec_wrapper {
        return None;
    }
    let mut tokens = cmdline
        .split_whitespace()
        .skip_while(|token| {
            !token
                .as_bytes()
                .as_ptr_range()
                .contains(&info.program.as_ptr())
        })
        .skip(1);
    if tokens.next() != Some("resume") {
        return None;
    }
    tokens
        .next()
        .filter(|id| !id.starts_with('-'))
        .map(AgentSessionId::from)
}

pub(super) fn is_interactive_process(cmdline: &str) -> bool {
    codex_process_role(cmdline) == CodexProcessRole::Interactive
}

fn codex_process_role(cmdline: &str) -> CodexProcessRole {
    if crate::pane::command_is_host(cmdline) && !crate::pane::command_is_claude_host(cmdline) {
        return CodexProcessRole::Service;
    }
    let program = crate::proc::command::effective_program_info(cmdline).program;
    if crate::agents::program_names_kind(
        crate::proc::command::basename(program),
        CODEX_BINARY_MARKER,
    ) {
        CodexProcessRole::Interactive
    } else {
        CodexProcessRole::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_daemon_cmdline_matches_the_app_server_surface() {
        assert!(is_codex_daemon_cmdline(
            "/home/u/.codex/packages/standalone/current/codex app-server"
        ));
        assert!(is_codex_daemon_cmdline("codex remote-control start"));
        assert!(is_codex_daemon_cmdline(
            "node /opt/@openai/codex/bin/codex.js app-server"
        ));
    }

    #[test]
    fn codex_daemon_cmdline_rejects_a_plain_session_or_other_server() {
        assert!(!is_codex_daemon_cmdline("codex"));
        assert!(!is_codex_daemon_cmdline("codex --no-daemon"));
        assert!(!is_codex_daemon_cmdline("codex --model gpt-5.5"));
        assert!(!is_codex_daemon_cmdline("some-other app-server"));
    }

    #[test]
    fn codex_cli_cmdline_matches_bare_cli_not_daemon() {
        assert!(is_interactive_process("codex"));
        assert!(is_interactive_process("codex --no-daemon"));
        assert!(is_interactive_process("codex --model gpt-5.5"));
        assert!(is_interactive_process("node /usr/bin/codex"));
        assert!(is_interactive_process("codex-aarch64-apple-darwin"));
        assert!(!is_interactive_process("codex app-server"));
        assert!(!is_interactive_process("codex remote-control start"));
        assert!(!is_interactive_process(
            "rimz codex app-server serve --workspace-id w"
        ));
        assert!(!is_interactive_process("zsh"));
        assert!(!is_interactive_process(
            "rust-code-analysis-cli -m -l rust -O json -o /tmp/out -p crates/rimz/src/agents/codex/mod.rs"
        ));
        assert!(!is_interactive_process("sudo npm install -g @openai/codex"));
    }

    #[test]
    fn codex_resume_cmdline_yields_session_id() {
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex resume sess-1 --no-daemon").as_deref(),
            Some("sess-1")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex resume 019ea276").as_deref(),
            Some("019ea276")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline(
                "codex resume sess-1 --no-daemon -c tui.question_esc_back=false -- continue"
            )
            .as_deref(),
            Some("sess-1")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex-aarch64-apple-darwin resume 019ea276")
                .as_deref(),
            Some("019ea276")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("node /usr/bin/codex resume sess-2").as_deref(),
            Some("sess-2")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex --model gpt-5 resume sess"),
            None
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex app-server resume sess"),
            None
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("env CODEX_HOME=/x/codex codex resume sess-3")
                .as_deref(),
            Some("sess-3")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("sudo -u codex codex resume sess-4").as_deref(),
            Some("sess-4")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex resume --last"),
            None
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline(
                "codex resume --no-daemon -c tui.question_esc_back=false"
            ),
            None
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("codex resume sess-1 -- it's broken").as_deref(),
            Some("sess-1")
        );
        assert_eq!(
            codex_resumed_session_id_from_cmdline("rimz agents exec codex resume sess-5"),
            None
        );
    }
}
