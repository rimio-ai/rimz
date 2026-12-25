use jiff::Timestamp;

use super::row::{ProcessCard, ProcessState, RowCard, SidebarRow};
use crate::agents::registry::command_agent_kind;
use crate::pane::PaneRef;
use crate::proc::command::{
    basename, command_program_basename, effective_argv, effective_program_info, program_label,
    rimz_exec_worktree_path,
};

pub(super) fn pane_command_is_known(pane: &PaneRef) -> bool {
    display_command(pane).is_some()
}

pub(crate) fn pane_worktree_path(pane: &PaneRef) -> Option<&str> {
    pane.cwd
        .as_deref()
        .filter(|cwd| !cwd.is_empty())
        .or_else(|| {
            pane.spawn_command
                .as_deref()
                .and_then(rimz_exec_worktree_path)
        })
        .or_else(|| pane.command.as_deref().and_then(rimz_exec_worktree_path))
}

pub(super) fn row_from_process(pane: &PaneRef, now: Timestamp) -> SidebarRow {
    let command = display_command(pane);
    let launch_plumbing = pane.pane_id.mux() == crate::MuxName::Tmux
        && pane
            .foreground_cmdline
            .as_deref()
            .or(command)
            .is_some_and(|command| {
                let program = crate::proc::command::effective_program_info(command);
                crate::pane::command_is_launch_chrome(command)
                    || (crate::proc::command::basename(program.root_program) == "rimz"
                        && program.program != program.root_program)
            });
    let elevated = pane.elevated_agent.as_ref();
    let program = elevated
        .map(|agent| agent.kind.as_str().to_owned())
        .or_else(|| {
            pane.hosted_agent_kind
                .as_ref()
                .and_then(|kind| crate::agents::spec_by_kind(kind.as_str()))
                .map(|definition| definition.kind.to_owned())
        })
        .or_else(|| command.map(program_label))
        .unwrap_or_else(|| "process".to_owned());
    let state = if elevated.is_some() || launch_plumbing {
        ProcessState::Idle
    } else if pane
        .foreground_cmdline
        .as_deref()
        .or(command)
        .is_some_and(process_is_active)
    {
        ProcessState::Busy
    } else {
        ProcessState::Idle
    };
    let name = if elevated.is_some() {
        program.clone()
    } else if state.is_busy() || launch_plumbing {
        pane.pane_pid
            .and_then(crate::proc::comm)
            .or_else(|| {
                pane.spawn_command
                    .as_deref()
                    .filter(|_| launch_plumbing)
                    .map(program_label)
            })
            .unwrap_or_else(|| program.clone())
    } else {
        program.clone()
    };
    let command_detail = pane
        .foreground_cmdline
        .as_deref()
        .or(command)
        .filter(|_| state.is_busy() || elevated.is_some())
        .map(command_program_basename)
        .filter(|full| *full != name);
    let worktree_path = pane_worktree_path(pane).map(ToOwned::to_owned);
    let foreign_user = elevated.map(|agent| uid_marker(agent.uid));
    pane_row(
        pane,
        name,
        worktree_path,
        None,
        now,
        RowCard::Process(ProcessCard {
            not_tracked: None,
            state,
            command_detail,
            foreign_user,
            rss_kb: None,
            cpu_pct: None,
            io_bps: None,
        }),
    )
}

pub(super) fn pane_row(
    pane: &PaneRef,
    name: String,
    worktree_path: Option<String>,
    lane: Option<crate::ids::Lane>,
    now: Timestamp,
    card: RowCard,
) -> SidebarRow {
    SidebarRow {
        id: pane.pane_id.to_string(),
        name,
        pane: Some(pane.clone()),
        worktree_path,
        checkout: None,
        worktree_branch: None,
        channel: lane
            .as_ref()
            .and_then(crate::ids::Lane::pin_name)
            .map(Into::into),
        lane,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: pane
            .pane_process_start
            .or_else(|| {
                let ms = i64::try_from(pane.first_seen_at_ms?).ok()?;
                Timestamp::from_millisecond(ms).ok()
            })
            .unwrap_or(now),
        card,
    }
}

pub fn pane_agent_kind(pane: &PaneRef) -> Option<&'static str> {
    pane.command
        .as_deref()
        .and_then(command_agent_kind)
        .or_else(|| {
            pane.hosted_agent_kind
                .as_ref()
                .and_then(|kind| crate::agents::spec_by_kind(kind.as_str()))
                .map(|definition| definition.kind)
        })
        .or_else(|| {
            pane.spawn_command
                .as_deref()
                .filter(|_| {
                    crate::proc::command::spawn_command_names_live_root(
                        pane.command.as_deref(),
                        pane.spawn_command.as_deref(),
                    )
                })
                .and_then(command_agent_kind)
        })
}

fn display_command(pane: &PaneRef) -> Option<&str> {
    pane.command
        .as_deref()
        .filter(|command| !command.is_empty())
        .or_else(|| {
            pane.spawn_command
                .as_deref()
                .filter(|command| !command.is_empty())
        })
}

fn uid_marker(uid: u32) -> String {
    crate::proc::user_name(uid)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("#{uid}"))
}

pub(crate) fn process_is_active(command: &str) -> bool {
    if command_agent_kind(command).is_some() {
        return false;
    }
    const SHELLS: &[&str] = &[
        "zsh", "bash", "fish", "sh", "dash", "ksh", "csh", "tcsh", "nu", "pwsh", "xonsh",
    ];
    const IDLE: &[&str] = &[
        "node", "vim", "nvim", "vi", "nano", "emacs", "helix", "hx", "less", "more", "most", "man",
        "top", "htop", "btop", "btm", "atop", "lazygit", "gitui", "tig", "k9s",
    ];
    let info = effective_program_info(command);
    let label = basename(info.program);
    if SHELLS.contains(&label) {
        if info.from_exec_wrapper || info.root_program != info.program {
            return true;
        }
        return effective_argv(command)
            .words
            .first()
            .is_some_and(|word| *word != info.program && !word.trim().is_empty());
    }
    !IDLE.contains(&label)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::store::snapshot::testkit::*;

    #[test]
    fn tmux_launch_plumbing_keeps_the_shell_row_idle_without_details() {
        let cases = [
            ("rimz agents plain", ProcessState::Idle, None),
            ("rimz agents launch plain", ProcessState::Idle, None),
            (
                "rimz agents exec claude --request-file /request",
                ProcessState::Idle,
                None,
            ),
            (
                "rimz agents exec claude --request-file /request --supervise /park",
                ProcessState::Idle,
                None,
            ),
            (
                "rimz loop fire sync-repo-rimz",
                ProcessState::Busy,
                Some("rimz loop fire sync-repo-rimz"),
            ),
            (
                "rimz agents logs -f @coder",
                ProcessState::Busy,
                Some("rimz agents logs -f @coder"),
            ),
            (
                "rimz agents list",
                ProcessState::Busy,
                Some("rimz agents list"),
            ),
        ];
        let actual = cases.map(|(command, _, _)| {
            let mut pane = pane("%1", "rimz", "/repo");
            pane.spawn_command = Some("bash".to_owned());
            pane.foreground_cmdline = Some(command.to_owned());
            let row = row_from_process(&pane, Timestamp::now());
            assert_eq!(row.pane.as_ref().unwrap(), &pane);
            (
                row.name.clone(),
                row.process_state().unwrap(),
                row.as_process().unwrap().command_detail.clone(),
            )
        });
        assert_eq!(
            actual,
            cases.map(|(_, state, detail)| (
                (if state == ProcessState::Idle {
                    "bash"
                } else {
                    "rimz"
                })
                .to_owned(),
                state,
                detail.map(ToOwned::to_owned)
            ))
        );
    }

    #[test]
    fn process_activity_follows_the_real_program() {
        assert!(process_is_active("sudo npm install -g @openai/codex"));
        assert!(process_is_active("cargo build --release"));
        assert!(process_is_active("sh -c 'cd /repo && cargo build'"));
        assert!(process_is_active("sh -c cargo build && echo ok"));
        assert!(process_is_active("env RUST_LOG=debug cargo build"));
        assert!(!process_is_active("env X=1 sh -c 'node /usr/bin/codex'"));
        assert!(!process_is_active("sh -c 'exec nvim src/main.rs'"));
        assert!(!process_is_active("codex"));
        assert!(!process_is_active("sudo codex"));
        assert!(!process_is_active("zsh"));
        assert!(!process_is_active("nvim src/main.rs"));
    }

    #[test]
    fn shell_running_script_reads_active_while_interactive_shell_stays_idle() {
        for active in [
            "bash build.sh",
            "/bin/bash ./build.sh",
            "bash -e build.sh arg1",
            "bash -euo pipefail ./build.sh",
            "bash --rcfile /tmp/rc build.sh",
            "bash -- -weird.sh",
            "bash ./bash",
            "env FOO=1 bash build.sh",
            "sudo -u root /bin/bash ./build.sh",
            "sh -c 'cd /repo && bash build.sh'",
            "sh script.sh -c cargo",
            "sh -c 'while true; do sleep 1; done'",
            "sh -c '(cd /repo && cargo build)'",
            "sh -c '{ cargo build; }'",
            "sh -c 'if [ -f x ]; then cargo build; fi'",
            "zsh build.zsh",
            "zsh --emulate sh build.sh",
            "zsh -b -weird.zsh",
            "dash build.sh",
            "fish build.fish",
            "fish -C 'set -g x 1' build.fish",
            "fish -P build.fish",
            "fish --features qmark-noglob build.fish",
            "ksh build.ksh",
            "ksh -c 'sleep 10'",
            "csh build.csh",
            "tcsh build.tcsh",
            "tcsh -b -weird.tcsh",
            "nu build.nu",
            "nu -e 'use x' build.nu",
            "nu -c 'sleep 10sec'",
            "nu --commands 'sleep 10sec'",
            "nu --log-include nu_cli -- build.nu",
            "pwsh build.ps1",
            "pwsh -File build.ps1",
            "pwsh -WindowStyle Hidden -File build.ps1",
            "pwsh -Command 'Start-Sleep 10'",
            "pwsh -EncodedCommand ZQBjAGgAbwA=",
            "pwsh -cwa 'echo $args' foo",
            "xonsh build.xsh",
            "xonsh --rc /tmp/a.xsh -- build.xsh",
            "node /tmp/bash",
        ] {
            assert!(process_is_active(active), "expected active: {active}");
        }

        for idle in [
            "bash",
            "/bin/bash",
            "bash -l",
            "zsh -i",
            "zsh --emulate sh",
            "zsh -b",
            "fish --login",
            "bash --noprofile --norc",
            "bash --",
            "bash --rcfile /tmp/nix-shell/rc",
            "bash --init-file /tmp/init.sh",
            "bash -o vi",
            "bash +o emacs",
            "bash -O extglob",
            "bash -euo pipefail",
            "zsh -o INTERACTIVE_COMMENTS",
            "sh -o errexit",
            "fish -C 'set -g fish_greeting'",
            "fish --init-command 'echo hi'",
            "fish -d 3",
            "fish --features qmark-noglob",
            "fish -o /tmp/fish.log",
            "fish -p /tmp/fish.prof",
            "fish --profile-startup /tmp/fish.start",
            "fish -D 5",
            "ksh",
            "ksh -l",
            "ksh -o vi",
            "ksh -T /dev/pts/3",
            "csh -l",
            "tcsh -l",
            "tcsh -b",
            "nu -l",
            "nu -e 'ls'",
            "nu --execute 'use x'",
            "nu -t 4",
            "nu --threads 4",
            "nu --config /tmp/c.nu",
            "nu --config-home /tmp/nu",
            "nu --error-style plain",
            "nu --log-file /tmp/nu.log",
            "nu --log-include nu_cli nu_engine",
            "nu --plugins /tmp/p.nu",
            "pwsh -NoLogo",
            "pwsh -WorkingDirectory /repo",
            "pwsh -NoExit -Command 'Import-Module foo'",
            "pwsh -NoExit -File profile.ps1",
            "pwsh -NoLogo -NoExit -WindowStyle Hidden",
            "pwsh -noe -c 'echo hi'",
            "pwsh -NoLogo -WindowStyle Hidden",
            "pwsh -InputFormat Text -OutputFormat XML -CustomPipeName mypipe",
            "pwsh -if Text -of XML -wd /repo -ep Bypass",
            "xonsh --rc /tmp/rc.xsh",
            "xonsh --rc /tmp/a.xsh /tmp/b.xsh",
            "xonsh -st prompt_toolkit",
            "xonsh --shell-type readline",
            "sh -c ''",
            "sh -c '   '",
            "sh -c",
            "sh -c 'exec zsh'",
            "sh -c 'cd /repo && bash --rcfile /tmp/rc'",
            "env X=1 bash",
            "sudo zsh -l",
        ] {
            assert!(!process_is_active(idle), "expected idle: {idle}");
        }

        let mut tmux_script = pane("%11", "bash", "/repo");
        tmux_script.foreground_cmdline = Some("/bin/bash ./build.sh".to_owned());
        let tmux_row = row_from_process(&tmux_script, Timestamp::now());
        assert_eq!(tmux_row.name, "bash");
        assert_eq!(tmux_row.process_state(), Some(ProcessState::Busy));
        assert_eq!(
            tmux_row.as_process().unwrap().command_detail.as_deref(),
            Some("bash ./build.sh")
        );

        let zellij_row = row_from_process(&pane("%12", "bash build.sh", "/repo"), Timestamp::now());
        assert_eq!(zellij_row.name, "bash");
        assert_eq!(zellij_row.process_state(), Some(ProcessState::Busy));
        assert_eq!(
            zellij_row.as_process().unwrap().command_detail.as_deref(),
            Some("bash build.sh")
        );

        let mut tmux_rcfile = pane("%13", "bash", "/repo");
        tmux_rcfile.foreground_cmdline = Some("/bin/bash --rcfile /tmp/nix-shell/rc".to_owned());
        let rcfile_row = row_from_process(&tmux_rcfile, Timestamp::now());
        assert_eq!(rcfile_row.name, "bash");
        assert_eq!(rcfile_row.process_state(), Some(ProcessState::Idle));
        assert_eq!(rcfile_row.as_process().unwrap().command_detail, None);
    }

    #[test]
    fn pane_agent_kind_drops_birth_identity_after_the_root_returns_to_shell() {
        let mut pane = pane("%1", "zsh", "/repo");
        pane.spawn_command = Some("/bin/rimz agents exec claude --worktree-path /repo".to_owned());

        assert_eq!(pane_agent_kind(&pane), None);
        pane.command = Some("rimz".to_owned());
        assert_eq!(pane_agent_kind(&pane), Some("claude"));
        pane.command = None;
        assert_eq!(pane_agent_kind(&pane), Some("claude"));
    }

    #[test]
    fn process_row_carries_the_full_command_only_when_active() {
        let active = row_from_process(
            &pane("%1", "sudo npm install -g @openai/codex", "/repo"),
            Timestamp::now(),
        );
        assert!(active.is_process());
        assert_eq!(active.name, "npm");
        assert_eq!(active.process_state(), Some(ProcessState::Busy));
        assert_eq!(
            active
                .as_process()
                .and_then(|process| process.command_detail.as_deref()),
            Some("sudo npm install -g @openai/codex")
        );

        let path_active = row_from_process(
            &pane("%5", "target/debug/xtask install-dev", "/repo"),
            Timestamp::now(),
        );
        assert_eq!(path_active.name, "xtask");
        assert_eq!(
            path_active
                .as_process()
                .and_then(|process| process.command_detail.as_deref()),
            Some("target/debug/xtask install-dev")
        );

        let idle = row_from_process(&pane("%2", "zsh", "/repo"), Timestamp::now());
        assert_eq!(idle.name, "zsh");
        assert_eq!(idle.process_state(), Some(ProcessState::Idle));
        assert_eq!(
            idle.as_process()
                .and_then(|process| process.command_detail.as_ref()),
            None
        );

        let bare = row_from_process(&pane("%3", "cargo", "/repo"), Timestamp::now());
        assert_eq!(bare.process_state(), Some(ProcessState::Busy));
        assert_eq!(
            bare.as_process()
                .and_then(|process| process.command_detail.as_ref()),
            None
        );

        let mut enriched = pane("%6", "rimz", "/repo");
        enriched.pane_pid = Some(std::process::id());
        enriched.foreground_cmdline = Some("rimz loop fire sync-repo-rimz".to_owned());
        let owner = crate::proc::comm(std::process::id()).expect("current process name");
        let enriched = row_from_process(&enriched, Timestamp::now());
        assert_eq!(enriched.name, owner);
        assert_eq!(
            enriched
                .as_process()
                .and_then(|process| process.command_detail.as_deref()),
            Some("rimz loop fire sync-repo-rimz")
        );

        let mut wrapped = pane("%10", "sh", "/repo");
        wrapped.foreground_cmdline = Some("sh -c sleep 60; true".to_owned());
        let wrapped = row_from_process(&wrapped, Timestamp::now());
        assert_eq!(wrapped.name, "sh");
        assert_eq!(wrapped.process_state(), Some(ProcessState::Busy));
        assert_eq!(
            wrapped.as_process().unwrap().command_detail.as_deref(),
            Some("sh -c sleep 60; true")
        );

        let spawn_only = row_from_process(
            &crate::pane::PaneRef {
                command: None,
                spawn_command: Some("rimz agents exec codex --worktree-path /repo".to_owned()),
                ..pane("%4", "zsh", "/repo")
            },
            Timestamp::now(),
        );
        assert_eq!(spawn_only.name, "codex");
    }

    #[test]
    fn elevated_agent_marker_relabels_only_the_process_row() {
        let mut pane = pane("%4", "sudo su", "/repo");
        pane.elevated_agent = Some(crate::pane::ElevatedAgent {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            uid: 0,
        });

        let row = row_from_process(&pane, Timestamp::now());

        assert!(row.is_process());
        assert_eq!(row.name, "claude");
        assert_eq!(row.process_state(), Some(ProcessState::Idle));
        let process = row.as_process().expect("process card");
        assert!(
            process
                .foreign_user
                .as_deref()
                .is_some_and(|marker| marker == "root" || marker == "#0"),
            "root should render by name when the platform can resolve it: {process:?}",
        );
        assert_eq!(process.command_detail.as_deref(), Some("sudo su"));
        assert_eq!(
            row.pane.as_ref().and_then(|pane| pane.command.as_deref()),
            Some("sudo su"),
            "the relabel never rewrites pane.command"
        );
    }

    #[test]
    fn hosted_agent_kind_relabels_only_proven_shared_runtime_processes() {
        let mut hosted = pane("%7", "node", "/repo");
        hosted.hosted_agent_kind = Some(crate::ids::AgentKind::new_unchecked("qwen"));
        let hosted = row_from_process(&hosted, Timestamp::now());
        assert!(hosted.is_process());
        assert_eq!(hosted.name, "qwen");
        assert_eq!(hosted.process_state(), Some(ProcessState::Idle));
        assert_eq!(
            hosted
                .pane
                .as_ref()
                .and_then(|pane| pane.command.as_deref()),
            Some("node")
        );

        let bare = row_from_process(&pane("%8", "node", "/repo"), Timestamp::now());
        assert_eq!(bare.name, "node");

        let mut display_only = pane("%9", "node", "/repo");
        display_only.foreground_cmdline =
            Some("node --expose-gc /home/u/.local/lib/qwen-code/lib/cli.js".to_owned());
        let display_only = row_from_process(&display_only, Timestamp::now());
        assert_eq!(display_only.name, "node");
        assert_eq!(display_only.process_state(), Some(ProcessState::Idle));
    }

    #[test]
    fn process_row_activity_prefers_process_start_then_first_seen_then_now() {
        let process_start = ago(120);
        let first_seen = ago(60);
        let now = ago(0);
        let first_seen_ms = u64::try_from(first_seen.as_millisecond()).unwrap();

        let mut with_both = pane("%1", "zsh", "/repo");
        with_both.pane_process_start = Some(process_start);
        with_both.first_seen_at_ms = Some(first_seen_ms);
        assert_eq!(
            row_from_process(&with_both, now).last_activity,
            process_start
        );

        let mut first_seen_only = pane("%2", "zsh", "/repo");
        first_seen_only.pane_process_start = None;
        first_seen_only.first_seen_at_ms = Some(first_seen_ms);
        assert_eq!(
            row_from_process(&first_seen_only, now).last_activity,
            first_seen
        );

        let mut neither = pane("%3", "zsh", "/repo");
        neither.pane_process_start = None;
        neither.first_seen_at_ms = None;
        assert_eq!(row_from_process(&neither, now).last_activity, now);
    }
}
