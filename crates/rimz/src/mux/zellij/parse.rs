use std::collections::BTreeSet;

use crate::ids::{MuxClientId, MuxName, PaneId};
use crate::mux::{ClientPresence, ClientView, MuxErr, SessionLiveness};
use crate::pane::ClientPaneView;

pub(super) fn is_transient_list_reply(stdout: &[u8]) -> bool {
    !matches!(
        serde_json::from_slice::<serde_json::Value>(stdout),
        Ok(serde_json::Value::Array(_))
    )
}

pub(super) fn is_session_not_found(stream: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stream);
    let Some(first) = text.lines().next() else {
        return false;
    };
    let clean = strip_ansi(first);
    let clean = clean.trim_start();
    (clean.starts_with("Session '") && clean.contains("' not found"))
        || clean == "There is no active session!"
}

pub(super) fn is_no_active_sessions(stream: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stream);
    let Some(first) = text.lines().next() else {
        return false;
    };
    let clean = strip_ansi(first);
    let clean = clean.trim();
    clean == "No active zellij sessions found." || clean == "There is no active session!"
}

pub(super) fn classify_session_not_found(err: MuxErr, session: &str) -> MuxErr {
    match err {
        MuxErr::Command { ref stderr, .. } if is_session_not_found(stderr.as_bytes()) => {
            MuxErr::SessionNotFound {
                session: session.to_owned(),
            }
        }
        _ => err,
    }
}

pub(super) fn session_state_from_line(line: &str, name: &str) -> Option<SessionLiveness> {
    let clean = strip_ansi(line);
    let trimmed = clean.trim_start();
    let (session, rest) = trimmed
        .split_once(char::is_whitespace)
        .unwrap_or((trimmed, ""));
    if session.is_empty() || session != name {
        return None;
    }
    Some(if rest.contains("EXITED") {
        SessionLiveness::Exited
    } else {
        SessionLiveness::Live
    })
}

pub(super) fn live_session_name_from_line(line: &str) -> Option<String> {
    let clean = strip_ansi(line);
    let name = clean.split_whitespace().next()?;
    matches!(
        session_state_from_line(&clean, name),
        Some(SessionLiveness::Live)
    )
    .then(|| name.to_owned())
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if let Some('[') = chars.next() {
                for ch in chars.by_ref() {
                    if matches!(ch, '\x40'..='\x7e') {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn parse_client_view(
    stdout: &[u8],
    mut input_ms: impl FnMut(u32) -> Option<u64>,
) -> Option<ClientView> {
    let mut has_header = false;
    let mut client_ids = BTreeSet::new();
    let mut clients = Vec::new();
    let mut viewed_panes = Vec::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        let clean = strip_ansi(line);
        let mut cols = clean.split_whitespace();
        let Some(raw_client) = cols.next() else {
            continue;
        };
        if raw_client == "CLIENT_ID" {
            has_header = true;
            continue;
        }
        let Some(raw_pane) = cols.next() else {
            continue;
        };
        let Ok(client_id) = raw_client.parse::<u32>() else {
            continue;
        };
        client_ids.insert(client_id);
        if !raw_pane.starts_with("terminal_") && !raw_pane.starts_with("plugin_") {
            continue;
        }
        let pane_id = PaneId::from_parts(MuxName::Zellij, raw_pane);
        clients.push(ClientPaneView {
            client_id: MuxClientId::Zellij(client_id),
            pane_id: pane_id.clone(),
        });
        if raw_pane.starts_with("terminal_") && !viewed_panes.iter().any(|known| known == &pane_id)
        {
            viewed_panes.push(pane_id);
        }
    }
    clients.sort();
    clients.dedup();
    has_header.then_some(ClientView {
        clients,
        viewed_panes,
        presence: ClientPresence {
            human_clients: client_ids.len(),
            client_modes: Default::default(),
            client_input_ms: client_ids
                .into_iter()
                .filter_map(|id| Some((MuxClientId::Zellij(id), input_ms(id)?)))
                .collect(),
            ..Default::default()
        },
    })
}

pub(super) fn terminal_client_ids(view: &ClientView) -> BTreeSet<u32> {
    view.clients
        .iter()
        .filter(|client| client.pane_id.raw().starts_with("terminal_"))
        .filter_map(|client| match &client.client_id {
            MuxClientId::Zellij(id) => Some(*id),
            MuxClientId::Tmux(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ids::{MuxName, PaneId};
    use crate::mux::MuxErr;

    #[test]
    fn parse_client_view_rejects_foreign_replies() {
        let replies: &[&[u8]] = &[
            b"",
            b" \n\t ",
            b"[]",
            b"[{\"id\":0}]",
            b"terminal_12\n",
            b"7\n",
            b"Session 'missing-room' not found. The following sessions are active:\n",
            b"1 terminal_12 work\n",
        ];
        let accepted = replies
            .iter()
            .filter(|reply| parse_client_view(reply, |_| None).is_some())
            .map(|reply| String::from_utf8_lossy(reply))
            .collect::<Vec<_>>();
        assert!(
            accepted.is_empty(),
            "foreign replies accepted: {accepted:?}"
        );
    }

    #[test]
    fn parse_client_view_accepts_header_only_listings() {
        for reply in [
            &b"CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n"[..],
            &b"\x1b[32;1mCLIENT_ID\x1b[m ZELLIJ_PANE_ID RUNNING_COMMAND\n"[..],
        ] {
            let view =
                parse_client_view(reply, |_| None).expect("a header-only listing is genuine");
            assert_eq!(view.presence.human_clients, 0);
            assert!(view.clients.is_empty());
            assert!(view.viewed_panes.is_empty());
        }
    }

    #[test]
    fn terminal_client_ids_reads_terminals_and_skips_noise() {
        let output = b"CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n\
                       1         terminal_30    codex\n\
                       2         terminal_30    codex\n\
                       3         terminal_4     claude\n\
                       4         plugin_2       rimz-presence-zellij\n\
                       5         -              unknown\n\
                       action    terminal_9     unknown\n";
        assert_eq!(
            terminal_client_ids(&parse_client_view(output, |_| None).unwrap()),
            BTreeSet::from([1, 2, 3])
        );

        assert!(
            terminal_client_ids(
                &parse_client_view(b"\x1b[32;1mCLIENT_ID\x1b[m ZELLIJ_PANE_ID\n", |_| None)
                    .unwrap()
            )
            .is_empty()
        );
    }

    #[test]
    fn parse_client_view_retains_client_identity_and_plugin_views() {
        let view = parse_client_view(
            b"CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n\
              1 terminal_30 codex\n\
              2 terminal_30 codex\n\
              3 plugin_2 rimz-presence-zellij\n\
              4 - unknown\n",
            |_| None,
        )
        .unwrap();

        assert_eq!(
            view.viewed_panes,
            vec![PaneId::from_parts(MuxName::Zellij, "terminal_30")],
        );
        assert_eq!(
            view.clients,
            vec![
                ClientPaneView {
                    client_id: MuxClientId::Zellij(1),
                    pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_30"),
                },
                ClientPaneView {
                    client_id: MuxClientId::Zellij(2),
                    pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_30"),
                },
                ClientPaneView {
                    client_id: MuxClientId::Zellij(3),
                    pane_id: PaneId::from_parts(MuxName::Zellij, "plugin_2"),
                },
            ],
        );
        assert_eq!(view.presence.human_clients, 4);
    }

    #[test]
    fn transient_empty_detects_blank_list_panes_output() {
        assert!(is_transient_list_reply(b""));
        assert!(is_transient_list_reply(b"  \n\t"));
        assert!(!is_transient_list_reply(b"[]"));
        assert!(!is_transient_list_reply(b"[{\"id\":0}]"));
    }

    #[test]
    fn foreign_action_replies_are_transient() {
        for reply in [b"1".as_slice(), b"{}", b"another action's banner"] {
            assert!(is_transient_list_reply(reply), "{reply:?}");
        }
    }

    #[test]
    fn invalid_array_elements_are_not_transient() {
        assert!(!is_transient_list_reply(b"[{}]"));
        assert!(serde_json::from_slice::<Vec<super::super::backend::RawTab>>(b"[{}]").is_err());
    }

    #[test]
    fn session_not_found_detects_action_banner_and_rejects_real_output() {
        let banner = b"Session 'rimz-rimz-f89e49' not found. The following sessions are active:\n\
                       \x1b[32;1mrimz-project-123456\x1b[m [Created 6m ago]\n";
        assert!(is_session_not_found(banner));
        assert!(is_session_not_found(
            b"Session 'rimz-rimz-f89e49' not found. The following sessions are active:\n"
        ));
        assert!(is_session_not_found(b"There is no active session!\n"));

        assert!(!is_session_not_found(b"[{\"id\":0}]"));
        assert!(!is_session_not_found(b"rimzd\nTab #2\n#start\n"));
        assert!(!is_session_not_found(b""));
        assert!(!is_session_not_found(b"  \n\t"));
    }

    #[test]
    fn no_active_sessions_detects_zellij_list_sessions_banner() {
        assert!(is_no_active_sessions(b"No active zellij sessions found.\n"));
        assert!(is_no_active_sessions(b"There is no active session!\n"));
        assert!(is_no_active_sessions(
            b"\x1b[31mNo active zellij sessions found.\x1b[m\n"
        ));

        assert!(!is_no_active_sessions(b"rimz-project [Created 6m ago]\n"));
        assert!(!is_no_active_sessions(b"permission denied\n"));
    }

    #[test]
    fn classify_session_not_found_maps_command_banner() {
        let err = MuxErr::Command {
            program: "zellij".to_owned(),
            args: format!(
                "--session missing-room action {}",
                concat!("list", "-panes")
            ),
            stderr: "Session 'missing-room' not found. The following sessions are active:\n\
                     rimz-other [Created 6m ago]\n"
                .to_owned(),
        };

        assert!(matches!(
            classify_session_not_found(err, "missing-room"),
            MuxErr::SessionNotFound { ref session } if session == "missing-room"
        ));
    }

    #[test]
    fn classify_session_not_found_preserves_unrelated_errors() {
        let err = classify_session_not_found(
            MuxErr::Command {
                program: "zellij".to_owned(),
                args: format!("action {}", concat!("list", "-panes")),
                stderr: "permission denied".to_owned(),
            },
            "missing-room",
        );
        assert!(matches!(err, MuxErr::Command { ref stderr, .. } if stderr == "permission denied"));

        let err = classify_session_not_found(
            MuxErr::Timeout {
                program: "zellij".to_owned(),
                args: format!("action {}", concat!("list", "-panes")),
                timeout: Duration::from_secs(8),
            },
            "missing-room",
        );
        assert!(
            matches!(err, MuxErr::Timeout { timeout, .. } if timeout == Duration::from_secs(8))
        );
    }

    #[test]
    fn session_state_classifies_list_sessions_lines() {
        assert_eq!(
            session_state_from_line("rimz-query-engine [Created 6m ago]", "rimz-query-engine"),
            Some(SessionLiveness::Live),
        );
        assert_eq!(
            session_state_from_line(
                "rimz-query-engine [Created 6m ago] (EXITED - attach to resurrect)",
                "rimz-query-engine",
            ),
            Some(SessionLiveness::Exited),
        );
        assert_eq!(
            session_state_from_line(
                "\x1b[32;1mrimz-query-engine\x1b[m [Created ago] (\x1b[31;1mEXITED\x1b[m - resurrect)",
                "rimz-query-engine",
            ),
            Some(SessionLiveness::Exited),
        );
        assert_eq!(
            session_state_from_line("other [Created 6m ago]", "rimz-query-engine"),
            None,
        );
        assert_eq!(
            live_session_name_from_line("rimz-query-engine [Created 6m ago]"),
            Some("rimz-query-engine".to_owned()),
        );
        assert_eq!(
            live_session_name_from_line(
                "rimz-query-engine [Created 6m ago] (EXITED - attach to resurrect)",
            ),
            None,
        );
    }

    #[test]
    fn session_state_ignores_exited_substring_inside_session_name() {
        let states = [
            (
                "EXITED live",
                session_state_from_line("EXITED [Created 6m ago]", "EXITED"),
                Some(SessionLiveness::Live),
            ),
            (
                "EXITED exited",
                session_state_from_line(
                    "EXITED [Created 6m ago] (EXITED - attach to resurrect)",
                    "EXITED",
                ),
                Some(SessionLiveness::Exited),
            ),
            (
                "EXITED bare",
                session_state_from_line("EXITED", "EXITED"),
                Some(SessionLiveness::Live),
            ),
            (
                "substring live",
                session_state_from_line("rimz-EXITED-room [Created 6m ago]", "rimz-EXITED-room"),
                Some(SessionLiveness::Live),
            ),
            (
                "substring ansi live",
                session_state_from_line(
                    "\x1b[32;1mrimz-EXITED-room\x1b[m [Created 6m ago]",
                    "rimz-EXITED-room",
                ),
                Some(SessionLiveness::Live),
            ),
            (
                "substring ansi exited",
                session_state_from_line(
                    "\x1b[32;1mrimz-EXITED-room\x1b[m [Created 6m ago] (\x1b[31;1mEXITED\x1b[m - resurrect)",
                    "rimz-EXITED-room",
                ),
                Some(SessionLiveness::Exited),
            ),
        ];
        let actual: Vec<_> = states
            .iter()
            .map(|(label, got, _)| (*label, *got))
            .collect();
        let expected: Vec<_> = states
            .iter()
            .map(|(label, _, want)| (*label, *want))
            .collect();
        assert_eq!(actual, expected);

        assert_eq!(
            live_session_name_from_line("EXITED [Created 6m ago]"),
            Some("EXITED".to_owned()),
        );
        assert_eq!(
            live_session_name_from_line("rimz-EXITED-room [Created 6m ago]"),
            Some("rimz-EXITED-room".to_owned()),
        );
        assert_eq!(
            live_session_name_from_line("EXITED [Created 6m ago] (EXITED - attach to resurrect)"),
            None,
        );
    }
}
