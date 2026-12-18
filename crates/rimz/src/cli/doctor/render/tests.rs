use super::*;
use crate::cli::doctor::model::{
    AccountRow, DefinitionWarning, HookRow, Host, IncidentAgent, LastIncident,
    LaunchMiddlewareCheck, LegacySession, LoopTaskRow, LoopTimer, MachineConfigProblem,
    MachineConfigProblemKind, MessageProblemRow, MuxBinaries, MuxLogIssue, OpenCounts,
    OutdatedIntegration, PresenceCommandFailure, PresencePluginRow, PresencePluginStatus,
    PresencePluginTelemetry, PresencePlugins, RemoteAgent, StorageFolderView, StorageRoomView,
    StorageRootView, TmuxCaps, ZellijCaps, ZellijKittyGraphics,
};
use rimz::ids::MuxName;

fn strip(render_one: impl FnOnce(&mut anstream::StripStream<Vec<u8>>) -> io::Result<()>) -> String {
    let mut stream = anstream::StripStream::new(Vec::new());
    render_one(&mut stream).expect("render to in-memory buffer");
    String::from_utf8(stream.into_inner()).expect("utf-8")
}

#[test]
fn empty_dir_merges_only_matching_rows_and_keeps_remedies_in_the_closing_block() {
    use crate::cli::doctor::model::{EmptyDir, EmptyDirCause, EmptyDirRow};
    use crate::cli::folder_trust::{Row, State};
    let row = |login: &str, fix: &str| EmptyDirRow {
        trust: Row {
            kind: "claude",
            login: login.parse().unwrap(),
            state: State::Undecided {
                key: "/empty".into(),
                path: "/claude.json".into(),
                fix: fix.into(),
            },
        },
        profiles: vec!["critic".into(), "newcomer".into()],
        cause: EmptyDirCause::NotGrantable,
    };
    let mut wider = row("wide", "grant explicitly");
    wider.trust.state = State::Undecided {
        key: "/home".into(),
        path: "/claude.json".into(),
        fix: "grant explicitly".into(),
    };
    wider.cause = EmptyDirCause::WiderKey;
    let exact = EmptyDirRow {
        trust: Row {
            kind: "grok",
            login: "default".parse().unwrap(),
            state: State::Undecided {
                key: "/empty".into(),
                path: "/grok/trusted_folders.toml".into(),
                fix: rimz::agents::empty_dir::exact_key_fix("grok"),
            },
        },
        profiles: vec!["critic".into(), "newcomer".into()],
        cause: EmptyDirCause::ExactKey,
    };
    let empty = EmptyDir {
        rows: vec![
            row("default", "repair same"),
            row("work", "repair same"),
            row("spare", "repair spare"),
            wider,
            exact,
        ],
        check: Probe::Ready(()),
        check_fix: "repair",
        profiles_error: None,
    };
    let mut tally = Tally::default();
    let text = strip(|w| render_empty_dir(w, &empty, &mut tally));
    assert_eq!(
        tally.warns.len(),
        4,
        "merge matching logins, never different fixes: {text}"
    );
    assert!(text.contains("default, work"), "{text}");
    assert_eq!(
        text.matches("start in your project, not the empty folder")
            .count(),
        4,
        "{text}"
    );
    assert!(tally.warns.iter().all(|finding| {
        finding
            .text
            .starts_with("critic, newcomer start in your project: ")
    }));
    assert!(tally.warns.iter().any(|finding| {
        finding
            .text
            .contains("needs a grant that would also trust /home")
    }));
    assert!(tally.warns.iter().any(|finding| {
        finding
            .text
            .contains("grok (default) trusts each folder separately")
    }));
    assert!(
        !text.contains("repair same") && !text.contains("repair spare"),
        "{text}"
    );
    let closing = strip(|w| render_tally(w, &tally));
    assert_eq!(closing.matches("fix: repair same").count(), 1, "{closing}");
    assert_eq!(closing.matches("fix: repair spare").count(), 1, "{closing}");
    assert!(
        !closing.contains("rimz trust grant --empty-dir"),
        "{closing}"
    );
}

#[test]
fn room_skipped_settings_keep_the_setting_and_warning_visible() {
    let mut mux = mux_fixture();
    mux.room = Some(Room {
        agent_shell: None,
        session_name: "rimz-test".to_owned(),
        selected_state: RoomState::Absent,
        live_on: Vec::new(),
        conflict: false,
        zellij: RoomState::Absent,
        tmux: RoomState::Absent,
        skipped: vec![rimz::workspace::record::SkippedSetting {
            setting: "agents.shell".to_owned(),
            message: "missing shell; fix agents.shell".to_owned(),
        }],
    });
    let text = strip(|w| render_mux(w, &Probe::Ready(mux), &mut Tally::default()));
    assert!(
        text.contains("agents.shell") && text.contains("missing shell; fix agents.shell"),
        "{text}"
    );
}

#[test]
fn room_keys_row_reads_the_record_against_saved_keys_and_counts_only_not_taken() {
    use crate::cli::doctor::model::{RoomKeys, RoomKeysState};

    let now_ms = 1_800_000_000_000;
    let keys = |saved: &str, bound: &str, state| RoomKeys {
        saved: saved.to_owned(),
        bound: bound.to_owned(),
        state,
        checked_at_ms: now_ms,
    };
    let actual = [
        keys("tmux keymap", "tmux keymap", RoomKeysState::Bound),
        keys("tmux keymap", "rimz keymap", RoomKeysState::Pending),
        keys(
            "tmux keymap",
            "rimz keymap",
            RoomKeysState::JustSent {
                sent_at_ms: now_ms - 4_000,
            },
        ),
        keys(
            "tmux keymap",
            "rimz keymap",
            RoomKeysState::NotTaken {
                sent_at_ms: Some(now_ms - 120_000),
            },
        ),
        keys(
            "tmux keymap",
            "rimz keymap",
            RoomKeysState::NotTaken { sent_at_ms: None },
        ),
        keys("tmux keymap", "tmux keymap", RoomKeysState::Pending),
        keys("tmux keymap", "rimz keymap", RoomKeysState::AwaitingClient),
    ]
    .map(|keys| {
        let mut tally = Tally::default();
        let row = strip(|w| {
            let mut kv = KeyVals::new();
            kv.push("room keys", room_keys_cell(&mut tally, &keys));
            kv.render(w)
        });
        let fixes: Vec<_> = tally
            .warns
            .iter()
            .map(|finding| finding.fix.clone())
            .collect();
        (row.trim_end().to_owned(), fixes, tally.alarms.len())
    });
    let fix = "run `rimz reload` to retry".to_owned();
    assert_eq!(
        actual,
        [
            (
                "room keys: ✓ saved tmux keymap · bound tmux keymap".to_owned(),
                vec![],
                0
            ),
            (
                "room keys: ▸ saved tmux keymap · bound rimz keymap · rimz reload applies the saved keys"
                    .to_owned(),
                vec![],
                0
            ),
            (
                "room keys: ▸ saved tmux keymap · bound rimz keymap · sent 4s ago".to_owned(),
                vec![],
                0
            ),
            (
                "room keys: ! saved tmux keymap · bound rimz keymap · tried 2m ago, not taken"
                    .to_owned(),
                vec![fix.clone()],
                0
            ),
            (
                "room keys: ! saved tmux keymap · bound rimz keymap · not taken".to_owned(),
                vec![fix],
                0
            ),
            (
                "room keys: ▸ saved tmux keymap (keys differ) · bound tmux keymap · rimz reload applies the saved keys"
                    .to_owned(),
                vec![],
                0
            ),
            (
                "room keys: ▸ saved tmux keymap · bound rimz keymap · applies when a client attaches"
                    .to_owned(),
                vec![],
                0
            ),
        ]
    );
}

#[test]
fn mux_section_shows_room_keys_after_the_room_row() {
    use crate::cli::doctor::model::{RoomKeys, RoomKeysState};

    let mut mux = mux_fixture();
    mux.room = Some(Room {
        skipped: Vec::new(),
        agent_shell: None,
        session_name: "rimz-test".to_owned(),
        selected_state: RoomState::Live,
        live_on: vec![MuxName::Tmux],
        conflict: false,
        zellij: RoomState::Absent,
        tmux: RoomState::Live,
    });
    let checked_at_ms = 1_800_000_000_000;
    mux.room_keys = Some(RoomKeys {
        saved: "tmux keymap".to_owned(),
        bound: "rimz keymap".to_owned(),
        state: RoomKeysState::NotTaken {
            sent_at_ms: Some(checked_at_ms - 120_000),
        },
        checked_at_ms,
    });
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });
    let rows: Vec<_> = out
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| line.starts_with("room") || line.starts_with("socket"))
        .collect();
    assert_eq!(
        rows,
        [
            "socket: /run/user/1001/rimz/tmux/server",
            "room: ✓ live",
            "room keys: ! saved tmux keymap · bound rimz keymap · tried 2m ago, not taken",
        ],
        "{out}"
    );
    assert!(
        out.contains("! 1 warning in MULTIPLEXER")
            && out.contains(
                "! MULTIPLEXER: saved tmux keymap · bound rimz keymap · tried 2m ago, not taken"
            ),
        "{out}"
    );
}

#[test]
fn room_agent_shell_lookup_is_informational_for_saved_and_per_launch_paths() {
    let actual = [
        (Some("/saved/bash"), true, None),
        (Some("/path/bash"), false, None),
        (None, false, None),
        (Some("/path/bash"), false, Some("/gone/bash")),
        (None, false, Some("/gone/bash")),
    ]
    .map(|(path, saved, missing_saved_path)| {
        let mut mux = mux_fixture();
        mux.room = Some(Room {
            skipped: Vec::new(),
            agent_shell: Some(super::super::model::AgentShellLookup {
                name: "bash".into(),
                path: path.map(Into::into),
                saved,
                missing_saved_path: missing_saved_path.map(Into::into),
                also_on_path: vec!["/other/bash".into()],
            }),
            session_name: "rimz-test".into(),
            selected_state: RoomState::Absent,
            live_on: Vec::new(),
            conflict: false,
            zellij: RoomState::Absent,
            tmux: RoomState::Absent,
        });
        let mut tally = Tally::default();
        let text = strip(|w| render_mux(w, &Probe::Ready(mux), &mut tally));
        assert!(tally.warns.is_empty() && tally.alarms.is_empty(), "{text}");
        text.lines()
            .filter(|line| line.contains("agents.shell") || line.contains("also on PATH"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("\n")
    });
    assert_eq!(
        actual,
        [
            concat!(
                "agents.shell: \"bash\" → /saved/bash\n",
                "also on PATH: /other/bash; pin with rimz config set agents.shell /other/bash"
            ),
            concat!(
                "agents.shell: \"bash\" → /path/bash ",
                "(not saved by the room; each launch looks it up)\n",
                "also on PATH: /other/bash; pin with rimz config set agents.shell /other/bash"
            ),
            concat!(
                "agents.shell: \"bash\" not on PATH ",
                "(not saved by the room; each launch looks it up)\n",
                "also on PATH: /other/bash; pin with rimz config set agents.shell /other/bash"
            ),
            concat!(
                "agents.shell: \"bash\" → /path/bash ",
                "(saved path /gone/bash is no longer a file; each launch looks it up)\n",
                "also on PATH: /other/bash; pin with rimz config set agents.shell /other/bash"
            ),
            concat!(
                "agents.shell: \"bash\" not on PATH ",
                "(saved path /gone/bash is no longer a file; each launch looks it up)\n",
                "also on PATH: /other/bash; pin with rimz config set agents.shell /other/bash"
            ),
        ]
    );
}

#[test]
fn hibernate_reports_active_or_skipped() {
    for skipped in [None, Some("swap is absent".to_owned())] {
        let report = rimz::harness::hibernate::PreflightReport {
            enabled: true,
            skipped: skipped.clone(),
            unload_after: "6h".into(),
            unload_active: false,
            unload_skipped: Some("off".into()),
            checks: Vec::new(),
        };
        let text = strip(|w| render_hibernate(w, &report, &mut Tally::default()));
        assert!(text.contains("active"), "{text}");
        assert!(
            text.contains(
                &skipped.map_or_else(|| "yes".into(), |reason| format!("skipped: {reason}"))
            ),
            "{text}"
        );
    }
    let report = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: Some("swap is absent; add a swapfile".into()),
        unload_after: "6h".into(),
        unload_active: true,
        unload_skipped: None,
        checks: vec![rimz::harness::hibernate::Check {
            name: "swap",
            summary: None,
            fix: None,
            status: rimz::harness::hibernate::CheckStatus::Warning,
            detail: "swap is absent; add a swapfile".into(),
        }],
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_hibernate(w, &report, &mut tally));
    assert!(body.contains("swap is absent; add a swapfile"), "{body}");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(
        closing.contains("fix: repair the reported hibernation configuration"),
        "{closing}"
    );
}

#[test]
fn hibernate_reports_unload_setting_beside_swap_capability() {
    let both = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: None,
        unload_after: "6h".into(),
        unload_active: true,
        unload_skipped: None,
        checks: Vec::new(),
    };
    let text = strip(|w| render_hibernate(w, &both, &mut Tally::default()));
    assert!(text.contains("active") && text.contains("yes"), "{text}");
    assert!(
        text.contains("unload") && text.contains("after 6h"),
        "{text}"
    );
    let json = serde_json::to_value(&both).unwrap();
    assert_eq!(json["unload_after"], "6h");
    assert_eq!(json["unload_active"], true);
    assert!(json.get("unload_skipped").is_none());

    let swap_only = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: None,
        unload_after: "off".into(),
        unload_active: false,
        unload_skipped: Some("off".into()),
        checks: Vec::new(),
    };
    let text = strip(|w| render_hibernate(w, &swap_only, &mut Tally::default()));
    assert!(text.contains("yes (swap only)"), "{text}");
    assert!(text.contains("unload") && text.contains("off"), "{text}");

    let unload_only = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: Some("Linux cgroup freezing is unavailable".into()),
        unload_after: "6h".into(),
        unload_active: true,
        unload_skipped: None,
        checks: Vec::new(),
    };
    let text = strip(|w| render_hibernate(w, &unload_only, &mut Tally::default()));
    assert!(
        text.contains("unload only (swap skipped: Linux cgroup freezing is unavailable)"),
        "{text}"
    );
    assert!(text.contains("after 6h"), "{text}");

    let bad_unload = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: None,
        unload_after: "31d".into(),
        unload_active: false,
        unload_skipped: Some("invalid agents.hibernate.unload_after `31d`".into()),
        checks: vec![rimz::harness::hibernate::Check {
            name: "unload_after",
            status: rimz::harness::hibernate::CheckStatus::Error,
            detail: "invalid agents.hibernate.unload_after `31d`".into(),
            summary: None,
            fix: None,
        }],
    };
    let mut tally = Tally::default();
    let text = strip(|w| render_hibernate(w, &bad_unload, &mut tally));
    assert!(text.contains("yes (swap only)"), "{text}");
    assert!(text.contains("skipped: invalid unload_after"), "{text}");
    assert!(
        text.contains("invalid agents.hibernate.unload_after `31d`"),
        "{text}"
    );
    assert_eq!(tally.alarms.len(), 1);
}

fn terminal_fixture() -> Terminal {
    Terminal {
        theme_mode: rimz::config::ThemeMode::Auto,
        truecolor_advertised: true,
        resolved_depth: "truecolor",
        colorterm: None,
        term: Some("xterm-ghostty".to_owned()),
        terminfo_truecolor: true,
        fix: None,
    }
}

#[test]
fn startup_checks_count_failures_but_only_warn_for_timeouts() {
    use rimz::lsp::broker::probe::{Check, Outcome};
    let cause = rimz::lsp::registry::CrashCause {
        at_ms: 0,
        exit_code: Some(1),
        signal: None,
        stderr_tail: "hidden\none\ntwo\nthree\nfour\nfive\n".into(),
        error: None,
    };
    let lsp = Probe::Ready(super::super::model::Lsp {
        servers: [
            (
                "crashed",
                serde_json::json!({"dormant": {"reason": "crashed", "since_ms": 0}}),
            ),
            ("running", serde_json::json!("ready")),
        ]
        .into_iter()
        .map(|(name, state)| super::super::model::LspServer {
            entry: serde_json::from_value(serde_json::json!({
                "root": "/checkout", "server": name, "nonce": "nonce",
                "broker_pid": 1, "broker_start_token": "token",
                "state": state, "started_at_ms": 0, "estimate_bytes": 0,
                "settings_hash": "hash", "request_count": 0, "peak_rss_kb": 0,
                "leases": [], "last_crash": cause.clone()
            }))
            .unwrap(),
            rss_bytes: 1024,
            swap_bytes: 0,
        })
        .collect(),
        last_refusal: Some(rimz::diag::lsp::Record {
            at: "2026-01-01T00:00:00Z".parse().unwrap(),
            root: "/other".into(),
            server: "rust".into(),
            event: "queue_timeout".into(),
            details: serde_json::json!({}),
        }),
        checks_error: Some("bad project config".into()),
        checks: vec![
            Check {
                server: "failed".into(),
                root: "/checkout".into(),
                outcome: Outcome::Failed {
                    cause: cause.clone(),
                    fix: "repair".into(),
                },
            },
            Check {
                server: "slow".into(),
                root: "/checkout".into(),
                outcome: Outcome::TimedOut {
                    cause,
                    fix: "wait".into(),
                },
            },
            Check {
                server: "bad".into(),
                root: "/checkout".into(),
                outcome: Outcome::Invalid {
                    error: "empty command".into(),
                    fix: "configure".into(),
                },
            },
            Check {
                server: "project".into(),
                root: "/checkout".into(),
                outcome: Outcome::Held {
                    item: "lsp:project".into(),
                    state: rimz::trust::ItemState::New,
                    fix: "run `rimz trust grant lsp:project`".into(),
                },
            },
            Check {
                server: "healthy".into(),
                root: "/checkout".into(),
                outcome: Outcome::Started {
                    version: Some("1.2".into()),
                },
            },
            Check {
                server: "live".into(),
                root: "/checkout".into(),
                outcome: Outcome::Running {
                    state: rimz::lsp::registry::State::Ready,
                },
            },
        ],
    });
    let mut tally = Tally::default();
    let rendered = strip(|w| render_lsp(w, &lsp, &mut tally));
    assert!(!rendered.contains("fix:"), "{rendered}");
    assert_eq!(tally.alarms.len(), 5, "{rendered}");
    assert_eq!(tally.warns.len(), 2, "{rendered}");
    assert!(rendered.contains("failed cannot start in /checkout: exit code 1"));
    assert!(rendered.contains("slow did not answer initialize within 10s"));
    assert!(rendered.contains("healthy starts (1.2)"));
    assert!(rendered.contains("live running"));
    let closing = strip(|w| render_tally(w, &tally));
    assert!(closing.contains("fix: repair"), "{closing}");
    assert!(closing.contains("rimz trust grant"), "{closing}");
    assert!(!rendered.contains("hidden"));
    assert!(rendered.contains("cannot check this checkout's language servers: bad project config"));
}

#[test]
fn shared_language_servers_show_dormant_reason_and_last_refusal() {
    let entry = serde_json::from_value(serde_json::json!({
        "root": "/checkout", "server": "rust", "nonce": "nonce", "broker_pid": 1, "broker_start_token": "token",
        "server_pid": null, "server_start_token": null,
        "state": {"dormant": {"reason": "memory pressure", "since_ms": 1}},
        "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "hash",
        "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []
    })).unwrap();
    let lsp = Probe::Ready(super::super::model::Lsp {
        checks: vec![],
        checks_error: None,
        servers: vec![super::super::model::LspServer {
            entry,
            rss_bytes: 0,
            swap_bytes: 0,
        }],
        last_refusal: Some(rimz::diag::lsp::Record {
            at: "2026-01-01T00:00:00Z".parse().unwrap(),
            root: "/other".into(),
            server: "rust".into(),
            event: "queue_timeout".into(),
            details: serde_json::json!({"reason": "waiting for available memory"}),
        }),
    });
    let rendered = strip(|w| render_lsp(w, &lsp, &mut Tally::default()));
    assert!(
        rendered.contains("1 more dormant or not started — rimz doctor --audit"),
        "{rendered}"
    );
    assert!(!rendered.contains("dormant: memory pressure"), "{rendered}");
    assert!(
        rendered.contains("/other rust timed out in queue")
            && rendered.contains("ago: waiting for available memory"),
        "{rendered}"
    );
    let mut tally = Tally {
        audit: true,
        ..Tally::default()
    };
    let audit = strip(|w| render_lsp(w, &lsp, &mut tally));
    assert!(audit.contains("· dormant: memory pressure"), "{audit}");
    assert!(tally.alarms.is_empty() && tally.warns.len() == 1);
    let Probe::Ready(mut lsp) = lsp else {
        unreachable!()
    };
    let refusal = lsp.last_refusal.as_mut().unwrap();
    refusal.event = "refused".into();
    refusal.details = serde_json::json!({"estimate_bytes": 8_000_000_000_u64, "available_bytes": 3_000_000_000_u64, "reserve_bytes": 1_000_000_000_u64, "committed_bytes": 9_000_000_000_u64, "holders": [{"root": "/holder", "server": "rust", "rss_bytes": 4_000_000_000_u64}]});
    refusal.details["root"] = serde_json::json!("/other");
    refusal.details["server"] = serde_json::json!("rust");
    let readable = strip(|w| render_lsp(w, &Probe::Ready(lsp), &mut Tally::default()));
    assert!(
        readable.contains(
            "needs 8 GB, 2 GB free (3 GB available, 1 GB reserved); held by /holder rust (4 GB)"
        ),
        "{readable}"
    );
    assert!(!readable.contains("committed_bytes"), "{readable}");
}

#[test]
fn refusal_shows_free_swap_only_when_present() {
    let render = |details| {
        let record = rimz::diag::lsp::Record {
            at: Timestamp::now(),
            root: "/project".into(),
            server: "rust".into(),
            event: "refused".into(),
            details,
        };
        strip(|w| render_lsp_refusal(w, &record, &mut Tally::default()))
    };
    let mut details = shortfall_details();
    details["swap_free_bytes"] = serde_json::json!(50_000_000_000_u64);
    let body = render(details.clone());
    assert!(
        body.contains(
            "needs 8 GB, 52 GB free (3 GB available + 50 GB swap, 1 GB reserved); held by /holder rust (4 GB)"
        ),
        "{body}"
    );
    details["swap_free_bytes"] = serde_json::json!(0);
    let body = render(details);
    assert!(
        body.contains("needs 8 GB, 2 GB free (3 GB available, 1 GB reserved); held by"),
        "{body}"
    );
}

#[test]
fn shared_language_servers_read_like_lsp_list() {
    use rimz::lsp::registry::{State, StopReason};
    let server = |root: &str, name: &str, state| super::super::model::LspServer {
        entry: rimz::lsp::registry::Entry {
            kind: None,
            editor_check_on_save: None,
            root: root.into(),
            project: None,
            server: name.into(),
            nonce: String::new(),
            broker_pid: 1,
            broker_start_token: String::new(),
            server_pid: Some(2),
            server_start_token: None,
            state,
            started_at_ms: 0,
            ready_at_ms: None,
            estimate_bytes: 0,
            settings_hash: String::new(),
            request_count: 0,
            last_request_at_ms: None,
            peak_rss_kb: 0,
            restarts: 0,
            last_crash: None,
            leases: vec![],
            attached: vec![],
        },
        rss_bytes: 4_700_000_000,
        swap_bytes: 8_300_000_000,
    };
    let dormant = |reason| State::Dormant {
        since_ms: 0,
        reason,
    };
    let lsp = Probe::Ready(super::super::model::Lsp {
        checks: vec![],
        checks_error: None,
        servers: vec![
            server("/b", "rust", dormant(None)),
            server("/a", "z", dormant(Some(StopReason::Idle))),
            server("/c", "rust", dormant(Some(StopReason::Crashed))),
            server("/z", "rust", State::Ready),
            server("/a", "a", dormant(None)),
        ],
        last_refusal: None,
    });
    let rendered = strip(|w| {
        render_lsp(
            w,
            &lsp,
            &mut Tally {
                audit: true,
                ..Tally::default()
            },
        )
    });
    let rows: Vec<Vec<&str>> = rendered
        .lines()
        .map(|line| line.split_whitespace().collect())
        .filter(|row: &Vec<&str>| !row.is_empty())
        .collect();
    assert_eq!(
        rows,
        vec![
            vec!["LSP"],
            vec![
                "STATE", "CHECKOUT", "SERVER", "RSS", "SWAP", "TOTAL", "LEASES"
            ],
            vec![
                "✓", "ready", "/z", "rust", "4.7", "GB", "8.3", "GB", "13", "GB", "0"
            ],
            vec!["✗", "dormant:", "crashed", "/c", "rust", "-", "-", "-", "0"],
            vec!["·", "not", "started", "/a", "a", "-", "-", "-", "0"],
            vec!["·", "dormant:", "idle", "/a", "z", "-", "-", "-", "0"],
            vec!["·", "not", "started", "/b", "rust", "-", "-", "-", "0"],
        ]
    );
}

#[test]
fn sandbox_probe_failure_only_counts_when_sandbox_is_enabled() {
    for mode in [
        rimz::config::Isolation::Host,
        rimz::config::Isolation::Scoped,
    ] {
        let sandbox = super::super::model::Sandbox {
            mode,
            scoped_fallbacks: Vec::new(),
            path: Some("/usr/bin/bwrap".into()),
            version: Some("bubblewrap 0.11.0".to_owned()),
            error: Some(
                "probe failed; check user namespaces or set agents.isolation to host".to_owned(),
            ),
        };
        let mut tally = Tally::default();
        let out = strip(|w| render_sandbox(w, &sandbox, &mut tally));
        for expected in [
            "SANDBOX",
            "/usr/bin/bwrap",
            "bubblewrap 0.11.0",
            "probe failed",
        ] {
            assert!(out.contains(expected), "missing {expected}: {out}");
        }
        assert!(tally.warns.is_empty());
        assert_eq!(
            tally.alarms.is_empty(),
            mode == rimz::config::Isolation::Host
        );
        assert!(out.contains("probe failed; check user namespaces"), "{out}");
        let closing = strip(|w| render_tally(w, &tally));
        assert_eq!(
            closing.contains("fix: install bubblewrap, or set agents.isolation to host"),
            mode == rimz::config::Isolation::Scoped,
            "{closing}"
        );
    }
}

#[test]
fn sandbox_off_linux_probe_is_informational() {
    let diagnostic = rimz::sandbox::SandboxDiagnostic::off_linux();
    assert!(diagnostic.path.is_none());
    assert!(diagnostic.version.is_none());
    let sandbox = super::super::model::Sandbox {
        mode: rimz::config::Isolation::Host,
        scoped_fallbacks: Vec::new(),
        path: diagnostic.path,
        version: diagnostic.version,
        error: diagnostic.error,
    };
    let expected = "scoped isolation needs Linux";
    let mut tally = Tally::default();
    let body = strip(|w| render_sandbox(w, &sandbox, &mut tally));
    let probe = body.lines().find(|line| line.contains("probe")).unwrap();
    assert!(probe.contains(&format!("▸ {expected}")), "{body}");
    assert!(!body.contains("agents.isolation"), "{body}");
    assert!(tally.warns.is_empty() && tally.alarms.is_empty(), "{body}");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(!closing.contains("fix:"), "{closing}");
    let json = serde_json::to_value(&sandbox).unwrap();
    assert_eq!(json["error"], expected);
}

#[test]
fn sandbox_scoped_fallbacks_are_informational() {
    for (settings, expected) in [
        (vec![], None),
        (
            vec!["agents.isolation"],
            Some("▸ agents.isolation: no scoped view on this platform; agents run on the host"),
        ),
        (
            vec!["agents.isolation", "profile boxed"],
            Some(
                "▸ agents.isolation, profile boxed: no scoped view on this platform; agents run on the host",
            ),
        ),
    ] {
        let sandbox = super::super::model::Sandbox {
            mode: rimz::config::Isolation::Host,
            scoped_fallbacks: settings
                .iter()
                .map(|setting| (*setting).to_owned())
                .collect(),
            path: None,
            version: None,
            error: rimz::sandbox::SandboxDiagnostic::off_linux().error,
        };
        let json = serde_json::to_value(&sandbox).unwrap();
        assert_eq!(json["scoped_fallbacks"], serde_json::json!(settings));
        let mut tally = Tally::default();
        let body = strip(|w| render_sandbox(w, &sandbox, &mut tally));
        if let Some(expected) = expected {
            assert!(body.contains(expected), "{body}");
            assert_eq!(body.matches("fallback").count(), 1, "{body}");
        } else {
            assert!(!body.contains("fallback"), "{body}");
        }
        assert!(tally.warns.is_empty());
        assert!(tally.alarms.is_empty());
        let closing = strip(|w| render_tally(w, &tally));
        assert!(
            closing.contains("everything checked is healthy"),
            "{closing}"
        );
        assert!(!closing.contains("SANDBOX"), "{closing}");
    }
}

#[test]
fn machine_config_section_keeps_the_classified_problem_compact() {
    let config = MachineConfigHealth {
        broken_files: vec![MachineConfigProblem {
            diagnosis: None,
            path: "/home/eddie/.rimz/config.toml".to_owned(),
            error: "line 144: `auto_continue` is defined more than once in the same table"
                .to_owned(),
            kind: MachineConfigProblemKind::Parse,
        }],
        definition_warnings: Vec::new(),
        launch_middleware: None,
        launch_middleware_checks: Vec::new(),
        data_sources: Vec::new(),
        data_sources_unscheduled: false,
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_machine_config(w, &config, &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(
        out.contains("line 144: `auto_continue` is defined more than once"),
        "{out}"
    );
    assert!(!out.contains("TOML parse error"), "{out}");
    assert!(
        out.contains("fix: repair the reported configuration file"),
        "{out}"
    );
    assert!(
        out.contains("built-in defaults apply to the room, and launches refuse"),
        "{out}"
    );
    assert!(
        !out.contains("settings in this file use built-in defaults"),
        "{out}"
    );

    let siblings = MachineConfigHealth {
        broken_files: vec![
            MachineConfigProblem {
                diagnosis: None,
                path: "/home/eddie/.rimz/theme.toml".to_owned(),
                error: "line 2: bad theme".to_owned(),
                kind: MachineConfigProblemKind::Parse,
            },
            MachineConfigProblem {
                diagnosis: None,
                path: "/home/eddie/.rimz/config.toml".to_owned(),
                error: "removed config key".to_owned(),
                kind: MachineConfigProblemKind::Unreadable,
            },
            MachineConfigProblem {
                diagnosis: None,
                path: "/home/eddie/.rimz/config.toml".to_owned(),
                error: "invalid account budget".to_owned(),
                kind: MachineConfigProblemKind::Semantic,
            },
        ],
        definition_warnings: Vec::new(),
        launch_middleware: None,
        launch_middleware_checks: Vec::new(),
        data_sources: Vec::new(),
        data_sources_unscheduled: false,
    };
    let siblings_out = strip(|w| render_machine_config(w, &siblings, &mut Tally::default()));
    assert!(
        siblings_out.contains(
            "theme.toml is unparseable: line 2: bad theme; settings in this file use built-in defaults"
        ),
        "{siblings_out}"
    );
    assert!(
        siblings_out.contains(
            "config.toml is invalid: removed config key; built-in defaults apply to the room, and launches refuse"
        ),
        "{siblings_out}"
    );
    assert!(
        siblings_out.contains(
            "config.toml is invalid: invalid account budget; other settings in this file apply"
        ),
        "{siblings_out}"
    );
}

#[test]
fn machine_config_definition_problem_names_launch_precondition() {
    let config = MachineConfigHealth {
        broken_files: vec![MachineConfigProblem {
            diagnosis: None,
            path: "/home/eddie/.agents/teams/bad.md".to_owned(),
            error: "empty layout cell in `claude,,codex`".to_owned(),
            kind: MachineConfigProblemKind::Definition,
        }],
        definition_warnings: Vec::new(),
        launch_middleware: None,
        launch_middleware_checks: Vec::new(),
        data_sources: Vec::new(),
        data_sources_unscheduled: false,
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_machine_config(w, &config, &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(out.contains("cannot be used"), "{out}");
    assert!(
        out.contains("cannot be used: empty layout cell in `claude,,codex`"),
        "{out}"
    );
    assert!(
        out.contains("fix: ") && out.contains("`rimz agents validate`"),
        "{out}"
    );
    assert!(
        out.contains("launches selecting these definitions are refused"),
        "{out}"
    );
    assert!(!out.contains("; `rimz agents`, `rimz subagents`"), "{out}");
    assert!(!out.contains("unparseable"), "{out}");
    assert!(!out.contains("built-in defaults"), "{out}");
}

#[test]
fn machine_config_definition_path_stays_on_one_line() {
    let config = MachineConfigHealth {
        broken_files: vec![MachineConfigProblem {
            diagnosis: None,
            path: "/defs/agents/bad\nforged\u{1b}[2K.md".to_owned(),
            error: "refused".to_owned(),
            kind: MachineConfigProblemKind::Definition,
        }],
        definition_warnings: Vec::new(),
        launch_middleware: None,
        launch_middleware_checks: Vec::new(),
        data_sources: Vec::new(),
        data_sources_unscheduled: false,
    };
    let mut raw = Vec::new();
    let mut tally = Tally::default();
    render_machine_config(&mut raw, &config, &mut tally).unwrap();
    let out = String::from_utf8(raw).unwrap();

    assert!(
        out.contains(r"bad\nforged\u{1b}[2K.md cannot be used: refused"),
        "{out:?}"
    );
    assert!(
        !out.lines().any(|line| line.starts_with("forged")),
        "{out:?}"
    );
}

fn mux_fixture() -> Mux {
    Mux {
        name: MuxName::Tmux,
        version: Version::Reported {
            version: "tmux 3.5".to_owned(),
        },
        capabilities: Capabilities::Tmux(Probe::Ready(TmuxCaps {
            meets_min_version: true,
            min_version: (3, 5, 0),
            popup_supported: true,
        })),
        binaries: MuxBinaries {
            active: Some(MuxBinaryRow {
                path: "/usr/bin/tmux".to_owned(),
                version: Some("tmux 3.5".to_owned()),
            }),
            duplicates: Vec::new(),
            server_mismatches: Vec::new(),
        },
        log: MuxLog::Disabled {
            hint: "server logging off (start tmux with `-v` to enable)".to_owned(),
        },
        room: None,
        room_keys: None,
        presence_plugins: None,
        zellij_socket: None,
        socket: Some("/run/user/1001/rimz/tmux/server".to_owned()),
        legacy_session: None,
        session_health: None,
        duplicate_sessions: None,
        presence: None,
        topology_writer: None,
        ttyd: None,
    }
}

#[test]
fn zellij_graphics_capability_names_each_probe_outcome() {
    use rimz::config::PixelMode;

    let cases = [
        (
            ZellijKittyGraphics::Supported,
            PixelMode::Auto,
            "supported by the host terminal; the sidebar draws meters, budget bars, and logos as pixels and pets as cells",
        ),
        (
            ZellijKittyGraphics::Supported,
            PixelMode::Off,
            "supported by the host terminal; the sidebar draws cells because `[theme.display] pixel = \"off\"`",
        ),
        (
            ZellijKittyGraphics::Unsupported,
            PixelMode::Auto,
            "unsupported by host terminal",
        ),
        (
            ZellijKittyGraphics::NoReply,
            PixelMode::Auto,
            "graphics disabled or session predates Zellij 0.45",
        ),
        (
            ZellijKittyGraphics::BelowMinimum,
            PixelMode::Auto,
            "requires Zellij >= 0.45.0",
        ),
        (
            ZellijKittyGraphics::NotProbed,
            PixelMode::Auto,
            "not probed",
        ),
    ];

    for (kitty_graphics, pixel_mode, expected) in cases {
        let out = strip(|w| {
            let mut kv = KeyVals::new();
            let mut tally = Tally::default();
            push_capabilities(
                &mut kv,
                &mut tally,
                &Capabilities::Zellij(Probe::Ready(ZellijCaps {
                    meets_min_version: true,
                    min_version: (0, 44, 0),
                    kitty_graphics,
                    pixel_mode,
                })),
            );
            kv.render(w)
        });

        assert!(out.contains("zellij kitty graphics"), "{out}");
        assert!(out.contains(expected), "{out}");
        let graphics = out
            .lines()
            .find(|line| line.contains("zellij kitty graphics"))
            .expect("graphics row");
        assert!(!graphics.contains(parts(Health::Ok).0), "{graphics}");
    }
}

#[test]
fn agents_home_override_names_precedence_and_resolved_path() {
    let mut home = report_fixture().home;
    home.agents_home_override = Some("/resolved/agents-home".to_owned());
    let out = strip(|w| render_home(w, &home, &mut Tally::default()));

    assert!(out.contains("RIMZ_AGENTS_HOME"), "{out}");
    assert!(out.contains("overrides RIMZ_HOME"), "{out}");
    assert!(out.contains("/resolved/agents-home"), "{out}");
}

#[test]
fn zellij_graphics_capability_does_not_degrade_doctor_health() {
    for kitty_graphics in [
        ZellijKittyGraphics::Unsupported,
        ZellijKittyGraphics::NoReply,
        ZellijKittyGraphics::BelowMinimum,
        ZellijKittyGraphics::NotProbed,
    ] {
        let mut kv = KeyVals::new();
        let mut tally = Tally::default();
        push_capabilities(
            &mut kv,
            &mut tally,
            &Capabilities::Zellij(Probe::Ready(ZellijCaps {
                meets_min_version: true,
                min_version: (0, 44, 0),
                kitty_graphics,
                pixel_mode: rimz::config::PixelMode::Auto,
            })),
        );

        assert!(tally.warns.is_empty(), "{kitty_graphics:?}");
        assert!(tally.alarms.is_empty(), "{kitty_graphics:?}");
    }
}

fn report_fixture() -> DoctorReport {
    DoctorReport {
        audit: false,
        hibernate: rimz::harness::hibernate::PreflightReport {
            enabled: false,
            skipped: Some("disabled".into()),
            unload_after: "6h".into(),
            unload_active: false,
            unload_skipped: Some("disabled".into()),
            checks: Vec::new(),
        },
        folder_trust: None,
        empty_dir: super::super::model::EmptyDir {
            check_fix: "repair access to the empty root",
            rows: Vec::new(),
            check: Probe::Ready(()),
            profiles_error: None,
        },
        schema: "rimz.doctor.v1",
        lsp: Probe::Ready(super::super::model::Lsp {
            checks: vec![],
            checks_error: None,
            servers: Vec::new(),
            last_refusal: None,
        }),
        version: rimz::build_id::VERSION,
        host: Host {
            user: None,
            uid: 0,
            binary: None,
        },
        workspace: Probe::Unavailable {
            diagnosis: None,
            error: "test".to_owned(),
        },
        mux: Probe::Unavailable {
            diagnosis: None,
            error: "test".to_owned(),
        },
        terminal: terminal_fixture(),
        home: super::super::model::Home {
            path: "/home/u/.rimz".to_owned(),
            from_env: false,
            agents_home_override: None,
            legacy_roots: Vec::new(),
            fix: None,
        },
        machine_config: MachineConfigHealth {
            broken_files: Vec::new(),
            definition_warnings: Vec::new(),
            launch_middleware: Some(Vec::new()),
            launch_middleware_checks: Vec::new(),
            data_sources: Vec::new(),
            data_sources_unscheduled: false,
        },
        packs: Probe::Ready(rimz::packs::CheckoutReport::default()),
        sandbox: super::super::model::Sandbox {
            mode: rimz::config::Isolation::Host,
            scoped_fallbacks: Vec::new(),
            path: None,
            version: None,
            error: Some(
                "bwrap not found; install bubblewrap or set agents.isolation to host".to_owned(),
            ),
        },
        hooks: Vec::new(),
        prompt_cache_fallback: super::super::model::PromptCacheFallback {
            ttl: "off".into(),
            kinds: Vec::new(),
        },
        soft_compact_skips: Vec::new(),
        mcp_servers: Vec::new(),
        customization_budgets: Vec::new(),
        accounts: Probe::Ready(Accounts { rows: Vec::new() }),
        plugins: Vec::new(),
        loop_tasks: LoopTasks {
            tasks: Vec::new(),
            timer: LoopTimer::NotInstalled,
            unscheduled: Vec::new(),
            record_error: None,
            throttle_holds: Vec::new(),
        },
        remote_control: RemoteControl::Off,
        disk_usage: None,
        temp_units: Probe::Ready(rimz::harness::tmp_floor::TempUnits {
            free_bytes: 20,
            total_bytes: 100,
            floor_bytes: 10,
            ..Default::default()
        }),
        protocols: None,
        trust: None,
        agents: None,
        history_cleared_at: None,
        messages: None,
        diagnostics: None,
        last_incident: None,
    }
}

#[test]
fn render_identity_shows_user_and_binary() {
    let host = Host {
        user: Some("eddie".to_owned()),
        uid: 1001,
        binary: Some("/home/eddie/.cargo/bin/rimz".to_owned()),
    };
    let out = strip(|w| render_identity(w, "0.1.0", &host));
    assert!(out.contains("RimZ doctor"), "{out}");
    assert!(out.contains("0.1.0"), "{out}");
    assert!(out.contains("eddie (uid 1001)"), "{out}");
    assert!(out.contains("/home/eddie/.cargo/bin/rimz"), "{out}");
}

#[test]
fn agents_keep_actionable_rows_counted_and_account_limits_contextual() {
    use super::super::model::AgentRow;
    for (status, attributed, restartable, problems, warnings, fix) in [
        (
            AgentStatus::Failed,
            false,
            true,
            1,
            0,
            "rimz agents restart @fox",
        ),
        (
            AgentStatus::Failed,
            false,
            false,
            1,
            0,
            "start a new codex agent",
        ),
        (AgentStatus::Paused, true, true, 0, 0, ""),
        (AgentStatus::Waiting, false, true, 0, 0, ""),
    ] {
        let report = DoctorReport {
            agents: Some(AgentRollup::Observed {
                counts: AgentCounts::default(),
                rows: vec![AgentRow {
                    kind: "codex".into(),
                    agent_id: "session".into(),
                    branch: Some("main".into()),
                    status,
                    phase: rimz::agents::TurnPhase::default(),
                    last_seen: Timestamp::now(),
                    handle: "@fox".into(),
                    name: None,
                    account: "codex@team".parse().unwrap(),
                    turn_error: Some("reason".into()),
                    attributed_to_account: attributed,
                    compaction_lowered: None,
                    mod_missing: false,
                    mod_signals_missing: Vec::new(),
                    mod_blocked: None,
                    restartable,
                    historical: false,
                }],
            }),
            ..report_fixture()
        };
        let mut tally = Tally::default();
        let body = strip(|w| render_agents(w, &report, &mut tally));
        assert!(
            body.contains("@fox") && body.contains("codex@team") && body.contains("reason"),
            "{body}"
        );
        assert!(!body.contains("fix:"), "{body}");
        assert_eq!(tally.alarms.len(), problems, "{body}");
        assert_eq!(tally.warns.len(), warnings, "{body}");
        let closing = strip(|w| render_tally(w, &tally));
        assert!(closing.contains(fix), "{closing}");
        if attributed {
            assert!(!closing.contains("fix:"), "{closing}");
        }
    }
}

#[test]
fn agent_findings_pair_a_differing_name_and_keep_the_restart_command_bare() {
    use super::super::model::AgentRow;
    let report = DoctorReport {
        agents: Some(AgentRollup::Observed {
            counts: AgentCounts::default(),
            rows: vec![AgentRow {
                kind: "codex".into(),
                agent_id: "session".into(),
                branch: Some("main".into()),
                status: AgentStatus::Failed,
                phase: rimz::agents::TurnPhase::default(),
                last_seen: Timestamp::now(),
                handle: "@fox".into(),
                name: Some("round-binder".into()),
                account: "codex@team".parse().unwrap(),
                turn_error: Some("reason".into()),
                attributed_to_account: false,
                compaction_lowered: None,
                mod_missing: false,
                mod_signals_missing: Vec::new(),
                mod_blocked: None,
                restartable: true,
                historical: false,
            }],
        }),
        ..report_fixture()
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_agents(w, &report, &mut tally));
    assert_eq!(
        crate::cli::render::cell_under(&body, "NAME", "@fox"),
        "@round-binder"
    );
    let closing = strip(|w| render_tally(w, &tally));
    assert!(
        closing.contains("@fox (@round-binder) on codex@team is failed: reason"),
        "{closing}"
    );
    assert!(closing.contains("rimz agents restart @fox"), "{closing}");
    assert!(!closing.contains("restart @fox ("), "{closing}");
}

#[test]
fn agent_table_names_a_differing_name_in_its_own_column() {
    use super::super::model::AgentRow;
    let row = |handle: &str, name: &str| AgentRow {
        kind: "codex".into(),
        agent_id: name.into(),
        branch: Some("main".into()),
        status: AgentStatus::Running,
        phase: rimz::agents::TurnPhase::default(),
        last_seen: Timestamp::now(),
        handle: handle.into(),
        name: Some(name.into()),
        account: "codex@team".parse().unwrap(),
        turn_error: None,
        attributed_to_account: false,
        compaction_lowered: None,
        mod_missing: false,
        mod_signals_missing: Vec::new(),
        mod_blocked: None,
        restartable: true,
        historical: false,
    };
    let report = DoctorReport {
        agents: Some(AgentRollup::Observed {
            counts: AgentCounts::default(),
            rows: vec![row("@fox", "round-binder"), row("@sol", "sol")],
        }),
        ..report_fixture()
    };
    let body = strip(|w| render_agents(w, &report, &mut Tally::default()));
    assert_eq!(
        crate::cli::render::cell_under(&body, "HANDLE", "@fox"),
        "@fox"
    );
    assert_eq!(
        crate::cli::render::cell_under(&body, "NAME", "@fox"),
        "@round-binder"
    );
    assert_eq!(crate::cli::render::cell_under(&body, "NAME", "@sol"), "-");
    assert_eq!(
        crate::cli::render::cell_under(&body, "ACCOUNT", "@sol"),
        "codex@team"
    );
}

#[test]
fn compaction_lowered_counts_one_or_several_agents_with_closing_fixes() {
    use super::super::model::{AgentRow, CompactionLowered};
    for count in [1, 2] {
        let rows = ["@otter", "@fox"]
            .into_iter()
            .take(count)
            .map(|handle| AgentRow {
                kind: "codex".into(),
                agent_id: handle.into(),
                branch: Some("main".into()),
                status: AgentStatus::Running,
                phase: Default::default(),
                last_seen: Timestamp::now(),
                handle: handle.into(),
                name: None,
                account: "codex@default".parse().unwrap(),
                turn_error: None,
                attributed_to_account: false,
                restartable: true,
                historical: false,
                mod_missing: false,
                mod_signals_missing: Vec::new(),
                mod_blocked: None,
                compaction_lowered: Some(CompactionLowered {
                    configured: 372_000,
                    effective: 244_800,
                    model: "gpt-6-sol".into(),
                    raw_window: 272_000,
                    max_window: Some(872_000),
                    fix: "set `model_context_window` in /account/config.toml".into(),
                }),
            })
            .collect();
        let report = DoctorReport {
            agents: Some(AgentRollup::Observed {
                counts: AgentCounts {
                    running: count,
                    ..Default::default()
                },
                rows,
            }),
            ..report_fixture()
        };
        let mut tally = Tally::default();
        let body = strip(|w| render_agents(w, &report, &mut tally));
        let sentence = "372k lowered to 244k: gpt-6-sol runs a 272k window";
        assert_eq!(body.matches(sentence).count(), count, "{body}");
        assert_eq!(tally.warns.len(), count);
        assert!(tally.alarms.is_empty());
        assert!(
            !body.contains("model_context_window"),
            "remedies belong in the closing block"
        );
        let closing = strip(|w| render_tally(w, &tally));
        assert_eq!(
            closing
                .matches("set `model_context_window` in /account/config.toml")
                .count(),
            1,
            "{closing}"
        );
        for handle in ["@otter", "@fox"].into_iter().take(count) {
            assert_eq!(body.matches(handle).count(), 1, "{body}");
        }
        insta::assert_snapshot!(
            format!("compaction_lowered_{count}"),
            format!("{body}\n{closing}")
        );
    }
}

#[test]
fn mod_missing_warns_per_session_with_its_restart_in_the_closing_fix() {
    use super::super::model::AgentRow;
    for count in [1, 2] {
        let rows = [("@otter", true), ("@fox", false)]
            .into_iter()
            .take(count)
            .map(|(handle, restartable)| AgentRow {
                kind: "claude".into(),
                agent_id: handle.into(),
                branch: Some("main".into()),
                status: AgentStatus::Idle,
                phase: Default::default(),
                last_seen: Timestamp::now(),
                handle: handle.into(),
                name: None,
                account: "claude@default".parse().unwrap(),
                turn_error: None,
                attributed_to_account: false,
                compaction_lowered: None,
                mod_missing: true,
                mod_signals_missing: Vec::new(),
                mod_blocked: None,
                restartable,
                historical: false,
            })
            .collect();
        let report = DoctorReport {
            agents: Some(AgentRollup::Observed {
                counts: AgentCounts {
                    idle: count,
                    ..Default::default()
                },
                rows,
            }),
            ..report_fixture()
        };
        let mut tally = Tally::default();
        let body = strip(|w| render_agents(w, &report, &mut tally));
        assert_eq!(
            body.matches("the RimZ mod never reported").count(),
            count,
            "{body}"
        );
        assert!(
            !body.contains("hooks install"),
            "remedies belong in the closing block"
        );
        assert_eq!(tally.warns.len(), count);
        assert!(tally.alarms.is_empty());
        let closing = strip(|w| render_tally(w, &tally));
        assert_eq!(
            closing
                .matches("run `rimz hooks install claude`, then `rimz agents restart @otter`")
                .count(),
            1,
            "{closing}"
        );
        assert_eq!(
            closing
                .matches("run `rimz hooks install claude`, then a new session")
                .count(),
            count - 1,
            "{closing}"
        );
        assert!(closing.contains("`CLAUDE_CODE_PLUGIN_DIRS`"), "{closing}");
    }
}

#[test]
fn mod_signals_missing_warn_once_per_signal_with_the_reload_fix() {
    use super::super::model::{AgentRow, ModSignal};
    let row = |signals: Vec<ModSignal>| AgentRow {
        kind: "claude".into(),
        agent_id: "s".into(),
        branch: None,
        status: AgentStatus::Idle,
        phase: Default::default(),
        last_seen: Timestamp::now(),
        handle: "@otter".into(),
        name: None,
        account: "claude@default".parse().unwrap(),
        turn_error: None,
        attributed_to_account: false,
        compaction_lowered: None,
        mod_missing: false,
        mod_signals_missing: signals,
        mod_blocked: None,
        restartable: true,
        historical: false,
    };
    for (signals, expected) in [
        (
            vec![ModSignal::Readings, ModSignal::TurnReport],
            vec![
                "the RimZ mod sent no readings",
                "the RimZ mod sent no turn report",
            ],
        ),
        (
            vec![ModSignal::TurnReport],
            vec!["the RimZ mod sent no turn report"],
        ),
        (Vec::new(), Vec::new()),
    ] {
        let report = DoctorReport {
            agents: Some(AgentRollup::Observed {
                counts: AgentCounts {
                    idle: 1,
                    ..Default::default()
                },
                rows: vec![row(signals)],
            }),
            ..report_fixture()
        };
        let mut tally = Tally::default();
        let body = strip(|w| render_agents(w, &report, &mut tally));
        for reason in &expected {
            assert_eq!(body.matches(reason).count(), 1, "{body}");
        }
        assert!(!body.contains("never reported"), "{body}");
        assert_eq!(tally.warns.len(), expected.len(), "{body}");
        let closing = strip(|w| render_tally(w, &tally));
        assert_eq!(
            closing
                .matches(
                    "run `rimz hooks install claude`, then `rimz agents restart @otter`, to load \
                     the current mod"
                )
                .count(),
            expected.len(),
            "{closing}"
        );
    }
}

#[test]
fn mod_missing_fix_installs_into_the_rows_own_login() {
    use super::super::model::AgentRow;
    let row = |account: &str| AgentRow {
        kind: "claude".into(),
        agent_id: "s".into(),
        branch: None,
        status: AgentStatus::Idle,
        phase: Default::default(),
        last_seen: Timestamp::now(),
        handle: "@otter".into(),
        name: None,
        account: account.parse().unwrap(),
        turn_error: None,
        attributed_to_account: false,
        compaction_lowered: None,
        mod_missing: true,
        mod_signals_missing: Vec::new(),
        mod_blocked: None,
        restartable: true,
        historical: false,
    };
    assert!(
        mod_missing_fix(&row("claude@default"))
            .starts_with("run `rimz hooks install claude`, then `rimz agents restart @otter`")
    );
    assert!(
        mod_missing_fix(&row("claude@work"))
            .starts_with("run `rimz accounts add claude work`, then `rimz agents restart @otter`")
    );
}

#[test]
fn terminal_section_renders_depth_signals_and_fix() {
    let terminal = Terminal {
        truecolor_advertised: false,
        resolved_depth: "256",
        term: Some("xterm-256color".to_owned()),
        terminfo_truecolor: false,
        fix: Some("set `[theme] mode = \"truecolor\"` to force RGB".to_owned()),
        ..terminal_fixture()
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_terminal(w, &terminal, &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("TERMINAL"), "section title:\n{out}");
    assert!(out.contains("256 (mode auto)"), "resolved depth:\n{out}");
    assert!(out.contains("truecolor-advertised=false"), "{out}");
    assert!(out.contains("COLORTERM=unset"), "{out}");
    assert!(out.contains("TERM=xterm-256color"), "{out}");
    assert!(out.contains("terminfo-truecolor=false"), "{out}");
    assert!(
        out.contains("mode = \"truecolor\""),
        "fix command is present:\n{out}"
    );
}

#[test]
fn packs_section_counts_modified_and_unreadable_checkouts_but_not_clean_ones() {
    use rimz::packs::{Checkout, CheckoutReport, CheckoutState};
    let commit = "a".repeat(40);
    let cases = [
        "modified",
        "many",
        "clean",
        "empty",
        "unreadable",
        "record",
        "duplicate-record",
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|case| {
            let mut config = MachineConfigHealth {
                broken_files: Vec::new(),
                definition_warnings: Vec::new(),
                launch_middleware: Some(Vec::new()),
                launch_middleware_checks: Vec::new(),
                data_sources: Vec::new(),
                data_sources_unscheduled: false,
            };
            let packs = if matches!(*case, "record" | "duplicate-record") {
                if *case == "duplicate-record" {
                    config.broken_files.push(MachineConfigProblem {
                        path: "/home/u/.rimz/packs/installed.json".into(),
                        error: "broken record".into(),
                        diagnosis: None,
                        kind: MachineConfigProblemKind::Definition,
                    });
                }
                Probe::Unavailable {
                    error: "/home/u/.rimz/packs/installed.json: broken record".into(),
                    diagnosis: None,
                }
            } else {
                Probe::Ready(CheckoutReport {
                    checkouts: if *case == "empty" {
                        Vec::new()
                    } else {
                        vec![Checkout {
                            packs: vec!["crew".parse().unwrap()],
                            source: "crew".into(),
                            commit: commit.clone(),
                            path: "/home/u/pack checkout".into(),
                            reinstall: "crew@v1".into(),
                            state: match *case {
                                "modified" => CheckoutState::Modified {
                                    head: None,
                                    changed: vec!["agents/coder.md".into()],
                                },
                                "many" => CheckoutState::Modified {
                                    head: Some("b".repeat(40)),
                                    changed: (0..50).map(|i| format!("agents/{i}.md")).collect(),
                                },
                                "unreadable" => CheckoutState::Unreadable {
                                    error: "missing .git".into(),
                                },
                                _ => CheckoutState::Clean,
                            },
                        }]
                    },
                })
            };
            let mut tally = Tally::default();
            let text = strip(|w| render_packs(w, &packs, &config, "/home/u/.rimz", &mut tally));
            let closing = strip(|w| render_tally(w, &tally));
            let expected_count = usize::from(matches!(
                *case,
                "modified" | "many" | "unreadable" | "record"
            ));
            let valid = text.contains("PACKS") == (*case != "empty")
                && tally.warns.len() == expected_count
                && tally.alarms.is_empty()
                && (!matches!(*case, "modified" | "many")
                    || (closing
                        .contains("rimz packs customize <pack>:<name> --type <type> --copy")
                        && closing.contains("existing home overrides")
                        && !text.contains("rimz packs customize")))
                && match *case {
                    "modified" => {
                        text.contains("crew")
                            && text.contains("agents/coder.md")
                            && text.contains("lost when the pack's commit moves")
                            && !text.contains("reset --hard")
                            && tally.warns.first().is_some_and(|finding| {
                                finding.fix.contains("/home/u/.rimz")
                                    && finding.fix.contains("overrides")
                                    && finding.fix.contains("git -C '")
                                    && finding.fix.contains("reset --hard")
                                    && finding.fix.contains("clean -fd")
                            })
                    }
                    "many" => {
                        let json = serde_json::to_value(&packs).unwrap();
                        [&text, &closing].iter().all(|output| {
                            output.contains("HEAD bbbbbbbbbbbb differs from aaaaaaaaaaaa, ")
                                && output
                                    .contains("agents/0.md, agents/1.md, agents/2.md, and 47 more")
                                && !output.contains("agents/3.md")
                        }) && json["ready"]["checkouts"][0]["head"] == "b".repeat(40)
                            && json["ready"]["checkouts"][0]["changed"]
                                == serde_json::json!(
                                    (0..50)
                                        .map(|i| format!("agents/{i}.md"))
                                        .collect::<Vec<_>>()
                                )
                    }
                    "unreadable" => {
                        text.contains("missing .git")
                            && tally.warns.first().is_some_and(|finding| {
                                finding.fix.contains("delete")
                                    && finding.fix.contains("rimz packs install crew@v1")
                            })
                    }
                    "record" | "duplicate-record" => text.contains("broken record"),
                    _ => true,
                };
            (valid, text, closing)
        })
        .collect();
    assert_eq!(
        actual
            .iter()
            .map(|(valid, _, _)| *valid)
            .collect::<Vec<_>>(),
        [true; 7],
        "{actual:#?}"
    );
}

#[test]
fn prompt_cache_fallback_is_always_json_and_uncounted_context_when_nonempty() {
    let mut actual = Vec::new();
    for ttl in ["1h", "off", "infinite"] {
        for kinds in [Vec::<String>::new(), vec!["amp".into(), "pi".into()]] {
            let mut report = report_fixture();
            report.prompt_cache_fallback = super::super::model::PromptCacheFallback {
                ttl: ttl.into(),
                kinds: kinds.clone(),
            };
            let json = serde_json::to_value(&report).unwrap();
            let mut tally = Tally::default();
            let text = strip(|w| render_hooks(w, &report, &mut tally));
            actual.push((
                json["prompt_cache_fallback"] == serde_json::json!({"ttl": ttl, "kinds": kinds}),
                json["schema"] == "rimz.doctor.v1",
                text.contains("prompt-cache fallback") == !kinds.is_empty(),
                kinds.is_empty()
                    || (text.contains(ttl)
                        && text.contains("amp, pi")
                        && text.contains("[harness.prompt_cache_ttl]")),
                tally.warns.is_empty() && tally.alarms.is_empty(),
            ));
        }
    }
    assert_eq!(actual, [(true, true, true, true, true); 6]);
}

#[test]
fn soft_compact_skips_are_json_and_uncounted_context_only_when_detected() {
    let mut report = report_fixture();
    let mut tally = Tally::default();
    assert!(!strip(|w| render_hooks(w, &report, &mut tally)).contains("smart-compaction reminder"));
    assert_eq!(
        serde_json::to_value(&report).unwrap()["soft_compact_skips"],
        serde_json::json!([])
    );
    report.soft_compact_skips = vec![super::super::model::SoftCompactSkipRow {
        kind: "amp".into(),
        reason: rimz::agents::SoftCompactSkip::NoCompactCommand,
    }];
    let text = strip(|w| render_hooks(w, &report, &mut tally));
    assert!(
        text.contains("mid-turn smart-compaction reminder skipped: amp (no compact command)"),
        "{text}"
    );
    assert!(
        text.contains(
            "only the mid-turn reminder is off; an auto-compact ceiling still compacts where the provider or RimZ enforces one"
        ),
        "{text}"
    );
    assert!(
        !text.contains("each agent's"),
        "amp enforces no ceiling: {text}"
    );
    assert_eq!(
        serde_json::to_value(&report).unwrap()["soft_compact_skips"],
        serde_json::json!([{"kind": "amp", "reason": "no_compact_command"}])
    );
    assert!(tally.warns.is_empty() && tally.alarms.is_empty());
}

#[test]
fn a_shipped_mcp_server_is_json_and_an_uncounted_note() {
    let mut report = report_fixture();
    let mut tally = Tally::default();
    assert!(!strip(|w| render_hooks(w, &report, &mut tally)).contains("MCP server"));
    report.mcp_servers = vec![
        super::super::model::McpServerRow {
            kind: "antigravity".into(),
            name: "rimz_tools",
            config: "/h/.gemini/config/plugins/rimz/mcp_config.json".into(),
            status: "current",
            fix: None,
        },
        super::super::model::McpServerRow {
            kind: "antigravity".into(),
            name: "rimz_tools",
            config: "/g/mcp_config.json".into(),
            status: "missing",
            fix: Some("run `rimz hooks install antigravity`".into()),
        },
    ];
    let text = strip(|w| render_hooks(w, &report, &mut tally));
    for expected in [
        "antigravity: RimZ's MCP server ships as `rimz_tools` in /h/.gemini/config/plugins/rimz/mcp_config.json\n",
        "antigravity: RimZ's MCP server `rimz_tools` is missing in /g/mcp_config.json\n      run `rimz hooks install antigravity`\n",
    ] {
        assert!(text.contains(expected), "missing {expected}:\n{text}");
    }
    assert_eq!(
        serde_json::to_value(&report).unwrap()["mcp_servers"][1],
        serde_json::json!({"kind": "antigravity", "name": "rimz_tools",
            "config": "/g/mcp_config.json", "status": "missing",
            "fix": "run `rimz hooks install antigravity`"})
    );
    assert!(tally.warns.is_empty() && tally.alarms.is_empty());
}

#[test]
fn hooks_section_renders_glyph_status_and_fix() {
    let report = DoctorReport {
        hooks: vec![
            HookRow {
                kind: "claude".to_owned(),
                detected: true,
                status: HookStatus::Installed,
            },
            HookRow {
                kind: "codex".to_owned(),
                detected: true,
                status: HookStatus::NotInstalled {
                    fix: "run `rimz hooks install codex` to wire codex agents".to_owned(),
                },
            },
            HookRow {
                kind: "amp".to_owned(),
                detected: true,
                status: HookStatus::InstalledDisabled {
                    fix: "enable hooks in the provider settings".into(),
                },
            },
            HookRow {
                kind: "droid".to_owned(),
                detected: true,
                status: HookStatus::InstalledDisabled {
                    fix: "enable hooks in the provider settings".into(),
                },
            },
            HookRow {
                kind: "kiro".to_owned(),
                detected: false,
                status: HookStatus::Unsupported {
                    reason: "unsupported hooks".to_owned(),
                },
            },
            HookRow {
                kind: "grok".to_owned(),
                detected: false,
                status: HookStatus::NotDetected,
            },
        ],
        ..report_fixture()
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_hooks(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });
    for expected in [
        "HOOKS",
        "1 reporting to RimZ: claude",
        "✗",
        "not installed",
        "rimz hooks install codex",
        "not found on this machine: grok, kiro",
        "RimZ offers their hooks as soon as one appears",
        "✗ 1 problem in HOOKS",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }
    assert!(!out.contains("unsupported"), "{out}");
    let (body, closing) = out.split_once("✗ 1 problem in HOOKS").unwrap();
    assert!(
        !body.contains("FIX") && !body.contains("rimz hooks install"),
        "{out}"
    );
    assert!(closing.contains("✗ HOOKS: codex not installed"), "{out}");
    assert!(out.contains("! 2 warnings in HOOKS"), "{out}");
    let grouped = "! HOOKS: 2 findings: amp installed, disabled, droid installed, disabled";
    assert!(closing.contains(grouped), "{out}");
    assert!(closing.find("✗ HOOKS:").unwrap() < closing.find(grouped).unwrap());
    assert_eq!(closing.matches("fix: enable hooks").count(), 1, "{out}");
    assert!(
        closing.contains("      fix: run `rimz hooks install codex`"),
        "{out}"
    );
    assert!(
        !out.lines()
            .any(|line| line.contains("claude") && line.contains('│')),
        "a working agent never spends a table row:\n{out}"
    );
}

#[test]
fn hooks_section_counts_customization_budgets_past_the_margin() {
    use crate::cli::doctor::model::CustomizationBudgetRow;

    let ok_report = DoctorReport {
        hooks: vec![HookRow {
            kind: "antigravity".to_owned(),
            detected: true,
            status: HookStatus::Installed,
        }],
        customization_budgets: vec![CustomizationBudgetRow {
            kind: "antigravity".to_owned(),
            estimated_tokens: 5_011,
            warn_tokens: 16_000,
            limit_tokens: 20_000,
            unhidden_rimz_agents: 0,
            status: "ok",
            fix: None,
        }],
        ..report_fixture()
    };
    let mut ok_tally = Tally::default();
    let ok_out = strip(|w| render_hooks(w, &ok_report, &mut ok_tally));
    assert_eq!(ok_tally.alarms.len(), 0, "{ok_out}");
    assert!(
        ok_out.contains("antigravity: ~5,011 / 20,000 customization tokens (estimate)"),
        "{ok_out}"
    );

    for (status, tokens, marker) in [
        ("near_limit", 16_500, "near budget"),
        ("over_limit", 21_400, "over budget"),
    ] {
        let fix = "trim skills under ~/.gemini";
        let report = DoctorReport {
            hooks: vec![HookRow {
                kind: "antigravity".to_owned(),
                detected: true,
                status: HookStatus::Installed,
            }],
            customization_budgets: vec![CustomizationBudgetRow {
                kind: "antigravity".to_owned(),
                estimated_tokens: tokens,
                warn_tokens: 16_000,
                limit_tokens: 20_000,
                unhidden_rimz_agents: 0,
                status,
                fix: Some(fix.to_owned()),
            }],
            ..report_fixture()
        };
        let out = strip(|w| {
            let mut tally = Tally::default();
            render_hooks(w, &report, &mut tally)?;
            assert_eq!(tally.alarms.len(), 1, "{status}");
            render_tally(w, &tally)
        });
        let (body, closing) = out.split_once("✗ 1 problem in HOOKS").expect(&out);
        assert!(body.contains(marker), "{out}");
        assert!(
            !body.contains(fix),
            "remedy belongs in closing block:\n{out}"
        );
        assert!(closing.contains(&format!("fix: {fix}")), "{out}");
    }
}

#[test]
fn hooks_section_renders_outdated_files_only_in_the_closing_fix() {
    for paths in [
        vec!["/srv/pi/rimz.ts"],
        vec!["/srv/pi/rimz.ts", "/srv/pi/settings.json"],
    ] {
        let files: Vec<std::path::PathBuf> = paths.iter().map(Into::into).collect();
        let fix = format!("run `rimz hooks install pi` to update {}", paths.join(", "));
        let report = DoctorReport {
            hooks: vec![
                HookRow {
                    kind: "claude".into(),
                    detected: true,
                    status: HookStatus::Installed,
                },
                HookRow {
                    kind: "pi".into(),
                    detected: true,
                    status: HookStatus::Outdated {
                        files: files.clone(),
                        fix: fix.clone(),
                    },
                },
            ],
            ..report_fixture()
        };
        let mut tally = Tally::default();
        let body = strip(|w| render_hooks(w, &report, &mut tally));
        assert!(
            body.lines()
                .any(|line| line.split_whitespace().eq(["!", "pi", "out", "of", "date"])),
            "{body}"
        );
        assert!(body.contains("2 reporting to RimZ: claude, pi"), "{body}");
        assert!(
            !body.contains("/srv/") && !body.contains("rimz hooks install"),
            "{body}"
        );
        assert_eq!(tally.warns.len(), 1, "{body}");
        assert!(tally.alarms.is_empty(), "{body}");
        let closing = strip(|w| render_tally(w, &tally));
        assert!(closing.contains("! HOOKS: pi out of date"), "{closing}");
        assert!(closing.contains(&format!("fix: {fix}")), "{closing}");
        assert_eq!(
            serde_json::to_value(&report).unwrap()["hooks"][1]["status"],
            serde_json::json!({
                "state": "outdated", "files": files, "fix": fix,
            })
        );
    }
}

#[test]
fn hooks_section_counts_a_lone_outdated_agent_as_reporting() {
    let report = DoctorReport {
        hooks: vec![HookRow {
            kind: "pi".into(),
            detected: true,
            status: HookStatus::Outdated {
                files: vec!["/srv/pi/rimz.ts".into()],
                fix: "run `rimz hooks install pi` to update /srv/pi/rimz.ts".into(),
            },
        }],
        ..report_fixture()
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_hooks(w, &report, &mut tally));
    assert!(body.contains("1 reporting to RimZ: pi"), "{body}");
    assert!(!body.contains("no agent reports"), "{body}");
    assert_eq!(body.matches("pi").count(), 2, "{body}");
}

#[test]
fn hooks_section_renders_blocked_upgrade_fix() {
    let report = DoctorReport {
        hooks: vec![HookRow {
            kind: "opencode".to_owned(),
            detected: true,
            status: HookStatus::Blocked {
                fix: "run `opencode upgrade --major`".to_owned(),
            },
        }],
        ..report_fixture()
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_hooks(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("blocked"), "{out}");
    assert!(out.contains("opencode upgrade --major"), "{out}");
    assert!(out.contains('✗'), "{out}");
}

#[test]
fn accounts_section_alarms_only_for_the_room_account_it_cannot_launch_into() {
    let row = |name: &str, room: bool, problem: Option<&str>| AccountRow {
        kind: "claude".to_owned(),
        name: name.to_owned(),
        home: (name != "default").then(|| format!("/srv/{name}")),
        room,
        machine_default: false,
        default_for: rimz::room::Scopes::default(),
        problem: problem.map(|text| text.to_owned().into()),
        outdated: None,
        usage: None,
    };
    let accounts = Probe::Ready(Accounts {
        rows: vec![
            row("default", false, None),
            row("travel", true, Some("unknown claude account `travel`")),
            row("work", false, Some("RimZ hooks are missing")),
        ],
    });
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_accounts(w, &accounts, &mut tally)?;
        render_tally(w, &tally)
    });
    for expected in [
        "ACCOUNTS",
        "unknown claude account `travel`",
        "RimZ hooks are missing",
        "/srv/work",
        "1 problem in ACCOUNTS",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }

    let quiet = strip(|w| {
        render_accounts(
            w,
            &Probe::Ready(Accounts { rows: Vec::new() }),
            &mut Tally::default(),
        )
    });
    assert!(quiet.is_empty(), "no accounts, no section:\n{quiet}");
}

#[test]
fn accounts_section_warns_for_outdated_integrations_below_launch_problems() {
    for room in [false, true] {
        let fix = "run `rimz accounts add claude work` to update /srv/work/settings.json";
        let mut accounts = Probe::Ready(Accounts {
            rows: vec![AccountRow {
                kind: "claude".into(),
                name: "work".into(),
                home: Some("/srv/work".into()),
                room,
                machine_default: false,
                default_for: Default::default(),
                usage: None,
                problem: None,
                outdated: Some(OutdatedIntegration {
                    files: vec!["/srv/work/settings.json".into()],
                    fix: fix.into(),
                }),
            }],
        });
        let mut tally = Tally::default();
        let body = strip(|w| render_accounts(w, &accounts, &mut tally));
        assert!(
            body.lines().any(|line| line.split_whitespace().eq([
                "!",
                "claude",
                "work",
                "/srv/work",
                "integration",
                "out",
                "of",
                "date",
                "-"
            ])),
            "{body}"
        );
        assert!(
            !body.contains("settings.json") && !body.contains("rimz accounts add"),
            "{body}"
        );
        assert_eq!(tally.warns.len(), 1, "{body}");
        assert!(tally.alarms.is_empty(), "{body}");
        let closing = strip(|w| render_tally(w, &tally));
        assert!(
            closing.contains("! ACCOUNTS: claude@work: integration out of date"),
            "{closing}"
        );
        assert!(closing.contains(&format!("fix: {fix}")), "{closing}");

        let Probe::Ready(rows) = &mut accounts else {
            unreachable!()
        };
        rows.rows[0].usage = Some(super::super::model::AccountUsage {
            read_at: Timestamp::now(),
            standing: super::super::model::AccountStanding::Spent,
            resets_at: None,
            agents: vec!["@fox".into()],
        });
        let mut tally = Tally::default();
        let body = strip(|w| render_accounts(w, &accounts, &mut tally));
        assert!(
            body.contains("integration out of date; 1 agent paused or failed on it: @fox"),
            "{body}"
        );

        let Probe::Ready(rows) = &mut accounts else {
            unreachable!()
        };
        rows.rows[0].problem = Some("hooks disabled".to_owned().into());
        let mut tally = Tally::default();
        let body = strip(|w| render_accounts(w, &accounts, &mut tally));
        assert!(
            body.contains("hooks disabled") && !body.contains("integration out of date"),
            "{body}"
        );
        assert_eq!(tally.alarms.len(), usize::from(room));
        assert_eq!(tally.warns.len(), usize::from(!room));
        assert!(
            serde_json::to_value(&accounts).unwrap()["ready"]["rows"][0]["outdated"].is_object()
        );
    }
}

#[test]
fn accounts_section_speaks_the_accounts_list_vocabulary() {
    let mut accounts = Probe::Ready(Accounts {
        rows: vec![AccountRow {
            kind: "codex".to_owned(),
            name: "team".to_owned(),
            home: Some("/srv/team".to_owned()),
            room: true,
            machine_default: true,
            default_for: rimz::room::Scopes::default(),
            problem: None,
            outdated: None,
            usage: None,
        }],
    });
    let out = strip(|w| render_accounts(w, &accounts, &mut Tally::default()));
    let header = out.lines().find(|line| line.contains("KIND"));
    assert!(
        header.is_some_and(|line| line.ends_with("STATUS  DEFAULT FOR")),
        "{out}"
    );
    let row = out.lines().find(|line| line.contains("team"));
    assert!(row.is_some_and(|line| line.ends_with("ready   -")), "{out}");
    assert!(
        !out.contains("launch default") && !out.contains("yes"),
        "{out}"
    );
    use super::super::model::{AccountStanding, AccountUsage};
    for standing in [
        AccountStanding::Spent,
        AccountStanding::Exhausted,
        AccountStanding::Ready,
    ] {
        let Probe::Ready(rows) = &mut accounts else {
            unreachable!()
        };
        rows.rows[0].usage = Some(AccountUsage {
            read_at: Timestamp::now() - std::time::Duration::from_secs(120),
            standing,
            resets_at: (standing == AccountStanding::Spent)
                .then(|| Timestamp::now() + std::time::Duration::from_secs(3600)),
            agents: if standing == AccountStanding::Ready {
                vec![]
            } else {
                vec!["@fox".into()]
            },
        });
        let mut tally = Tally::default();
        let body = strip(|w| render_accounts(w, &accounts, &mut tally));
        assert!(body.contains("read 2m ago"), "{body}");
        if standing != AccountStanding::Ready {
            assert!(body.contains("1 agent paused or failed"), "{body}");
        }
        assert!(tally.alarms.is_empty(), "{body}");
        assert_eq!(
            tally.warns.len(),
            usize::from(standing == AccountStanding::Exhausted),
            "{body}"
        );
        match standing {
            AccountStanding::Spent => assert!(
                body.contains('▸') && body.contains("spent, resets in") && body.contains("@fox"),
                "{body}"
            ),
            AccountStanding::Exhausted => {
                let closing = strip(|w| render_tally(w, &tally));
                assert!(closing.contains("read 2m ago"), "{closing}");
                assert!(
                    closing.contains("fix: add credits to the account\n"),
                    "{closing}"
                );
                assert!(!closing.contains("move those agents"), "{closing}");
            }
            AccountStanding::Ready => assert!(body.contains("ready, read 2m ago"), "{body}"),
        }
    }
}

#[test]
fn account_error_fixes_only_appear_in_the_closing_block() {
    use rimz::agents::BirthLoginErr;
    let kind = rimz::ids::AgentKind::new_unchecked("codex");
    for error in [
        BirthLoginErr::MachineUnknown {
            kind: kind.clone(),
            name: "work".parse().unwrap(),
            configured: vec![],
            path: "/accounts.toml".into(),
        },
        BirthLoginErr::MissingHome {
            kind: kind.clone(),
            name: "work".parse().unwrap(),
            home: "/missing".into(),
        },
        BirthLoginErr::HooksMissing {
            kind: kind.clone(),
            name: "work".parse().unwrap(),
            home: "/home/work".into(),
        },
    ] {
        let accounts = Probe::Ready(Accounts {
            rows: vec![AccountRow {
                kind: "codex".into(),
                name: "work".into(),
                home: None,
                room: true,
                machine_default: false,
                default_for: Default::default(),
                usage: None,
                outdated: None,
                problem: Some(error.into()),
            }],
        });
        let mut tally = Tally::default();
        let body = strip(|w| render_accounts(w, &accounts, &mut tally));
        assert!(!body.contains("rimz accounts"), "{body}");
        let closing = strip(|w| render_tally(w, &tally));
        assert!(
            closing.contains("fix: run `rimz accounts add codex work`"),
            "{closing}"
        );
    }
}

#[test]
fn loop_worktree_holders_render_without_audit_and_do_not_raise_tally() {
    let tasks = LoopTasks {
        tasks: vec![LoopTaskRow {
            name: "nightly".into(),
            spec: "claude".into(),
            when: "on ci.failed".into(),
            root: "/repo".into(),
            valid: true,
            room_open: true,
            holds_worktrees: vec![super::super::model::HeldWorktree {
                path: "/trees/renamed-directory".into(),
                name: "followup".into(),
            }],
            fix: None,
        }],
        timer: LoopTimer::NotInstalled,
        unscheduled: Vec::new(),
        record_error: None,
        throttle_holds: Vec::new(),
    };
    let mut tally = Tally::default();
    let out = strip(|w| {
        render_loop(w, &tasks, &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(
        out.contains("nightly") && out.contains("holds worktree followup"),
        "{out}"
    );
    assert!(tally.warns.is_empty());
    assert!(tally.alarms.is_empty());
}

#[test]
fn throttle_holds_name_the_problem_and_put_repairs_in_the_closing_fixes() {
    use rimz::harness::throttle::DiagnosticHold;
    use rimz::ids::HoldKind;

    let holds = [
        DiagnosticHold {
            hold: HoldKind::Disk,
            text: "free disk 12 GB < 20 GB at /repo".into(),
            disk_path: Some("/repo".into()),
        },
        DiagnosticHold {
            hold: HoldKind::Disk,
            text: "free disk 12 GB < 20 GB at /worktrees".into(),
            disk_path: Some("/worktrees".into()),
        },
        DiagnosticHold {
            hold: HoldKind::Store,
            text: "cannot count open agents: workspace ws_broken unreadable: torn log".into(),
            disk_path: None,
        },
    ];
    for count in [1, 3] {
        let tasks = LoopTasks {
            tasks: Vec::new(),
            timer: LoopTimer::NotInstalled,
            unscheduled: Vec::new(),
            record_error: None,
            throttle_holds: holds[..count].to_vec(),
        };
        let mut tally = Tally::default();
        let body = strip(|w| render_loop(w, &tasks, &mut tally));
        assert!(
            body.contains("disk floor") && body.contains(&holds[0].text),
            "{body}"
        );
        assert!(
            !body.contains("lower") && !body.contains("repair or remove"),
            "{body}"
        );
        let closing = strip(|w| render_tally(w, &tally));
        assert!(
            closing.contains(
                "free space at /repo or lower `[throttle] min-disk` in ~/.rimz/config.toml"
            ),
            "{closing}"
        );
        if count > 1 {
            assert!(
                body.contains("agent count") && body.contains(&holds[2].text),
                "{body}"
            );
            assert!(closing.contains("free space at /worktrees"), "{closing}");
            assert!(
                closing.contains(concat!(
                    "repair or remove the workspace named above, or unset `[throttle] max-parallel-agents` ",
                    "and `max-parallel-automation` in ~/.rimz/config.toml",
                )),
                "{closing}"
            );
        }
        assert_eq!(tally.warns.len(), count);
        assert!(tally.alarms.is_empty());
    }
}

#[test]
fn loop_section_lists_tasks_and_flags_invalid_ones() {
    let loop_tasks = LoopTasks {
        tasks: vec![
            LoopTaskRow {
                name: "morning".to_owned(),
                spec: "claude".to_owned(),
                when: "07:00 on weekdays".to_owned(),
                root: "/home/you/code/app".to_owned(),
                valid: true,
                room_open: true,
                holds_worktrees: Vec::new(),
                fix: None,
            },
            LoopTaskRow {
                name: "broken".to_owned(),
                spec: "codex".to_owned(),
                when: "invalid: bad time".to_owned(),
                root: "/home/you/code/other".to_owned(),
                valid: false,
                room_open: false,
                holds_worktrees: Vec::new(),
                fix: None,
            },
        ],
        timer: LoopTimer::NotInstalled,
        unscheduled: Vec::new(),
        record_error: None,
        throttle_holds: Vec::new(),
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_loop(w, &loop_tasks, &mut tally)
    });
    assert!(out.contains("LOOP TASKS"), "section title:\n{out}");
    assert!(out.contains("2 tasks, 1 needs you"), "{out}");
    assert!(!out.contains("morning"), "{out}");
    assert!(
        out.contains("broken") && out.contains("invalid: bad time"),
        "{out}"
    );
    assert!(
        out.contains('✗'),
        "an invalid schedule carries a cross:\n{out}"
    );
    assert!(
        out.contains("rimz loop list"),
        "the installed-state hint is present:\n{out}"
    );
}

#[test]
fn loop_section_escapes_control_chars_and_newlines_in_task_name_and_fix() {
    let raw_name = "x\u{1b}[2J\nFAKE";
    let escaped = r"x\u{1b}[2J\nFAKE";
    let loop_tasks = LoopTasks {
        tasks: vec![LoopTaskRow {
            name: raw_name.to_owned(),
            spec: "<invalid>".to_owned(),
            when: format!("invalid: bad name `{raw_name}`"),
            root: "/home/you/code/app".to_owned(),
            valid: false,
            room_open: false,
            holds_worktrees: Vec::new(),
            fix: Some(format!(
                "repair or remove `[tasks.{raw_name}]` in /repo/.rimz/config.toml"
            )),
        }],
        timer: LoopTimer::NotInstalled,
        unscheduled: Vec::new(),
        record_error: None,
        throttle_holds: Vec::new(),
    };
    let mut tally = Tally::default();
    let mut buf = Vec::new();
    render_loop(&mut buf, &loop_tasks, &mut tally).unwrap();
    let rendered = String::from_utf8(buf).unwrap();
    assert!(
        !rendered.contains("\u{1b}[2J"),
        "raw ESC leaked into render_loop:\n{rendered:?}"
    );
    assert!(
        !rendered.lines().any(|line| line.starts_with("FAKE")),
        "forged newline leaked into render_loop:\n{rendered}"
    );
    assert!(rendered.contains(escaped), "{rendered}");
    assert_eq!(tally.alarms.len(), 1);
    let alarm = &tally.alarms[0];
    assert!(
        !alarm.text.contains('\u{1b}') && !alarm.text.contains('\n'),
        "{:?}",
        alarm.text
    );
    assert!(
        !alarm.fix.contains('\u{1b}') && !alarm.fix.contains('\n'),
        "{:?}",
        alarm.fix
    );
    assert!(alarm.text.contains(escaped), "{}", alarm.text);
    assert!(
        alarm.fix.contains(&format!("[tasks.{escaped}]")),
        "{}",
        alarm.fix
    );
}

#[test]
fn mux_section_shows_backend_socket() {
    let mux = mux_fixture();
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)
    });
    assert!(out.contains("MULTIPLEXER"), "{out}");
    // The RimZ-owned endpoint, not the user's default server.
    assert!(out.contains("/run/user/1001/rimz/tmux/server"), "{out}");
    assert!(!out.contains("daemon tab"), "{out}");
}

#[test]
fn mux_section_names_a_stranded_legacy_session_with_its_fix() {
    let mux = Mux {
        legacy_session: Some(LegacySession {
            session: "rimz-project-a1b2c3".to_owned(),
            socket: "/tmp/tmux-1001/default".to_owned(),
            fix: "tmux -S /tmp/tmux-1001/default kill-session -t rimz-project-a1b2c3".to_owned(),
        }),
        ..mux_fixture()
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(out.contains("legacy session"), "{out}");
    // Session-scoped: the user's other sessions on that server survive.
    assert!(out.contains("kill-session -t rimz-project-a1b2c3"), "{out}");
    assert!(!out.contains("kill-server"), "{out}");
}

fn log_issue(
    summary: &str,
    state: DoctorState,
    impact: DoctorImpact,
    occurrences: usize,
) -> MuxLogIssue {
    MuxLogIssue {
        source_severity: "error".to_owned(),
        state,
        impact,
        summary: summary.to_owned(),
        occurrences,
        first_occurrence: None,
        last_occurrence: None,
        samples: vec!["ERROR raw record text".to_owned()],
        evidence_truncated: false,
    }
}

/// A span is worth naming only when it covers real time. A burst inside one
/// second reads as a broken clock if it is reported as "over 0s".
#[test]
fn issue_span_names_a_real_span_and_drops_a_sub_second_one() {
    let now = jiff::Timestamp::now();
    let spanned = |first_ms: i64, last_ms: i64| {
        let mut issue = log_issue("boom", DoctorState::Investigate, DoctorImpact::Warn, 4);
        issue.first_occurrence = Some(now - jiff::SignedDuration::from_millis(first_ms));
        issue.last_occurrence = Some(now - jiff::SignedDuration::from_millis(last_ms));
        issue_span(&issue)
    };

    // Four hits spread over two minutes: the span is the finding.
    assert!(
        spanned(125_000, 5_000).starts_with("4× over 2m, last "),
        "{}",
        spanned(125_000, 5_000)
    );
    // Four hits inside one second: no span worth printing, just the recency.
    let burst = spanned(3_600_400, 3_600_000);
    assert!(!burst.contains("over"), "sub-second span is named: {burst}");
    assert!(burst.starts_with("4×, "), "{burst}");
}

#[test]
fn mux_log_spends_lines_on_issues_and_counts_the_lifecycle_noise() {
    let mux = Mux {
        log: MuxLog::Ready {
            path: "/tmp/zellij-log/zellij.log".to_owned(),
            scope: LogScope::HostUser { uid: 1001 },
            size_bytes: 3_500_000,
            scanned_bytes: 262_144,
            logical_records: 900,
            records_before_cutoff: 812,
            since: Some(Timestamp::now() - std::time::Duration::from_secs(300)),
            problem_records: 1_190,
            omitted_issue_groups: 0,
            log_text_omitted: false,
            issues: vec![
                log_issue(
                    "a client left the session",
                    DoctorState::Expected,
                    DoctorImpact::Info,
                    1_000,
                ),
                log_issue(
                    "zellij acknowledged CliPipe late (the action still ran)",
                    DoctorState::Expected,
                    DoctorImpact::Info,
                    180,
                ),
                log_issue(
                    "plugin pane queries timed out",
                    DoctorState::Investigate,
                    DoctorImpact::Warn,
                    10,
                ),
            ],
        },
        ..mux_fixture()
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)
    });

    assert!(
        out.contains("plugin pane queries timed out (10×)"),
        "an open issue leads with what it means and how often:\n{out}"
    );
    assert!(
        out.contains("1180 records are routine room lifecycle"),
        "expected records are counted, never listed one line each:\n{out}"
    );
    assert!(
        out.lines()
            .filter(|line| line.contains("a client left the session"))
            .count()
            == 1,
        "the fold names an expected group once:\n{out}"
    );
    assert!(
        !out.contains("ERROR raw record text"),
        "raw evidence is for alarms alone:\n{out}"
    );
    assert!(
        out.contains("read last 256 KB of 3.3 MB") && out.contains("812 older records dismissed"),
        "the log line says how far back the verdict reaches:\n{out}"
    );
}

#[test]
fn mux_log_names_omitted_text_only_when_requested() {
    for log_text_omitted in [false, true] {
        let mux = Mux {
            log: MuxLog::Ready {
                path: "/tmp/zellij.log".to_owned(),
                scope: LogScope::Server,
                size_bytes: 0,
                scanned_bytes: 0,
                logical_records: 0,
                records_before_cutoff: 0,
                since: None,
                problem_records: 0,
                omitted_issue_groups: 0,
                log_text_omitted,
                issues: Vec::new(),
            },
            ..mux_fixture()
        };
        let out = strip(|w| render_mux(w, &Probe::Ready(mux), &mut Tally::default()));
        assert_eq!(
            out.contains("--no-log-text: no log record text in this report"),
            log_text_omitted,
            "{out}"
        );
    }
}

#[test]
fn mux_log_carries_raw_evidence_for_an_alarm() {
    let mux = Mux {
        log: MuxLog::Ready {
            path: "/tmp/zellij-log/zellij.log".to_owned(),
            scope: LogScope::Server,
            size_bytes: 1_000,
            scanned_bytes: 1_000,
            logical_records: 4,
            records_before_cutoff: 0,
            since: None,
            problem_records: 1,
            omitted_issue_groups: 0,
            log_text_omitted: false,
            issues: vec![log_issue(
                "Panic occurred",
                DoctorState::Investigate,
                DoctorImpact::Alarm,
                1,
            )],
        },
        ..mux_fixture()
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)
    });

    assert!(out.contains("Panic occurred (once)"), "{out}");
    assert!(
        out.contains("ERROR raw record text"),
        "an alarm keeps the record a reader needs to act on it:\n{out}"
    );
}

#[test]
fn mux_log_omitted_issue_group_singular_and_plural() {
    for (omitted, expected) in [(1, "1 issue group omitted"), (3, "3 issue groups omitted")] {
        let mux = Mux {
            log: MuxLog::Ready {
                path: "/tmp/zellij-log/zellij.log".to_owned(),
                scope: LogScope::Server,
                size_bytes: 1_000,
                scanned_bytes: 1_000,
                logical_records: 10,
                records_before_cutoff: 0,
                since: None,
                problem_records: 5,
                omitted_issue_groups: omitted,
                log_text_omitted: false,
                issues: vec![log_issue(
                    "plugin pane queries timed out",
                    DoctorState::Investigate,
                    DoctorImpact::Warn,
                    1,
                )],
            },
            ..mux_fixture()
        };
        let out = strip(|w| render_mux(w, &Probe::Ready(mux), &mut Tally::default()));
        assert!(out.contains(expected), "missing `{expected}`:\n{out}");
        assert!(
            !out.contains("older issue groups"),
            "omitted mux groups need not be older:\n{out}"
        );
    }
}

fn presence_telemetry_fixture() -> PresencePluginTelemetry {
    PresencePluginTelemetry {
        sample_count: 17,
        first_at_ms: 1_000,
        last_at_ms: 481_000,
        last_seen_age_secs: 3,
        zellij_version: Some("0.44.3".to_owned()),
        page_growth: 5,
        byte_growth: 327_680,
        commands_completed_delta: 142,
        commands_succeeded_delta: Some(142),
        stale_writer_rejections_delta: Some(0),
        topology_failures_delta: Some(0),
        other_failures_delta: Some(0),
        last_failure: None,
    }
}

fn presence_plugins_fixture(rows: Vec<PresencePluginRow>) -> Probe<PresencePlugins> {
    Probe::Ready(PresencePlugins {
        desired_build: Some("desired-build".to_owned()),
        rows,
        history: vec!["/tmp/plugin-presence.log.jsonl".to_owned()],
    })
}

/// The common case is one current plugin doing its job: name the job, and keep
/// the raw counters off the human report.
#[test]
fn mux_section_states_what_a_healthy_presence_plugin_does() {
    let mut mux = mux_fixture();
    mux.version = Version::Reported {
        version: "zellij 0.44.3".to_owned(),
    };
    mux.presence_plugins = presence_plugins_fixture(vec![PresencePluginRow {
        plugin_id: 80,
        loaded_at_ms: Some(1_000),
        build: Some("desired-build".to_owned()),
        status: PresencePluginStatus::Active,
        rejected_count: None,
        outdated: false,
        telemetry: Some(presence_telemetry_fixture()),
    }])
    .into();

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    for expected in [
        "presence plugin",
        "writing pane topology",
        "seeded grant",
        "InterceptInput",
        "RunActionsAsUser",
        "build desired-, current",
        "last report 3s ago",
        "plugin #80",
        "last 8m",
        "142 commands",
        "all applied",
        "memory +320 KB",
        "telemetry log",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }
    for absent in ["pages", "succeeded", "zellij 0.44.3 ·", "warning"] {
        assert!(!out.contains(absent), "unexpected {absent}:\n{out}");
    }
}

fn failing_presence_plugin(telemetry: PresencePluginTelemetry) -> Probe<PresencePlugins> {
    presence_plugins_fixture(vec![PresencePluginRow {
        plugin_id: 80,
        loaded_at_ms: Some(1_000),
        build: Some("desired-build".to_owned()),
        status: PresencePluginStatus::Active,
        rejected_count: None,
        outdated: false,
        telemetry: Some(telemetry),
    }])
}

/// A plugin that reported no cause is all the doctor had before the wake
/// carried evidence, so the generic remedy still stands in for one.
#[test]
fn mux_section_falls_back_to_the_generic_remedy_without_failure_evidence() {
    let mut mux = mux_fixture();
    mux.presence_plugins = failing_presence_plugin(PresencePluginTelemetry {
        commands_succeeded_delta: Some(125),
        topology_failures_delta: Some(17),
        ..presence_telemetry_fixture()
    })
    .into();

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    for expected in [
        "wakes are failing",
        "pane discovery lags",
        "rimz reload",
        "17 failed to apply topology",
        "! 1 warning",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }
    // The traffic line owns every count; the verdict owns the cause.
    assert!(
        !out.contains("17 of 142"),
        "the verdict restates the traffic line's count:\n{out}"
    );
}

/// Once the plugin reports what the host said, the verdict names the cause
/// instead of prescribing a reload that would not fix it.
#[test]
fn mux_section_names_the_cause_a_failing_wake_reported() {
    let mut mux = mux_fixture();
    mux.presence_plugins = failing_presence_plugin(PresencePluginTelemetry {
        commands_succeeded_delta: Some(125),
        topology_failures_delta: Some(17),
        last_failure: Some(PresenceCommandFailure {
            exit_code: Some(1),
            detail: "Error: could not serialize topology writer selection: lock timeout".to_owned(),
            at_ms: Some(1_000),
        }),
        ..presence_telemetry_fixture()
    })
    .into();

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(
        out.contains("could not serialize topology writer selection: lock timeout"),
        "the verdict names the reported cause:\n{out}"
    );
    assert!(
        !out.contains("rimz reload"),
        "a named cause replaces the reload that would not fix it:\n{out}"
    );
}

/// A wake killed before it could speak still leaves its exit status behind.
#[test]
fn mux_section_reports_a_silent_failure_by_its_exit_status() {
    let mut mux = mux_fixture();
    mux.presence_plugins = failing_presence_plugin(PresencePluginTelemetry {
        other_failures_delta: Some(3),
        last_failure: Some(PresenceCommandFailure {
            exit_code: None,
            detail: String::new(),
            at_ms: Some(1_000),
        }),
        ..presence_telemetry_fixture()
    })
    .into();

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(
        out.contains("killed before it could report"),
        "a silent failure still reports how it died:\n{out}"
    );
    assert!(
        out.contains("3 other failures"),
        "the traffic line still owns the count:\n{out}"
    );
}

/// A plugin loaded under a different Zellij than the running server is the one
/// case worth repeating the version for.
#[test]
fn mux_section_names_a_presence_plugin_loaded_under_another_zellij() {
    let mut mux = mux_fixture();
    mux.version = Version::Reported {
        version: "zellij 0.44.3".to_owned(),
    };
    mux.presence_plugins = presence_plugins_fixture(vec![PresencePluginRow {
        plugin_id: 80,
        loaded_at_ms: Some(1_000),
        build: Some("desired-build".to_owned()),
        status: PresencePluginStatus::Active,
        rejected_count: None,
        outdated: false,
        telemetry: Some(PresencePluginTelemetry {
            zellij_version: Some("0.43.1".to_owned()),
            ..presence_telemetry_fixture()
        }),
    }])
    .into();

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)
    });

    assert!(out.contains("loaded under zellij 0.43.1"), "{out}");
}

#[test]
fn mux_section_renders_multiple_presence_plugin_generations() {
    let row = |plugin_id, loaded_at_ms, build: &str, status, rejected_count| PresencePluginRow {
        plugin_id,
        loaded_at_ms: Some(loaded_at_ms),
        build: Some(build.to_owned()),
        status,
        rejected_count,
        outdated: build != "desired-build",
        telemetry: Some(PresencePluginTelemetry {
            first_at_ms: loaded_at_ms,
            last_at_ms: loaded_at_ms,
            ..presence_telemetry_fixture()
        }),
    };
    let mut mux = mux_fixture();
    mux.presence_plugins = Some(Probe::Ready(PresencePlugins {
        desired_build: Some("desired-build".to_owned()),
        rows: vec![
            row(
                49,
                1_000,
                "desired-build",
                PresencePluginStatus::Active,
                None,
            ),
            row(
                41,
                2_000,
                "old-build",
                PresencePluginStatus::Rejected,
                Some(3),
            ),
        ],
        history: vec![
            "/tmp/plugin-presence.log.jsonl".to_owned(),
            "/tmp/plugin-presence.log.1.jsonl".to_owned(),
        ],
    }));

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    for expected in [
        "presence plugins",
        "2 loaded",
        "only one may write pane topology",
        "plugin #49",
        "loaded 00:00:01",
        "build desired-, current",
        "writing pane topology",
        "plugin #41",
        "another writer took over",
        "3 of its topology writes were ignored",
        "rimz reload",
        "telemetry log",
        "/tmp/plugin-presence.log.jsonl (+ rotated .1)",
        "! 2 warnings",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }
}

#[test]
fn mux_section_renders_presence_plugin_listing_unavailable() {
    let mut mux = mux_fixture();
    mux.presence_plugins = Some(Probe::Unavailable {
        diagnosis: None,
        error: "list-panes failed".to_owned(),
    });

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(
        out.contains("presence plugin") && out.contains("unavailable (list-panes failed)"),
        "{out}"
    );
    assert!(out.contains("! 1 warning"), "{out}");
}

#[test]
fn mux_section_warns_when_no_presence_plugin_is_loaded() {
    let mut mux = mux_fixture();
    mux.presence_plugins = presence_plugins_fixture(Vec::new()).into();

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });

    for expected in [
        "none loaded",
        "want build desired-",
        "the sidebar cannot see panes",
        "rimz reload",
        "telemetry log",
        "! 1 warning",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }
}

#[test]
fn mux_section_tallies_poll_presence_by_expectedness() {
    let out = strip(|w| {
        let mut tally = Tally::default();
        let mut mux = mux_fixture();
        mux.presence = Some(Presence::Poll {
            reason: "no sidebar running in this workspace".to_owned(),
            expected: true,
            summary: None,
            fix: None,
        });
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("✓ polling — no sidebar running"), "{out}");
    assert!(out.contains("✓ everything checked is healthy"), "{out}");

    let out = strip(|w| {
        let mut tally = Tally::default();
        let mut mux = mux_fixture();
        mux.presence = Some(Presence::Poll {
            reason: "sidebar running but the live tmux watch is not attached; reattach or run `rimz reload`".to_owned(),
            expected: false,
            summary: Some("sidebar running but the live tmux watch is not attached"),
            fix: Some("reattach or run `rimz reload`"),
        });
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(
        out.contains("! polling — sidebar running but the live tmux watch is not attached"),
        "{out}"
    );
    assert!(out.contains("! 1 warning"), "{out}");
    let (body, closing) = out.split_at(out.rfind("\n! ").unwrap());
    assert!(!body.contains("rimz reload"), "{body}");
    assert!(
        closing.contains("fix: reattach or run `rimz reload`"),
        "{closing}"
    );
}

#[test]
fn mux_section_renders_room_ownership_and_neutral_inapplicable_presence() {
    let out = strip(|w| {
        let mut tally = Tally::default();
        let mut mux = mux_fixture();
        mux.name = MuxName::Zellij;
        mux.room = Some(Room {
            agent_shell: None,
            skipped: Vec::new(),
            session_name: "rimz-test".to_owned(),
            selected_state: RoomState::Live,
            live_on: vec![MuxName::Zellij],
            conflict: false,
            zellij: RoomState::Live,
            tmux: RoomState::Absent,
        });
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(
        out.lines()
            .any(|line| line.trim_start().starts_with("room:") && line.ends_with("✓ live")),
        "{out}"
    );
    assert!(!out.contains("tmux absent"), "{out}");
    assert!(out.contains("✓ everything checked is healthy"), "{out}");

    let out = strip(|w| {
        let mut tally = Tally::default();
        let mut mux = mux_fixture();
        mux.room = Some(Room {
            agent_shell: None,
            skipped: Vec::new(),
            session_name: "rimz-test".to_owned(),
            selected_state: RoomState::Absent,
            live_on: vec![MuxName::Zellij],
            conflict: false,
            zellij: RoomState::Live,
            tmux: RoomState::Absent,
        });
        mux.presence = Some(Presence::NotApplicable {
            reason: "this workspace room is live on zellij, not tmux".to_owned(),
        });
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("absent here; live on zellij"), "{out}");
    assert!(out.contains("not applicable"), "{out}");
    assert!(out.contains("✓ everything checked is healthy"), "{out}");

    let out = strip(|w| {
        let mut tally = Tally::default();
        let mut mux = mux_fixture();
        mux.room = Some(Room {
            agent_shell: None,
            skipped: Vec::new(),
            session_name: "rimz-test".to_owned(),
            selected_state: RoomState::Live,
            live_on: vec![MuxName::Zellij, MuxName::Tmux],
            conflict: true,
            zellij: RoomState::Live,
            tmux: RoomState::Live,
        });
        render_mux(w, &Probe::Ready(mux), &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("room ownership conflict"), "{out}");
    assert!(out.contains("✗ 1 problem"), "{out}");
}

#[test]
fn loop_section_reads_empty_when_unconfigured() {
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_loop(
            w,
            &LoopTasks {
                tasks: Vec::new(),
                timer: LoopTimer::NotInstalled,
                unscheduled: Vec::new(),
                record_error: None,
                throttle_holds: Vec::new(),
            },
            &mut tally,
        )
    });
    assert!(out.contains("LOOP TASKS"), "{out}");
    assert!(out.contains("none configured"), "{out}");
}

#[test]
fn loop_section_reports_scheduler_coverage() {
    for (timer, unscheduled, label, warnings) in [
        (
            LoopTimer::NotInstalled,
            vec!["morning".into()],
            "not installed",
            1,
        ),
        (
            LoopTimer::Installed {
                backend: "systemd user",
                active: false,
            },
            vec!["morning".into()],
            "inactive (systemd user)",
            1,
        ),
        (
            LoopTimer::Installed {
                backend: "systemd user",
                active: true,
            },
            vec![],
            "active (systemd user)",
            0,
        ),
        (
            LoopTimer::Unavailable {
                error: "probe failed".into(),
            },
            vec![],
            "unavailable (probe failed)",
            1,
        ),
    ] {
        let tasks = LoopTasks {
            tasks: vec![LoopTaskRow {
                name: "morning".into(),
                spec: "claude".into(),
                when: "every minute".into(),
                root: "/project".into(),
                valid: true,
                room_open: false,
                holds_worktrees: Vec::new(),
                fix: None,
            }],
            timer,
            unscheduled,
            record_error: None,
            throttle_holds: Vec::new(),
        };
        let mut tally = Tally::default();
        let out = strip(|w| {
            render_loop(w, &tasks, &mut tally)?;
            render_tally(w, &tally)
        });
        assert!(out.contains("loop timer") && out.contains(label), "{out}");
        assert_eq!(tally.warns.len(), warnings, "{out}");
        if !tasks.unscheduled.is_empty() {
            for text in [
                "morning",
                "no room is open for its root",
                "rimz loop timer install",
                "rimz loop timer status",
                "rimz start",
            ] {
                assert!(out.contains(text), "{out}");
            }
        }
    }
}

#[test]
fn default_storage_section_offers_audit_without_sizes() {
    let out = strip(|w| render_human(&report_fixture(), w));
    let storage = out
        .split("STORAGE\n")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert!(storage.contains("rimz doctor --audit"), "{storage}");
    assert!(!storage.contains("rimz on disk"), "{storage}");
    assert!(!storage.contains("AREA"), "{storage}");
}

#[test]
fn storage_section_renders_total_and_roots() {
    let disk_usage = Storage {
        room: None,
        total_bytes: 13_018,
        roots: vec![
            StorageRootView {
                label: "state",
                path: "/home/you/.local/state/rimz".to_owned(),
                bytes: 13_018,
                present: true,
            },
            StorageRootView {
                label: "runtime",
                path: "/run/user/1000/rimz".to_owned(),
                bytes: 0,
                present: false,
            },
        ],
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_storage(w, Some(&disk_usage), &mut tally)
    });
    assert!(out.contains("STORAGE"), "section title:\n{out}");
    assert!(out.contains("rimz on disk: 13 KB"), "total:\n{out}");
    assert!(
        out.contains("state") && out.contains("13 KB") && out.contains(".local/state/rimz"),
        "present root row:\n{out}"
    );
    assert!(
        out.contains("runtime") && out.contains("-") && out.contains("/run/user/1000/rimz"),
        "absent root row:\n{out}"
    );
}

fn storage_room_fixture(present: bool) -> StorageRoomView {
    let folders = [
        "log",
        "records",
        "audit",
        "cache",
        "owned",
        "tmp",
        "shared",
        "team-notes",
        "out",
        "locks",
    ]
    .map(|name| StorageFolderView {
        name,
        path: format!("/room/{name}"),
        present,
        entries: 0,
        bytes: if present { 1024 } else { 0 },
        never_swept: matches!(name, "cache" | "shared" | "team-notes"),
        largest: None,
        fix: None,
    });
    StorageRoomView {
        path: "/room".into(),
        present,
        entries: if present { 10 } else { 0 },
        bytes: if present { 10_240 } else { 0 },
        folders: folders.into(),
    }
}

#[test]
fn storage_section_renders_room_folders_and_closing_fixes() {
    let mut room = storage_room_fixture(true);
    room.entries = 300_011;
    for index in [3, 6] {
        room.folders[index].entries = 150_001;
        room.folders[index].fix = Some(format!(
            "inspect /room/{} by hand",
            room.folders[index].name
        ));
    }
    room.folders[1].present = false;
    let disk_usage = Storage {
        total_bytes: room.bytes,
        roots: Vec::new(),
        room: Some(room),
    };
    let mut tally = Tally::default();
    let out = strip(|w| render_storage(w, Some(&disk_usage), &mut tally));
    assert!(
        out.contains("room: /room") && out.contains("entries"),
        "{out}"
    );
    assert!(out.contains("FOLDER") && out.contains("ENTRIES"), "{out}");
    let rows: Vec<_> = out
        .lines()
        .filter_map(|line| {
            let cells: Vec<_> = line.split_whitespace().collect();
            (cells.len() >= 4 && cells[1].ends_with('/')).then_some(cells)
        })
        .collect();
    let names: Vec<_> = rows.iter().map(|row| row[1]).collect();
    assert_eq!(
        names,
        [
            "log/",
            "records/",
            "audit/",
            "cache/",
            "owned/",
            "tmp/",
            "shared/",
            "team-notes/",
            "out/",
            "locks/"
        ],
        "{out}"
    );
    assert_eq!(rows[1], ["·", "records/", "-", "-"], "{out}");
    assert_eq!(rows[6][0], "!", "{out}");
    assert_eq!(rows[6][2], "150k", "{out}");
    assert!(!out.contains("by hand"), "{out}");
    assert_eq!(tally.warns.len(), 2, "{out}");
    let closing = strip(|w| render_tally(w, &tally));
    for name in ["cache", "shared"] {
        assert!(
            closing.contains(&format!("! STORAGE: {name}/: 150001 entries")),
            "{closing}"
        );
        assert!(
            closing.contains(&format!("fix: inspect /room/{name} by hand")),
            "{closing}"
        );
    }
}

#[test]
fn storage_section_distinguishes_uncreated_room_and_unresolved_workspace() {
    let cases = [
        (None, "room: unavailable (no workspace resolved)"),
        (
            Some(storage_room_fixture(false)),
            "room: /room (not created)",
        ),
    ];
    let actual = cases.map(|(room, expected)| {
        let disk_usage = Storage {
            total_bytes: 0,
            roots: Vec::new(),
            room,
        };
        let mut tally = Tally::default();
        let out = strip(|w| render_storage(w, Some(&disk_usage), &mut tally));
        out.contains(expected) && !out.contains("FOLDER") && tally.warns.is_empty()
    });
    assert_eq!(actual, [true, true]);
}

#[test]
fn messages_section_renders_stuck_and_failure_rows() {
    let stuck = rimz::ids::MessageId::new();
    let mut report = report_fixture();
    report.messages = Some(Probe::Ready(Messages {
        open: OpenCounts {
            queued: 2,
            claimed: 0,
            sent: 1,
        },
        stuck: vec![MessageProblemRow {
            message_id: stuck.to_string(),
            status: "queued".to_owned(),
            target: "@coder".to_owned(),
            at: Timestamp::UNIX_EPOCH,
            problem: "attempts 3, pane rejected".to_owned(),
        }],
        recent_failures: vec![MessageProblemRow {
            message_id: "msg_failed".to_owned(),
            status: "errored".to_owned(),
            target: "codex:sess-1".to_owned(),
            at: Timestamp::UNIX_EPOCH,
            problem: "pane rejected input".to_owned(),
        }],
        failure_counts: std::collections::BTreeMap::from([("errored".to_owned(), 1)]),
    }));
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_messages(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("MESSAGES"), "{out}");
    assert!(out.contains("3 open: 2 queued, 1 sent"), "{out}");
    assert!(
        out.contains(&format!("{} to @coder is stuck", stuck.shown()))
            && out.contains(&format!("rimz message show {}", stuck.shown()))
            && !out.contains(stuck.as_str()),
        "the row names the message by the id an agent types back:\n{out}"
    );
    assert!(!out.contains("msg_failed"), "{out}");
    assert!(
        out.contains("▸ 1 recent failure: 1 errored — rimz message list --all --system"),
        "{out}"
    );
    assert!(
        !out.contains("problem in MESSAGES") && out.contains("! 1 warning in MESSAGES"),
        "a mixed verdict counts message rows and names where they are:\n{out}"
    );
}

#[test]
fn messages_section_renders_empty_state() {
    let mut report = report_fixture();
    report.messages = Some(Probe::Ready(Messages {
        open: OpenCounts::default(),
        stuck: Vec::new(),
        recent_failures: Vec::new(),
        failure_counts: std::collections::BTreeMap::new(),
    }));
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_messages(w, &report, &mut tally)
    });
    assert!(out.contains("MESSAGES"), "{out}");
    assert!(out.contains("no open messages"), "{out}");
}

#[test]
fn diagnostics_section_renders_history_watermark() {
    let mut report = report_fixture();
    report.history_cleared_at = Some(Timestamp::now() - std::time::Duration::from_secs(7200));
    report.diagnostics = Some(Diagnostics::Ready {
        path: "/tmp/diagnostics".to_owned(),
        incidents: Vec::new(),
        omitted_investigate: 0,
        omitted_settled: 0,
        settled_counts: std::collections::BTreeMap::new(),
    });

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_diagnostics(w, &report, &mut tally)
    });

    assert!(out.contains("history cleared 2h ago"), "{out}");
}

#[test]
fn drain_lag_rows_count_only_while_investigative() {
    use crate::cli::doctor::model::{DiagIncident, DrainLag};
    for recovered in [false, true] {
        let mut report = report_fixture();
        let settled_counts = if recovered {
            std::collections::BTreeMap::from([("hook_drain_lag".into(), 1)])
        } else {
            std::collections::BTreeMap::new()
        };
        report.diagnostics = Some(Diagnostics::Ready {
            path: "/tmp/diagnostics".into(),
            omitted_investigate: 0,
            omitted_settled: 0,
            settled_counts,
            incidents: vec![DiagIncident {
                kind: "hook_drain_lag".into(),
                source_severity: rimz::diag::record::DiagSeverity::Warn,
                state: if recovered {
                    DoctorState::Recovered
                } else {
                    DoctorState::Investigate
                },
                impact: if recovered {
                    DoctorImpact::Info
                } else {
                    DoctorImpact::Warn
                },
                first_at_ms: 1,
                last_at_ms: 70_002,
                record_count: 3,
                distinct_observer_count: 0,
                observer_ids: Vec::new(),
                sink_suppressed: 7,
                dropped_messages: 0,
                drain_lag: Some(DrainLag {
                    worst_lag_ms: 1_399_944,
                    peak_pending_bytes: 5_474_624,
                }),
                summary: "worst lag 23m19s; peak pending 5.2 MB".into(),
                build: None,
                stale_build: false,
                evidence_refs: Vec::new(),
            }],
        });
        let out = strip(|w| {
            let mut tally = Tally::default();
            render_diagnostics(w, &report, &mut tally)?;
            render_tally(w, &tally)
        });
        if recovered {
            assert!(
                out.contains("1 handled and closed themselves: hook_drain_lag"),
                "{out}"
            );
            assert!(out.contains("everything checked is healthy"), "{out}");
            assert!(!out.contains("worst lag"), "{out}");
        } else {
            for part in [
                "hook_drain_lag",
                "23m19s",
                "5.2 MB",
                "3 records",
                "7 suppressed",
                "1 warning in DIAGNOSTICS",
            ] {
                assert!(out.contains(part), "missing {part}: {out}");
            }
            assert!(
                out.contains(" to "),
                "the row retains the episode span: {out}"
            );
        }
        let audit = strip(|w| {
            let mut tally = Tally {
                audit: true,
                ..Default::default()
            };
            render_diagnostics(w, &report, &mut tally)?;
            render_tally(w, &tally)
        });
        assert!(audit.contains("worst lag 23m19s"), "{audit}");
        if recovered {
            assert!(
                audit.contains('▸') && audit.contains("everything checked is healthy"),
                "{audit}"
            );
            assert!(!audit.contains("handled and closed themselves"), "{audit}");
        }
    }
}

#[test]
fn sidebar_key_and_upload_failures_render_in_default_diagnostics() {
    use crate::cli::doctor::model::DiagIncident;

    let mut report = report_fixture();
    report.diagnostics = Some(Diagnostics::Ready {
        path: "/tmp/diagnostics".into(),
        omitted_investigate: 0,
        omitted_settled: 0,
        settled_counts: std::collections::BTreeMap::new(),
        incidents: vec![
            DiagIncident {
                kind: "sidebar_key_failed".into(),
                source_severity: rimz::diag::record::DiagSeverity::Warn,
                state: DoctorState::Investigate,
                impact: DoctorImpact::Warn,
                first_at_ms: 100,
                last_at_ms: 100,
                record_count: 1,
                distinct_observer_count: 0,
                observer_ids: Vec::new(),
                sink_suppressed: 0,
                dropped_messages: 0,
                drain_lag: None,
                summary: "sidebar key failed: reopen @coder: parent ended".into(),
                build: None,
                stale_build: false,
                evidence_refs: Vec::new(),
            },
            DiagIncident {
                kind: "upload_failed".into(),
                source_severity: rimz::diag::record::DiagSeverity::Warn,
                state: DoctorState::Investigate,
                impact: DoctorImpact::Warn,
                first_at_ms: 200,
                last_at_ms: 200,
                record_count: 1,
                distinct_observer_count: 0,
                observer_ids: Vec::new(),
                sink_suppressed: 0,
                dropped_messages: 0,
                drain_lag: None,
                summary: "upload failed: 5 B is over the 4 B upload limit (paste_max)".into(),
                build: None,
                stale_build: false,
                evidence_refs: Vec::new(),
            },
        ],
    });
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_diagnostics(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });
    for part in [
        "sidebar_key_failed",
        "sidebar key failed: reopen @coder: parent ended",
        "upload_failed",
        "upload failed: 5 B is over the 4 B upload limit (paste_max)",
        "2 warnings in DIAGNOSTICS",
    ] {
        assert!(out.contains(part), "missing {part}: {out}");
    }
}

#[test]
fn diagnostics_section_reconciles_totals_omissions_and_settled_summary() {
    use crate::cli::doctor::model::DiagIncident;
    use std::collections::BTreeMap;

    let incident =
        |kind: &str, state: DoctorState, impact: DoctorImpact, summary: &str| DiagIncident {
            kind: kind.into(),
            source_severity: rimz::diag::record::DiagSeverity::Warn,
            state,
            impact,
            first_at_ms: 100,
            last_at_ms: 100,
            record_count: 1,
            distinct_observer_count: 0,
            observer_ids: Vec::new(),
            sink_suppressed: 0,
            dropped_messages: 0,
            drain_lag: None,
            summary: summary.into(),
            build: None,
            stale_build: false,
            evidence_refs: Vec::new(),
        };

    // Common busy-room shape: 1 investigative incident + 50 settled incidents (12 kept, 38
    // omitted).
    let mut report = report_fixture();
    let mut incidents = vec![incident(
        "frame_anomaly",
        DoctorState::Investigate,
        DoctorImpact::Warn,
        "short_lived_row",
    )];
    for _ in 0..12 {
        incidents.push(incident(
            "fetch_cycle_stats",
            DoctorState::Expected,
            DoctorImpact::Info,
            "fetch over 60100ms",
        ));
    }
    report.diagnostics = Some(Diagnostics::Ready {
        path: "/tmp/diagnostics".into(),
        incidents,
        omitted_investigate: 0,
        omitted_settled: 38,
        settled_counts: BTreeMap::from([
            ("fetch_cycle_stats".into(), 48),
            ("sidebar_width_settle".into(), 2),
        ]),
    });

    let default_out = strip(|w| {
        let mut tally = Tally::default();
        render_diagnostics(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });
    for part in [
        "51 recent incidents (/tmp/diagnostics)",
        "frame_anomaly",
        "50 handled and closed themselves: fetch_cycle_stats · sidebar_width_settle",
        "1 warning in DIAGNOSTICS",
    ] {
        assert!(default_out.contains(part), "missing {part}:\n{default_out}");
    }
    assert!(
        !default_out.contains("omitted"),
        "default mode omits no table rows when only settled were trimmed:\n{default_out}"
    );
    assert!(
        !default_out.contains("fetch over 60100ms"),
        "default mode does not list settled rows:\n{default_out}"
    );

    let audit_out = strip(|w| {
        let mut tally = Tally {
            audit: true,
            ..Default::default()
        };
        render_diagnostics(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });
    for part in [
        "51 recent incidents (/tmp/diagnostics)",
        "frame_anomaly",
        "fetch over 60100ms",
        "38 older settled incidents omitted",
        "1 warning in DIAGNOSTICS",
    ] {
        assert!(audit_out.contains(part), "missing {part}:\n{audit_out}");
    }
    assert!(
        !audit_out.contains("handled and closed themselves"),
        "{audit_out}"
    );

    // Singular header and singular/combined omission notes across default and audit.
    let cases = [
        (
            vec![incident(
                "frame_anomaly",
                DoctorState::Investigate,
                DoctorImpact::Warn,
                "single",
            )],
            0,
            0,
            BTreeMap::new(),
            "1 recent incident (/tmp/diagnostics)",
            None,
            None,
        ),
        (
            vec![incident(
                "frame_anomaly",
                DoctorState::Investigate,
                DoctorImpact::Warn,
                "kept",
            )],
            1,
            0,
            BTreeMap::new(),
            "2 recent incidents (/tmp/diagnostics)",
            Some("1 older investigative incident omitted"),
            Some("1 older investigative incident omitted"),
        ),
        (
            vec![incident(
                "frame_anomaly",
                DoctorState::Investigate,
                DoctorImpact::Warn,
                "kept",
            )],
            2,
            1,
            BTreeMap::from([("fetch_cycle_stats".into(), 1)]),
            "4 recent incidents (/tmp/diagnostics)",
            Some("2 older investigative incidents omitted"),
            Some("2 older investigative incidents and 1 older settled incident omitted"),
        ),
    ];
    for (
        incidents,
        omitted_investigate,
        omitted_settled,
        settled_counts,
        header,
        default_omitted,
        audit_omitted,
    ) in cases
    {
        let mut report = report_fixture();
        report.diagnostics = Some(Diagnostics::Ready {
            path: "/tmp/diagnostics".into(),
            incidents,
            omitted_investigate,
            omitted_settled,
            settled_counts,
        });
        let default_out = strip(|w| render_diagnostics(w, &report, &mut Tally::default()));
        let audit_out = strip(|w| {
            render_diagnostics(
                w,
                &report,
                &mut Tally {
                    audit: true,
                    ..Default::default()
                },
            )
        });
        assert!(default_out.contains(header), "{default_out}");
        assert!(audit_out.contains(header), "{audit_out}");
        match default_omitted {
            Some(line) => {
                assert!(
                    default_out.contains(line),
                    "missing `{line}`:\n{default_out}"
                );
                assert!(
                    line.len() + 6 <= 80,
                    "omission note fits 80-column terminals: `{line}`"
                );
            }
            None => assert!(!default_out.contains("omitted"), "{default_out}"),
        }
        match audit_omitted {
            Some(line) => {
                assert!(audit_out.contains(line), "missing `{line}`:\n{audit_out}");
                assert!(
                    line.len() + 6 <= 80,
                    "audit omission note fits 80-column terminals: `{line}`"
                );
            }
            None => assert!(!audit_out.contains("omitted"), "{audit_out}"),
        }
    }
}

#[test]
fn last_incident_section_renders_cause_agents_and_forensics() {
    let mut report = report_fixture();
    report.last_incident = Some(LastIncident {
        cause: "crash",
        at: Timestamp::UNIX_EPOCH,
        lost_agents: vec![
            IncidentAgent {
                kind: "claude".to_owned(),
                name: Some("lucid-atlas".to_owned()),
                agent_id: "sess-a".to_owned(),
            },
            IncidentAgent {
                kind: "codex".to_owned(),
                name: Some("quiet-comet".to_owned()),
                agent_id: "sess-b".to_owned(),
            },
        ],
        recovered: Some(2),
        forensics: Some("/tmp/rimz/crashes/20260709T082717Z".to_owned()),
    });

    let out = strip(|w| {
        let mut tally = Tally::default();
        render_last_incident(w, &report, &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(out.contains("LAST INCIDENT"), "{out}");
    assert!(out.contains("crash"), "{out}");
    assert!(
        !out.contains("lucid-atlas") && !out.contains("quiet-comet"),
        "{out}"
    );
    assert!(
        !out.contains("lost:") && !out.contains("recovered:") && !out.contains("forensics:"),
        "{out}"
    );
    assert_eq!(out.lines().filter(|line| line.contains('▸')).count(), 1);
    assert!(
        out.contains("✓ everything checked is healthy"),
        "info incident does not affect tally:\n{out}"
    );
}

#[test]
fn last_incident_section_is_absent_without_marker() {
    let report = report_fixture();
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_last_incident(w, &report, &mut tally)
    });

    assert!(!out.contains("LAST INCIDENT"), "{out}");
}

#[test]
fn tally_renders_clean_verdict() {
    let out = strip(|w| render_tally(w, &Tally::default()));
    assert!(out.contains("✓ everything checked is healthy"), "{out}");
}

#[test]
fn audit_expands_routine_mux_groups_without_counting_them() {
    let log = MuxLog::Ready {
        path: "/tmp/log".into(),
        scope: LogScope::Server,
        size_bytes: 0,
        scanned_bytes: 0,
        logical_records: 5,
        records_before_cutoff: 0,
        since: None,
        problem_records: 5,
        omitted_issue_groups: 0,
        log_text_omitted: false,
        issues: (0..5)
            .map(|i| {
                log_issue(
                    &format!("routine-{i}"),
                    DoctorState::Expected,
                    DoctorImpact::Info,
                    1,
                )
            })
            .collect(),
    };
    let mut tally = Tally {
        audit: true,
        ..Default::default()
    };
    let out = strip(|w| {
        render_mux_log_notes(w, &log, &mut tally)?;
        render_tally(w, &tally)
    });
    for i in 0..5 {
        assert!(out.contains(&format!("routine-{i} (once)")), "{out}");
    }
    assert!(out.contains("everything checked is healthy"), "{out}");
}

#[test]
fn outdated_presence_build_counts_with_a_reload_fix() {
    let row = PresencePluginRow {
        plugin_id: 1,
        loaded_at_ms: Some(1),
        build: Some("old".into()),
        status: PresencePluginStatus::Active,
        rejected_count: None,
        outdated: true,
        telemetry: None,
    };
    let mut tally = Tally::default();
    presence_plugin_verdict(&mut tally, &row);
    let out = strip(|w| render_tally(w, &tally));
    assert!(out.contains("1 warning"), "{out}");
    assert!(out.contains("fix: run `rimz reload`"), "{out}");
}

#[test]
fn hibernate_uses_the_producers_structured_fix() {
    let report = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: Some("cgroup.freeze is absent; enable delegation".into()),
        unload_after: "6h".into(),
        unload_active: true,
        unload_skipped: None,
        checks: vec![rimz::harness::hibernate::Check {
            name: "cgroup.freeze",
            status: rimz::harness::hibernate::CheckStatus::Warning,
            detail: "cgroup.freeze is absent; enable delegation".into(),
            summary: Some("cgroup.freeze is absent".into()),
            fix: Some("enable delegation"),
        }],
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_hibernate(w, &report, &mut tally));
    assert!(!body.contains("enable delegation"), "{body}");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(closing.contains("fix: enable delegation"), "{closing}");
}

#[test]
fn topology_conflict_retains_its_uncounted_remedy() {
    let writer = TopologyWriterHealth {
        recorded_bin: None,
        conflict: Some(super::super::model::TopologyWriterConflict {
            stale: None,
            accepted: None,
            rejected_count: 1,
            age_secs: 1,
            fix: "reattach to retire the legacy plugin".into(),
        }),
    };
    let mut tally = Tally::default();
    let out = strip(|w| {
        let mut kv = KeyVals::new();
        push_topology_writer(&mut kv, &mut tally, &writer);
        kv.render(w)
    });
    assert!(
        out.contains("reattach to retire the legacy plugin"),
        "{out}"
    );
    assert!(tally.warns.is_empty());
}

fn shortfall_details() -> serde_json::Value {
    serde_json::json!({
        "root": "/project", "server": "rust", "estimate_bytes": 8_000_000_000_u64,
        "available_bytes": 3_000_000_000_u64, "reserve_bytes": 1_000_000_000_u64,
        "holders": [{"root": "/holder", "server": "rust", "rss_bytes": 4_000_000_000_u64}]
    })
}

fn assert_refusal_shape(event: &str, details: serde_json::Value, memory: bool) {
    let record = rimz::diag::lsp::Record {
        at: Timestamp::now() - std::time::Duration::from_secs(7200),
        root: "/project".into(),
        server: "rust".into(),
        event: event.into(),
        details,
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_lsp_refusal(w, &record, &mut tally));
    assert!(
        body.contains(if event == "queue_timeout" {
            "timed out in queue"
        } else {
            "refused"
        }),
        "{body}"
    );
    assert!(body.contains("2h ago"), "{body}");
    let closing = strip(|w| render_tally(w, &tally));
    if memory {
        assert!(
            body.contains(
                "needs 8 GB, 2 GB free (3 GB available, 1 GB reserved); held by /holder rust (4 GB)"
            ),
            "{event}: {body}"
        );
    } else {
        assert!(body.contains("server command is not trusted"), "{body}");
    }
    assert_eq!(closing.contains("free memory"), memory, "{closing}");
    assert!(!body.contains("committed_bytes"), "{body}");
}

#[test]
fn lsp_section_escapes_a_project_server_name_before_trust() {
    use rimz::lsp::broker::probe::{Check, Outcome};
    let name = "\u{1b}]0;pwned\u{7}x";
    let shown = r"\u{1b}]0;pwned\u{7}x";
    let ignored = |name: &str| {
        format!(
            "project config declares language server {name}: project entry ignored until trusted; run rimz trust grant lsp:{name}"
        )
    };
    let lsp = Probe::Ready(super::super::model::Lsp {
        checks: vec![Check {
            server: name.into(),
            root: "/checkout".into(),
            outcome: Outcome::Held {
                item: format!("lsp:{name}"),
                state: rimz::trust::ItemState::New,
                fix: format!("run `rimz trust grant lsp:{name}`"),
            },
        }],
        checks_error: None,
        servers: Vec::new(),
        last_refusal: Some(rimz::diag::lsp::Record {
            at: Timestamp::now() - std::time::Duration::from_secs(7200),
            root: "/checkout".into(),
            server: name.into(),
            event: "refused".into(),
            details: serde_json::json!({"reason": ignored(name)}),
        }),
    });
    let mut tally = Tally::default();
    let rendered = strip(|w| render_lsp(w, &lsp, &mut tally));
    let findings: Vec<_> = tally
        .alarms
        .iter()
        .chain(&tally.warns)
        .map(|finding| finding.text.clone())
        .collect();
    assert_eq!(
        findings,
        [
            format!("{shown}: repository item lsp:{shown} is held (new)"),
            format!("/checkout {shown} refused 2h ago: {}", ignored(shown)),
        ],
        "{rendered}"
    );
    assert_eq!(
        tally.alarms[0].fix,
        format!("run `rimz trust grant lsp:{shown}`")
    );
    for finding in &findings {
        assert!(rendered.contains(finding.as_str()), "{rendered}");
    }
}

#[test]
fn refused_shortfall_reports_memory() {
    assert_refusal_shape("refused", shortfall_details(), true);
}

#[test]
fn queue_timeout_shortfall_reports_memory() {
    assert_refusal_shape("queue_timeout", shortfall_details(), true);
}

#[test]
fn refused_reason_does_not_prescribe_freeing_memory() {
    assert_refusal_shape(
        "refused",
        serde_json::json!({"reason": "server command is not trusted"}),
        false,
    );
}

#[test]
fn legacy_shortfall_ignores_committed_bytes() {
    let mut details = shortfall_details();
    details["committed_bytes"] = serde_json::json!(9_000_000_000_u64);
    assert_refusal_shape("refused", details, true);
}

#[test]
fn semicolons_in_probe_errors_are_not_remedies() {
    let error = "transport unavailable; retry budget was 3";
    let sandbox = super::super::model::Sandbox {
        mode: rimz::config::Isolation::Scoped,
        scoped_fallbacks: Vec::new(),
        path: None,
        version: None,
        error: Some(error.into()),
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_sandbox(w, &sandbox, &mut tally));
    assert!(body.contains(error), "{body}");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(!closing.contains("fix: retry budget was 3"), "{closing}");
    let report = rimz::harness::hibernate::PreflightReport {
        enabled: true,
        skipped: Some(error.into()),
        unload_after: "6h".into(),
        unload_active: false,
        unload_skipped: Some("off".into()),
        checks: vec![rimz::harness::hibernate::Check {
            name: "swap",
            status: rimz::harness::hibernate::CheckStatus::Warning,
            detail: error.into(),
            summary: None,
            fix: None,
        }],
    };
    let mut tally = Tally::default();
    let body = strip(|w| render_hibernate(w, &report, &mut tally));
    assert!(body.contains(error), "{body}");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(!closing.contains("fix: retry budget was 3"), "{closing}");
    for presence in [
        Presence::Poll {
            reason: error.into(),
            expected: false,
            summary: None,
            fix: None,
        },
        Presence::Unavailable {
            error: error.into(),
        },
    ] {
        let mut tally = Tally::default();
        presence_cell(&mut tally, &presence);
        let closing = strip(|w| render_tally(w, &tally));
        assert!(closing.contains(error), "{closing}");
        assert!(!closing.contains("fix: retry budget was 3"), "{closing}");
    }
}

#[test]
fn audit_adds_agent_context_without_changing_findings() {
    use super::super::model::AgentRow;
    let row = |handle: &str, status, historical: bool| AgentRow {
        kind: "codex".into(),
        agent_id: handle.into(),
        branch: None,
        status,
        phase: rimz::agents::TurnPhase::default(),
        last_seen: Timestamp::now(),
        handle: handle.into(),
        name: None,
        account: "codex@team".parse().unwrap(),
        turn_error: None,
        attributed_to_account: false,
        compaction_lowered: None,
        mod_missing: false,
        mod_signals_missing: Vec::new(),
        mod_blocked: None,
        restartable: !historical,
        historical,
    };
    let mut report = report_fixture();
    let render = |report: &DoctorReport| {
        let mut tally = Tally::default();
        strip(|w| render_agents(w, report, &mut tally));
        strip(|w| render_tally(w, &tally))
    };
    report.agents = Some(AgentRollup::Observed {
        counts: AgentCounts::default(),
        rows: vec![row("@failed", AgentStatus::Failed, false)],
    });
    let plain = render(&report);
    report.audit = true;
    let Some(AgentRollup::Observed { rows, .. }) = &mut report.agents else {
        unreachable!()
    };
    rows.extend([
        row("@waiting", AgentStatus::Waiting, false),
        row("@ended", AgentStatus::Failed, true),
    ]);
    assert_eq!(render(&report), plain);
}

#[test]
fn shared_fixes_group_within_their_section_without_changing_counts() {
    let mut tally = Tally::default();
    tally.enter("MACHINE CONFIG");
    for name in ["one.md", "two.md", "three.md"] {
        tally.record(
            Severity::Warning,
            format!("{name} cannot be used"),
            "rimz agents validate",
        );
    }
    let closing = strip(|w| render_tally(w, &tally));
    assert!(
        closing.contains("3 warnings in MACHINE CONFIG"),
        "{closing}"
    );
    assert_eq!(
        closing.matches("fix: rimz agents validate").count(),
        1,
        "{closing}"
    );
    tally.enter("OTHER");
    tally.record(Severity::Warning, "another subject", "rimz agents validate");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(
        closing.contains("4 warnings in MACHINE CONFIG, OTHER"),
        "{closing}"
    );
    assert!(closing.contains("MACHINE CONFIG: 3 findings"), "{closing}");
    assert_eq!(
        closing.matches("fix: rimz agents validate").count(),
        2,
        "{closing}"
    );
    for name in ["one.md", "two.md", "three.md"] {
        assert!(closing.contains(name), "{closing}");
    }
}

#[test]
fn a_waived_host_renders_off_for_this_run_without_a_refusal_line() {
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_remote_control(
            w,
            &RemoteControl::On {
                agents: vec![RemoteAgent {
                    kind: "claude",
                    detail: "off for this run (skipped at room birth)".to_owned(),
                    ready: true,
                    blocker: Some(
                        "Remote control is blocked.\n  - Unset it: unset DISABLE_GROWTHBOOK"
                            .to_owned(),
                    ),
                }],
                refusals: Vec::new(),
                skipped: Vec::new(),
                advisories: Vec::new(),
            },
            &mut tally,
        )
    });
    assert!(
        out.contains("off for this run (skipped at room birth)"),
        "{out}"
    );
    assert!(out.contains("claude is still blocked"), "{out}");
    assert!(out.contains("unset DISABLE_GROWTHBOOK"), "{out}");
    assert!(!out.contains("`rimz start` refuses"), "{out}");
}

#[test]
fn remote_agent_fields_render_as_key_and_verdict() {
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_remote_control(
            w,
            &RemoteControl::On {
                agents: vec![RemoteAgent {
                    kind: "claude",
                    detail: "enabled, blocked".to_owned(),
                    ready: false,
                    blocker: None,
                }],
                refusals: vec!["disableRemoteControl: true".to_owned()],
                skipped: vec!["managed Codex install is missing".to_owned()],
                advisories: vec![
                    "Codex remote-control updater version skew:\n    codex app-server daemon bootstrap --remote-control"
                        .to_owned(),
                ],
            },
            &mut tally,
        )?;
        render_tally(w, &tally)
    });
    assert!(out.contains("claude"), "{out}");
    assert!(out.contains("enabled, blocked"), "{out}");
    assert!(
        out.contains("remote control skipped at room start"),
        "{out}"
    );
    assert!(out.contains("disableRemoteControl: true"), "{out}");
    assert!(
        out.contains("enabled but not installed")
            && out.contains("skipped (the room still starts)"),
        "{out}"
    );
    assert!(out.contains("managed Codex install is missing"), "{out}");
    assert!(
        out.contains("provider daemon advisory (no start impact)")
            && out.contains("Codex remote-control updater version skew")
            && out.contains("bootstrap --remote-control"),
        "{out}"
    );
}

#[test]
fn temp_units_without_measurement_show_counts_and_reclaimable_warning() {
    let report = Probe::Ready(rimz::harness::tmp_floor::TempUnits {
        free_bytes: 1,
        total_bytes: 100,
        floor_bytes: 10,
        reclaimable_units: 2,
        past_grace_units: 2,
        in_use_units: 3,
        ..Default::default()
    });
    let mut tally = Tally::default();
    let out = strip(|w| render_temp_units(w, &report, &mut tally));
    assert!(out.contains("2 units; 2 past the grace"), "{out}");
    assert!(out.contains("3 units\n"), "{out}");
    assert!(!out.contains("units, "), "{out}");
    let closing = strip(|w| render_tally(w, &tally));
    assert!(closing.contains("rimz gc --tmp-floor"), "{closing}");
    assert!(!closing.contains("stop or restart"), "{closing}");
}

#[test]
fn temp_units_paused_above_the_floor_adds_only_an_uncounted_eviction_row() {
    let report = Probe::Ready(rimz::harness::tmp_floor::TempUnits {
        free_bytes: 20,
        total_bytes: 100,
        floor_bytes: 10,
        eviction_paused: true,
        ..Default::default()
    });
    let mut tally = Tally::default();
    let out = strip(|w| render_temp_units(w, &report, &mut tally));
    assert!(
        out.lines()
            .any(|line| line.trim_start().starts_with("eviction:")
                && line.contains("pressure eviction is paused by gc.auto = false")),
        "{out}"
    );
    assert!(tally.warns.is_empty());
    assert!(tally.alarms.is_empty());
    let closing = strip(|w| render_tally(w, &tally));
    assert!(
        closing.contains("everything checked is healthy"),
        "{closing}"
    );
}

#[test]
fn temp_units_paused_with_past_grace_units_offers_a_machine_sweep_or_resume() {
    let report = Probe::Ready(rimz::harness::tmp_floor::TempUnits {
        free_bytes: 1,
        total_bytes: 100,
        floor_bytes: 10,
        eviction_paused: true,
        reclaimable_units: 3,
        past_grace_units: 2,
        ..Default::default()
    });
    let mut tally = Tally::default();
    let _out = strip(|w| render_temp_units(w, &report, &mut tally));
    assert_eq!(tally.warns.len(), 1);
    assert!(tally.alarms.is_empty());
    let closing = strip(|w| render_tally(w, &tally));
    assert!(closing.contains("gc.auto = false"), "{closing}");
    assert!(closing.contains("rimz gc --all"), "{closing}");
    assert!(closing.contains("2 units past the grace"), "{closing}");
    assert!(
        closing.contains("rimz config set gc.auto true"),
        "{closing}"
    );
    assert!(!closing.contains("--tmp-floor"), "{closing}");
}

#[test]
fn temp_units_paused_inside_the_grace_offers_only_resume() {
    let report = Probe::Ready(rimz::harness::tmp_floor::TempUnits {
        free_bytes: 1,
        total_bytes: 100,
        floor_bytes: 10,
        eviction_paused: true,
        reclaimable_units: 2,
        ..Default::default()
    });
    let mut tally = Tally::default();
    let _out = strip(|w| render_temp_units(w, &report, &mut tally));
    assert_eq!(tally.warns.len(), 1);
    assert!(tally.alarms.is_empty());
    let closing = strip(|w| render_tally(w, &tally));
    assert!(closing.contains("gc.auto = false"), "{closing}");
    assert!(
        closing.contains("rimz config set gc.auto true"),
        "{closing}"
    );
    assert!(!closing.contains("--tmp-floor"), "{closing}");
    assert!(!closing.contains("rimz gc --all"), "{closing}");
}

#[test]
fn temp_units_paused_without_reclaimable_units_explains_cleanup_after_stopping() {
    let report = Probe::Ready(rimz::harness::tmp_floor::TempUnits {
        free_bytes: 1,
        total_bytes: 100,
        floor_bytes: 10,
        eviction_paused: true,
        in_use_units: 3,
        ..Default::default()
    });
    let mut tally = Tally::default();
    let _out = strip(|w| render_temp_units(w, &report, &mut tally));
    assert!(tally.warns.is_empty());
    assert_eq!(tally.alarms.len(), 1);
    let closing = strip(|w| render_tally(w, &tally));
    assert!(closing.contains("stop or restart"), "{closing}");
    assert!(closing.contains("rimz agents show @handle"), "{closing}");
    assert!(closing.contains("gc.auto = false"), "{closing}");
    assert!(
        closing.contains("stopped agents' units remain"),
        "{closing}"
    );
    assert!(
        closing.contains("rimz config set gc.auto true"),
        "{closing}"
    );
    assert!(closing.contains("rimz gc --all"), "{closing}");
    assert!(closing.contains("once past the grace"), "{closing}");
    assert!(!closing.contains("--tmp-floor"), "{closing}");
}

#[test]
fn temp_units_omit_earliest_reclaim_when_every_unit_is_past_the_grace() {
    let render = |earliest_reclaim| {
        let report = Probe::Ready(rimz::harness::tmp_floor::TempUnits {
            free_bytes: 20,
            total_bytes: 100,
            floor_bytes: 10,
            reclaimable_units: 2,
            bytes: Some(rimz::harness::tmp_floor::TempUnitBytes {
                reclaimable_bytes: 4,
                in_use_bytes: 0,
            }),
            past_grace_units: 2,
            earliest_reclaim,
            ..Default::default()
        });
        strip(|w| render_temp_units(w, &report, &mut Tally::default()))
    };
    let all_past = render(None);
    assert!(
        all_past.contains("2 units, 4 B; 2 past the grace"),
        "{all_past}"
    );
    assert!(all_past.contains("0 units, 0 B"), "{all_past}");
    assert!(all_past.contains("2 past the grace\n"), "{all_past}");
    assert!(!all_past.contains("earliest reclaim"), "{all_past}");
    let pending = render(Some(jiff::Timestamp::from_second(1_000).unwrap()));
    assert!(
        pending.contains("earliest reclaim 1970-01-01T00:16:40Z"),
        "{pending}"
    );
}

fn sample_trust_item(state: ItemState) -> crate::cli::doctor::model::TrustItem {
    crate::cli::doctor::model::TrustItem {
        id: "task:noop".to_owned(),
        kind: rimz::trust::ItemKind::Task,
        name: "noop".to_owned(),
        state,
        granted_at: (state == ItemState::Granted).then(|| "2026-01-01T00:00:00Z".to_owned()),
        reason: None,
    }
}

#[test]
fn trust_section_renders_failed_project_definition_rows_as_warnings() {
    use super::super::model::ProjectDefinitionError;

    let trust = Probe::Ready(Trust {
        items: vec![sample_trust_item(ItemState::Granted)],
        granted_at: Some("2026-01-01T00:00:00Z".to_owned()),
        definitions: Vec::new(),
        definition_errors: vec![ProjectDefinitionError {
            path: None,
            detail: "/repo/.rimz/config.toml: [profiles.broken] is no longer read from .rimz/config.toml; move this definition to .rimz/agents/broken.md".to_owned(),
        }],
        workflow_definition_errors: Vec::new(),
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| render_trust(w, &trust, &mut tally));
    assert!(text.contains("[profiles.broken]"), "{text}");
    assert_eq!(tally.warns.len(), 1, "{text}");
    assert_eq!(tally.warns[0].subject, ".rimz/config.toml");
    assert_eq!(
        tally.warns[0].fix,
        "resolve .rimz/config.toml as reported under TRUST; a launch selecting a definition it fails is refused until then"
    );
}

#[test]
fn trust_section_renders_repo_definition_files() {
    let trust = Probe::Ready(Trust {
        items: vec![sample_trust_item(ItemState::New)],
        granted_at: None,
        definitions: vec![
            "agents/coder.md".to_owned(),
            "teams/tri\u{1b}[31mage.md".to_owned(),
        ],
        definition_errors: Vec::new(),
        workflow_definition_errors: Vec::new(),
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| render_trust(w, &trust, &mut tally));
    assert!(
        text.contains("1 new") && text.contains("task:noop  new"),
        "{text}"
    );
    assert!(
        text.contains("definitions:")
            && text.contains(r"agents/coder.md, teams/tri\u{1b}[31mage.md"),
        "{text}"
    );
}

#[test]
fn trust_section_renders_per_item_counts_and_lists_held_items() {
    let trust = Probe::Ready(Trust {
        items: vec![
            sample_trust_item(ItemState::Granted),
            crate::cli::doctor::model::TrustItem {
                id: "workflow:ship".to_owned(),
                kind: rimz::trust::ItemKind::Workflow,
                name: "ship".to_owned(),
                state: ItemState::Changed,
                granted_at: Some("2026-01-01T00:00:00Z".to_owned()),
                reason: None,
            },
            crate::cli::doctor::model::TrustItem {
                id: "agent:coder".to_owned(),
                kind: rimz::trust::ItemKind::Agent,
                name: "coder".to_owned(),
                state: ItemState::New,
                granted_at: None,
                reason: None,
            },
        ],
        granted_at: Some("2026-01-01T00:00:00Z".to_owned()),
        definitions: Vec::new(),
        definition_errors: Vec::new(),
        workflow_definition_errors: Vec::new(),
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| render_trust(w, &trust, &mut tally));
    assert!(
        text.contains("1 granted, 1 new, 1 changed")
            && text.contains("workflow:ship  changed")
            && text.contains("agent:coder  new")
            && !text.contains("task:noop"),
        "{text}"
    );
    assert_eq!(tally.alarms.len(), 1, "{text}");
    assert_eq!(tally.warns.len(), 0, "{text}");
}

#[test]
fn trust_section_renders_workflow_definition_errors_against_their_own_files() {
    use super::super::model::{ProjectDefinitionError, WorkflowDefinitionError};

    // 1. One workflow error (no `.rimz/config.toml` blame).
    let single = Probe::Ready(Trust {
        items: vec![sample_trust_item(ItemState::Granted)],
        granted_at: Some("2026-01-01T00:00:00Z".to_owned()),
        definitions: Vec::new(),
        definition_errors: Vec::new(),
        workflow_definition_errors: vec![WorkflowDefinitionError {
            path: ".rimz/workflows/ship/agents/broken.md".to_owned(),
            message: "follows unknown profile 'nonexistent_parent'".to_owned(),
        }],
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| {
        render_trust(w, &single, &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(
        text.contains(
            "! .rimz/workflows/ship/agents/broken.md: follows unknown profile 'nonexistent_parent'"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "fix: repair .rimz/workflows/ship/agents/broken.md; launches selecting affected \
             definitions are refused until it is fixed"
        ),
        "{text}"
    );
    assert!(!text.contains(".rimz/config.toml"), "{text}");
    assert_eq!(tally.warns.len(), 1);
    assert_eq!(
        tally.warns[0].subject,
        ".rimz/workflows/ship/agents/broken.md"
    );

    // 2. Two errors in one file fold under that file; a second file and a config error each keep
    //    their own subject and fix.
    let multi = Probe::Ready(Trust {
        items: vec![sample_trust_item(ItemState::Granted)],
        granted_at: Some("2026-01-01T00:00:00Z".to_owned()),
        definitions: Vec::new(),
        definition_errors: vec![ProjectDefinitionError {
            path: None,
            detail: "/repo/.rimz/config.toml: [profiles.bad] is no longer read from .rimz/config.toml; move this definition to .rimz/agents/bad.md".to_owned(),
        }],
        workflow_definition_errors: vec![
            WorkflowDefinitionError {
                path: ".rimz/workflows/ship/agents/a.md".to_owned(),
                message: "first problem".to_owned(),
            },
            WorkflowDefinitionError {
                path: ".rimz/workflows/ship/agents/a.md".to_owned(),
                message: "second problem".to_owned(),
            },
            WorkflowDefinitionError {
                path: ".rimz/workflows/ship/agents/b.md".to_owned(),
                message: "other problem".to_owned(),
            },
        ],
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| {
        render_trust(w, &multi, &mut tally)?;
        render_tally(w, &tally)
    });
    assert_eq!(tally.warns.len(), 4);
    assert_eq!(tally.warns[0].subject, ".rimz/config.toml");
    assert_eq!(tally.warns[1].subject, ".rimz/workflows/ship/agents/a.md");
    assert_eq!(tally.warns[2].subject, ".rimz/workflows/ship/agents/a.md");
    assert_eq!(tally.warns[3].subject, ".rimz/workflows/ship/agents/b.md");
    assert!(
        text.contains("! TRUST: 2 findings: .rimz/workflows/ship/agents/a.md"),
        "{text}"
    );
    assert!(
        text.contains("fix: repair .rimz/workflows/ship/agents/a.md;"),
        "{text}"
    );
    assert!(
        text.contains("fix: repair .rimz/workflows/ship/agents/b.md;"),
        "{text}"
    );
    assert!(
        text.contains(
            "fix: resolve .rimz/config.toml as reported under TRUST; a launch selecting a definition it fails is refused until then"
        ),
        "{text}"
    );

    let repo_md = Probe::Ready(Trust {
        items: vec![sample_trust_item(ItemState::Granted)],
        granted_at: Some("2026-12-10T00:00:00Z".to_owned()),
        definitions: vec!["agents/bad.md".to_owned()],
        definition_errors: vec![
            ProjectDefinitionError {
                path: Some(".rimz/agents/bad.md".to_owned()),
                detail: "/repo/.rimz/agents/bad.md: missing `description`".to_owned(),
            },
            ProjectDefinitionError {
                path: Some(".rimz/teams/crew.md".to_owned()),
                detail: "/repo/.rimz/teams/crew.md: lists no roles".to_owned(),
            },
            ProjectDefinitionError {
                path: Some(".rimz/agents/claude.md".to_owned()),
                detail: "/repo/.rimz/agents/claude.md: harness base for claude cannot be declared in a repository; declare it in ~/.rimz/agents/claude.md or remove this file".to_owned(),
            },
        ],
        workflow_definition_errors: Vec::new(),
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut md_tally = Tally::default();
    let md_text = strip(|w| {
        render_trust(w, &repo_md, &mut md_tally)?;
        render_tally(w, &md_tally)
    });
    assert_eq!(md_tally.warns.len(), 3);
    assert_eq!(md_tally.warns[0].subject, ".rimz/agents/bad.md");
    assert_eq!(md_tally.warns[1].subject, ".rimz/teams/crew.md");
    assert_eq!(md_tally.warns[2].subject, ".rimz/agents/claude.md");
    assert!(
        md_text.contains(
            "fix: resolve .rimz/agents/bad.md as reported under TRUST; a launch selecting a definition it fails is refused until then"
        ),
        "{md_text}"
    );
    assert!(
        md_text.contains(
            "fix: resolve .rimz/teams/crew.md as reported under TRUST; a launch selecting a definition it fails is refused until then"
        ),
        "{md_text}"
    );
    assert!(
        md_text.contains(
            "fix: resolve .rimz/agents/claude.md as reported under TRUST; a launch selecting a definition it fails is refused until then"
        ),
        "{md_text}"
    );
}

#[test]
fn trust_section_renders_each_unread_project_key_with_its_own_fix() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".rimz")).unwrap();
    std::fs::write(
        dir.path().join(".rimz/config.toml"),
        "nonsense = 1\n\n[throttle]\nmax-parallel-agents = 1\n\n[profilez.typo]\nharness = \"claude\"\n",
    )
    .unwrap();
    let trust = Probe::Ready(Trust {
        items: vec![sample_trust_item(ItemState::New)],
        granted_at: None,
        definitions: Vec::new(),
        definition_errors: Vec::new(),
        workflow_definition_errors: Vec::new(),
        unread_keys: rimz::config::project_key_notices(dir.path()),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| render_trust(w, &trust, &mut tally));
    let findings = tally
        .warns
        .iter()
        .map(|finding| {
            (
                finding.text.as_str(),
                finding.fix.as_str(),
                finding.subject.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        findings[1..],
        [
            (
                "project config ignores unknown key `nonsense`",
                "remove or rename it",
                "nonsense",
            ),
            (
                "project config ignores unknown key `profilez`",
                "remove or rename it",
                "profilez",
            ),
            (
                "project config ignores machine-only key `throttle`",
                "set it in ~/.rimz/config.toml",
                "throttle",
            ),
        ],
        "{text}"
    );
    for (message, _, _) in &findings[1..] {
        assert!(text.contains(&format!("! {message}\n")), "{text}");
    }
    let closing = strip(|w| render_tally(w, &tally));
    assert!(
        closing
            .contains("! TRUST: 2 findings: nonsense, profilez\n      fix: remove or rename it\n"),
        "{closing}"
    );
}

/// A definition whose named native tool outranks a blanket RimZ grant shows as a warning row
/// naming its file, with the fix the warning carries, once however many definitions inherit the
/// entry; the summary names a file once however many warnings it has.
#[test]
fn machine_config_names_a_definition_whose_native_tool_wins() {
    let config = MachineConfigHealth {
        broken_files: Vec::new(),
        definition_warnings: vec![
            DefinitionWarning {
                path: "/home/eddie/.rimz/agents/coder.md".to_owned(),
                message: "/home/eddie/.rimz/agents/coder.md lists `Agent` in `tools:` and gets \
                          `rimz-subagents` from `*` in `mcps:`; using native delegation"
                    .to_owned(),
            },
            DefinitionWarning {
                path: "/home/eddie/.rimz/agents/coder.md".to_owned(),
                message: "/home/eddie/.rimz/agents/coder.md lists `Agent` in `tools:` and gets \
                          `rimz-subagents` from RimZ's default (no `mcps`); using native \
                          delegation"
                    .to_owned(),
            },
            DefinitionWarning {
                path: "/home/eddie/.rimz/agents/reviewer.md".to_owned(),
                message: "/home/eddie/.rimz/agents/coder.md lists `Agent` in `tools:` and gets \
                          `rimz-subagents` from `*` in `mcps:`; using native delegation"
                    .to_owned(),
            },
        ],
        launch_middleware: Some(Vec::new()),
        launch_middleware_checks: Vec::new(),
        data_sources: Vec::new(),
        data_sources_unscheduled: false,
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_machine_config(w, &config, &mut tally)?;
        render_tally(w, &tally)
    });
    assert!(out.contains("all present files parse"), "{out}");
    assert!(
        out.contains("lists `Agent` in `tools:` and gets `rimz-subagents` from `*`"),
        "{out}"
    );
    assert_eq!(out.matches("from `*`").count(), 1, "{out}");
    assert!(out.contains("2 warnings"), "{out}");
    let summary = out
        .lines()
        .find(|line| line.contains("MACHINE CONFIG: 2 findings: "))
        .unwrap_or_else(|| panic!("{out}"));
    assert_eq!(summary.matches("coder.md").count(), 1, "{out}");
}

#[test]
fn trust_section_unreadable_only_does_not_suggest_bare_grant() {
    let trust = Probe::Ready(Trust {
        items: vec![crate::cli::doctor::model::TrustItem {
            id: "workflow:ship".to_owned(),
            kind: rimz::trust::ItemKind::Workflow,
            name: "ship".to_owned(),
            state: ItemState::Unreadable,
            granted_at: None,
            reason: Some("cannot read .rimz/workflows/ship".to_owned()),
        }],
        granted_at: None,
        definitions: Vec::new(),
        definition_errors: Vec::new(),
        workflow_definition_errors: Vec::new(),
        unread_keys: Vec::new(),
        extra_unreadable_count: 0,
    });
    let mut tally = Tally::default();
    let text = strip(|w| render_trust(w, &trust, &mut tally));
    assert!(text.contains("1 unreadable"), "{text}");
    assert_eq!(tally.alarms.len(), 1, "{text}");
    assert_eq!(
        tally.alarms[0].fix,
        "fix readability, then run `rimz trust grant workflow:ship`"
    );
}

#[test]
fn collect_trust_and_render_report_unreadable_files_matching_trust_status() {
    let workflows_file = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workflows_file.path().join(".rimz")).unwrap();
    std::fs::write(workflows_file.path().join(".rimz/workflows"), "not a dir\n").unwrap();
    let ws_wf = rimz::WorkspaceResolver::resolve(workflows_file.path(), None).unwrap();
    let trust_wf = crate::cli::doctor::agents::collect_trust(&ws_wf);
    let mut tally_wf = Tally::default();
    let text_wf = strip(|w| render_trust(w, &trust_wf, &mut tally_wf));
    assert!(
        text_wf.contains("1 unreadable") && !text_wf.contains("no project items"),
        "expected 1 unreadable for regular-file .rimz/workflows:\n{text_wf}"
    );
    assert_eq!(tally_wf.alarms.len(), 1, "{text_wf}");
    assert!(
        tally_wf.alarms[0].fix.starts_with("fix readability"),
        "{}",
        tally_wf.alarms[0].fix
    );

    let granted_plus_bad_cfg = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(granted_plus_bad_cfg.path().join(".rimz/agents")).unwrap();
    std::fs::write(
        granted_plus_bad_cfg.path().join(".rimz/agents/coder.md"),
        "---\ndescription: Coder\nharness: claude\n---\n",
    )
    .unwrap();
    rimz::trust::grant(granted_plus_bad_cfg.path()).unwrap();
    std::fs::write(
        granted_plus_bad_cfg.path().join(".rimz/config.toml"),
        "broken = [\n",
    )
    .unwrap();
    let ws_cfg = rimz::WorkspaceResolver::resolve(granted_plus_bad_cfg.path(), None).unwrap();
    let trust_cfg = crate::cli::doctor::agents::collect_trust(&ws_cfg);
    let mut tally_cfg = Tally::default();
    let text_cfg = strip(|w| render_trust(w, &trust_cfg, &mut tally_cfg));
    assert!(
        text_cfg.contains("1 granted, 1 unreadable"),
        "expected 1 granted, 1 unreadable:\n{text_cfg}"
    );
    assert_eq!(tally_cfg.alarms.len(), 1, "{text_cfg}");
}

#[cfg(unix)]
#[test]
fn collect_trust_and_render_count_unreadable_item_plus_separate_unreadable_config_without_double_count()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".rimz/workflows/ship")).unwrap();
    std::os::unix::fs::symlink(
        "workflow.toml",
        dir.path().join(".rimz/workflows/ship/workflow.toml"),
    )
    .unwrap();
    std::fs::write(dir.path().join(".rimz/config.toml"), "broken = [\n").unwrap();

    let ws = rimz::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let trust = crate::cli::doctor::agents::collect_trust(&ws);
    let mut tally = Tally::default();
    let text = strip(|w| render_trust(w, &trust, &mut tally));
    assert!(
        text.contains("2 unreadable"),
        "expected 2 unreadable (workflow:ship + config.toml):\n{text}"
    );
    assert_eq!(tally.alarms.len(), 1, "{text}");
}

#[test]
fn machine_config_renders_middleware_data_verdicts_and_the_unscheduled_warning() {
    use crate::cli::doctor::model::DataSourceHealth;
    let source = |name: &str, verdict, age_ms, error: Option<&str>| DataSourceHealth {
        name: name.to_owned(),
        command: vec!["probe".to_owned(), "--json".to_owned()],
        every: "5m".to_owned(),
        verdict,
        age_ms,
        error: error.map(str::to_owned),
    };
    let config = MachineConfigHealth {
        broken_files: Vec::new(),
        definition_warnings: Vec::new(),
        launch_middleware: Some(Vec::new()),
        launch_middleware_checks: Vec::new(),
        data_sources: vec![
            source("billing", DataSourceVerdict::Ok, Some(120_000), None),
            source(
                "ci",
                DataSourceVerdict::NeverRun,
                None,
                Some("not refreshed yet"),
            ),
            source(
                "deploys",
                DataSourceVerdict::Failed,
                Some(7_200_000),
                Some("exited with status 3; stderr: boom"),
            ),
        ],
        data_sources_unscheduled: true,
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_machine_config(w, &config, &mut tally)?;
        render_tally(w, &tally)
    });

    assert_eq!(
        out,
        "
MACHINE CONFIG
  config files:    ✓ all present files parse
  middleware data: billing, ci, deploys
    ✓ billing (`probe --json`, every 5m): last read 2m ago
    ! ci (`probe --json`, every 5m): not refreshed yet
    ! deploys (`probe --json`, every 5m): refresh failed: exited with status 3; stderr: boom; last read 2h ago
    ! middleware data refreshes only while a room is open or the loop timer is active, and neither is

! 3 warnings in MACHINE CONFIG
  ! MACHINE CONFIG: ci (`probe --json`, every 5m): not refreshed yet
      fix: run `rimz middleware refresh ci`
  ! MACHINE CONFIG: deploys (`probe --json`, every 5m): refresh failed: exited with status 3; stderr: boom; last read 2h ago
      fix: run `rimz middleware refresh --force deploys`
  ! MACHINE CONFIG: middleware data refreshes only while a room is open or the loop timer is active, and neither is
      fix: open a room, or run `rimz loop timer install`
"
    );
    assert_eq!(
        serde_json::to_value(&config).unwrap(),
        serde_json::json!({
            "broken_files": [],
            "definition_warnings": [],
            "launch_middleware": [],
            "data_sources": [
                {"name": "billing", "command": ["probe", "--json"], "every": "5m", "verdict": "ok", "age_ms": 120_000},
                {"name": "ci", "command": ["probe", "--json"], "every": "5m", "verdict": "never_run", "error": "not refreshed yet"},
                {"name": "deploys", "command": ["probe", "--json"], "every": "5m", "verdict": "failed", "age_ms": 7_200_000, "error": "exited with status 3; stderr: boom"},
            ],
            "data_sources_unscheduled": true,
        })
    );
}

#[test]
fn machine_config_renders_launch_middleware_load_checks() {
    let config = MachineConfigHealth {
        broken_files: Vec::new(),
        definition_warnings: Vec::new(),
        launch_middleware: Some(vec!["good".to_owned(), "broken".to_owned()]),
        launch_middleware_checks: vec![
            LaunchMiddlewareCheck {
                stem: "good".to_owned(),
                file: "/home/eddie/.rimz/middleware/good.js".to_owned(),
                ok: true,
                error: None,
            },
            LaunchMiddlewareCheck {
                stem: "broken".to_owned(),
                file: "/home/eddie/.rimz/middleware/broken.js".to_owned(),
                ok: false,
                error: Some("line 3: unexpected token".to_owned()),
            },
        ],
        data_sources: Vec::new(),
        data_sources_unscheduled: false,
    };
    let out = strip(|w| {
        let mut tally = Tally::default();
        render_machine_config(w, &config, &mut tally)?;
        render_tally(w, &tally)
    });

    assert!(out.contains("launch middleware"), "{out}");
    assert!(out.contains("good, broken"), "{out}");
    assert!(
        out.contains("good (/home/eddie/.rimz/middleware/good.js): loads"),
        "{out}"
    );
    assert!(
        out.contains(
            "broken (/home/eddie/.rimz/middleware/broken.js): line 3: unexpected token; launches refuse until it loads"
        ),
        "{out}"
    );
    assert!(out.contains("1 warning"), "{out}");
    assert!(
        out.contains("fix: repair or create the middleware file"),
        "{out}"
    );
}
