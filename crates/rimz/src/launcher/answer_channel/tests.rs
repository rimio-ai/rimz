use super::*;
use std::net::Shutdown;
use std::os::fd::IntoRawFd as _;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct RecordedNotices(Vec<String>);

impl Interaction for RecordedNotices {
    fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn unmanaged_checkout(&mut self, _: &str, _: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn notice(&mut self, notice: Notice<'_>) -> anyhow::Result<()> {
        if let Some(line) = notice.line() {
            self.0.push(line);
        }
        Ok(())
    }
}

fn wait_recv(host: &mut AnswerHost) -> RecvStatus {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match host.try_recv() {
            RecvStatus::Pending if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            status => return status,
        }
    }
}

fn resolved_cross_repo(room_root: &str, cwd_root: Option<&str>) -> crate::ResolvedWorkspace {
    let project_root = PathBuf::from(room_root);
    let cwd_project_root = cwd_root.map(PathBuf::from);
    let worktree_root = cwd_project_root
        .clone()
        .unwrap_or_else(|| project_root.clone());
    crate::ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(&project_root),
        session_name: "rimz-test".to_owned(),
        project_root,
        worktree_root,
        cwd_project_root,
        root_class: crate::workspace::RootClass::Repo,
        worktree_branch: Some("main".to_owned()),
        mux_hint: None,
    }
}

#[test]
fn pair_round_trips_asks_and_replies() {
    let (mut host, mut channel) = pair().unwrap();
    let ask = LaunchAsk::UnmanagedCheckout {
        text: "enter review?".to_owned(),
        name: "review".to_owned(),
        path: "/tmp/review".to_owned(),
    };
    let expected = ask.clone();
    let worker = std::thread::spawn(move || {
        let yes = channel.ask(&ask);
        let no = channel.ask(&ask);
        (yes, no)
    });

    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(expected.clone()))
    );
    host.send_answer(true).unwrap();
    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(expected))
    );
    host.send_answer(false).unwrap();
    assert_eq!(worker.join().unwrap(), (true, false));
    assert_eq!(wait_recv(&mut host), RecvStatus::Closed);
}

#[test]
fn pair_round_trips_receipts() {
    let (mut host, mut channel) = pair().unwrap();
    let receipts = [
        LaunchReceipt::Resumed {
            agent_id: Some("sess-1".to_owned()),
        },
        LaunchReceipt::Reopened {
            agent_id: Some("child-2".to_owned()),
        },
        LaunchReceipt::StartedFresh {
            agent_id: Some("launch-3".to_owned()),
        },
        LaunchReceipt::AlreadyLive { agent_id: None },
    ];
    let expected = receipts.clone();
    let worker = std::thread::spawn(move || {
        for receipt in &receipts {
            channel.send_receipt(receipt).unwrap();
        }
    });
    for receipt in expected {
        assert_eq!(
            wait_recv(&mut host),
            RecvStatus::Message(ChildMessage::Receipt(receipt))
        );
    }
    worker.join().unwrap();
    assert_eq!(wait_recv(&mut host), RecvStatus::Closed);
}

#[test]
fn placing_round_trips_on_the_wire_and_stays_distinct_from_other_messages() {
    let pane = crate::ids::PaneId::parse("zellij:terminal_3").unwrap();
    let placing = ChildMessage::Placing { pane: pane.clone() };
    let line = serde_json::to_string(&placing).unwrap();
    assert_eq!(line, r#"{"placing":"zellij:terminal_3"}"#);
    assert_eq!(
        serde_json::from_str::<ChildMessage>(&line).unwrap(),
        placing
    );
    assert!(serde_json::from_str::<LaunchAsk>(&line).is_err());
    assert!(serde_json::from_str::<LaunchRefusal>(&line).is_err());
    assert!(serde_json::from_str::<LaunchReceipt>(&line).is_err());

    let others = [
        ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
            text: "enter?".to_owned(),
            name: "review".to_owned(),
            path: "/tmp/review".to_owned(),
        }),
        ChildMessage::Refused(LaunchRefusal::WorkInProgress {
            name: "spike".to_owned(),
            facts: vec!["1 uncommitted file; not landed".to_owned()],
            existing: Vec::new(),
            resume: None,
        }),
        ChildMessage::Receipt(LaunchReceipt::AlreadyLive { agent_id: None }),
    ];
    for message in others {
        let line = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<ChildMessage>(&line).unwrap(),
            message
        );
    }
}

#[test]
fn channel_interaction_clear_split_sends_placing_and_follows_the_reply() {
    let pane = crate::ids::PaneId::parse("tmux:%4").unwrap();
    let (mut host, channel) = pair().unwrap();
    let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
    let asked = pane.clone();
    let worker = std::thread::spawn(move || {
        let cleared = interaction.clear_split(&asked);
        let refused = interaction.clear_split(&asked);
        (cleared, refused, interaction.notices.0)
    });
    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Placing { pane: pane.clone() })
    );
    host.send_answer(true).unwrap();
    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Placing { pane })
    );
    host.send_answer(false).unwrap();
    let (cleared, refused, notices) = worker.join().unwrap();
    assert_eq!(cleared, SplitClearance::Cleared);
    assert_eq!(refused, SplitClearance::Refused);
    assert!(notices.is_empty());
}

#[test]
fn host_try_recv_yields_buffered_lines_before_closed_and_handles_partial_writes() {
    let mut command = Command::new("true");
    let pending = AnswerHost::attach(&mut command).unwrap();
    let raw_fd: i32 = command
        .get_envs()
        .find_map(|(k, v)| (k == LAUNCH_ANSWERS_ENV).then(|| v?.to_str()?.parse().ok())?)
        .expect("attach must set LAUNCH_ANSWERS_ENV");
    assert_eq!(raw_fd, pending._child.as_raw_fd());
    assert!(raw_fd > 2);
    let child_flags = rustix::io::fcntl_getfd(&pending._child).unwrap();
    assert!(!child_flags.contains(rustix::io::FdFlags::CLOEXEC));
    let mut child_stream = pending._child.try_clone().unwrap();
    let mut host = pending.after_spawn();

    let ask = LaunchAsk::UnmanagedCheckout {
        text: "enter?".to_owned(),
        name: "spike".to_owned(),
        path: "/tmp/spike".to_owned(),
    };
    let refusal = LaunchRefusal::WorkInProgress {
        name: "spike".to_owned(),
        facts: vec![
            "worktree `spike`: created just now".to_owned(),
            "last agent activity: none recorded".to_owned(),
            "1 uncommitted file; not landed".to_owned(),
        ],
        existing: vec!["rimz".to_owned(), "agents".to_owned(), "claude".to_owned()],
        resume: None,
    };
    let ask_line = format!("{}\n", serde_json::to_string(&ask).unwrap());
    let refusal_line = format!("{}\n", serde_json::to_string(&refusal).unwrap());
    let split = ask_line.len() / 2;

    child_stream
        .write_all(&ask_line.as_bytes()[..split])
        .unwrap();
    child_stream.flush().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(host.try_recv(), RecvStatus::Pending);

    let mut rest = Vec::new();
    rest.extend_from_slice(&ask_line.as_bytes()[split..]);
    rest.extend_from_slice(refusal_line.as_bytes());
    child_stream.write_all(&rest).unwrap();
    child_stream.flush().unwrap();
    drop(child_stream);

    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(ask))
    );
    assert_eq!(
        host.try_recv(),
        RecvStatus::Message(ChildMessage::Refused(refusal))
    );
    assert_eq!(host.try_recv(), RecvStatus::Closed);
}

#[test]
fn ask_returns_false_on_eof_host_drop_and_garbage_reply() {
    let ask = LaunchAsk::UnmanagedCheckout {
        text: "enter?".to_owned(),
        name: "review".to_owned(),
        path: "/tmp/review".to_owned(),
    };

    let pane = crate::ids::PaneId::parse("zellij:terminal_3").unwrap();

    let (host, mut channel) = pair().unwrap();
    drop(host);
    assert!(!channel.ask(&ask));
    let (host, channel) = pair().unwrap();
    drop(host);
    let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
    assert_eq!(interaction.clear_split(&pane), SplitClearance::Refused);

    let replying = |reply: Option<&'static str>| {
        let (mut peer, child) = UnixStream::pair().unwrap();
        let raw = child.into_raw_fd().to_string();
        let channel = AnswerChannel::adopt_from_raw(Some(&raw))
            .expect("connected unix stream socketpair must adopt");
        let peer_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let n = peer.read(&mut buf).unwrap();
            assert!(n > 0);
            match reply {
                Some(bytes) => {
                    peer.write_all(bytes.as_bytes()).unwrap();
                    peer.flush().unwrap();
                }
                None => {
                    peer.shutdown(Shutdown::Write).unwrap();
                }
            }
        });
        (channel, peer_thread)
    };
    for reply in [None, Some("not-json\n"), Some("{}\n")] {
        let (mut channel, peer_thread) = replying(reply);
        assert!(!channel.ask(&ask));
        peer_thread.join().unwrap();
    }
    for reply in [
        None,
        Some("{\"answer\":false}\n"),
        Some("not-json\n"),
        Some("{}\n"),
    ] {
        let (channel, peer_thread) = replying(reply);
        let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
        assert_eq!(
            interaction.clear_split(&pane),
            SplitClearance::Refused,
            "{reply:?}"
        );
        peer_thread.join().unwrap();
    }
}

#[test]
fn channel_interaction_cross_repo_and_unmanaged_checkout_contracts() {
    let workspace = resolved_cross_repo("/repos/room", Some("/repos/other"));
    let (mut host, channel) = pair().unwrap();
    let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
    let ws = workspace.clone();
    let worker = std::thread::spawn(move || {
        let yes = interaction.cross_repo(&ws).unwrap();
        let no = interaction.cross_repo(&ws).unwrap();
        (yes, no, interaction.notices.0)
    });

    let first = wait_recv(&mut host);
    match first {
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::CrossRepo {
            text,
            room_root,
            git_root,
        })) => {
            let (expected_details, expected_question) =
                crate::launcher::checkout::cross_repo_prompt(
                    Path::new("/repos/room"),
                    Path::new("/repos/other"),
                );
            assert_eq!(room_root, "/repos/room");
            assert_eq!(git_root, "/repos/other");
            assert!(text.contains(&expected_details), "{text}");
            assert!(text.ends_with(expected_question), "{text}");
            assert!(!text.contains("--root"), "{text}");
        }
        other => panic!("expected CrossRepo ask, got {other:?}"),
    }
    host.send_answer(true).unwrap();

    assert!(matches!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::CrossRepo { .. }))
    ));
    host.send_answer(false).unwrap();

    let (yes, no, notices) = worker.join().unwrap();
    assert!(yes);
    assert!(!no);
    assert_eq!(notices, vec!["Launch aborted; nothing changed."]);

    let (mut host, channel) = pair().unwrap();
    let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
    assert!(
        interaction
            .cross_repo(&resolved_cross_repo("/repos/room", None))
            .unwrap()
    );
    assert!(
        interaction
            .cross_repo(&resolved_cross_repo("/repos/room", Some("/repos/room")))
            .unwrap()
    );
    assert_eq!(host.try_recv(), RecvStatus::Pending);

    let worker = std::thread::spawn(move || {
        let raw_path = Path::new("/tmp/a/../review");
        let yes = interaction.unmanaged_checkout("review", raw_path).unwrap();
        let no = interaction.unmanaged_checkout("review", raw_path).unwrap();
        (yes, no, interaction.notices.0)
    });
    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
            text: "Worktree `review` at /tmp/review is not RimZ-managed. Enter it without adopting it or enabling automatic cleanup?".to_owned(),
            name: "review".to_owned(),
            path: "/tmp/a/../review".to_owned(),
        }))
    );
    host.send_answer(true).unwrap();
    assert!(matches!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { .. }))
    ));
    host.send_answer(false).unwrap();
    let (yes, no, notices) = worker.join().unwrap();
    assert!(yes);
    assert!(!no);
    assert!(notices.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let real_home = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("data/home/tester");
    let spelled_home = dir.path().join("home-tester");
    let physical = real_home.join("room-worktrees/old-spike");
    std::fs::create_dir_all(&physical).unwrap();
    std::os::unix::fs::symlink(&real_home, &spelled_home).unwrap();
    let (mut host, channel) = pair().unwrap();
    let mut interaction = ChannelInteraction::new(channel, RecordedNotices(Vec::new()));
    let env =
        std::collections::BTreeMap::from([("HOME".to_owned(), spelled_home.display().to_string())]);
    let ask_path = physical.clone();
    let worker = std::thread::spawn(move || {
        crate::utils::env::with_frame(env, spelled_home, || {
            interaction.unmanaged_checkout("old-spike", &ask_path)
        })
        .unwrap()
    });
    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
            text: "Worktree `old-spike` at ~/room-worktrees/old-spike is not RimZ-managed. Enter it without adopting it or enabling automatic cleanup?".to_owned(),
            name: "old-spike".to_owned(),
            path: physical.display().to_string(),
        })),
        "a physical path under a symlinked HOME must read home-relative while the raw path stays physical"
    );
    host.send_answer(false).unwrap();
    assert!(!worker.join().unwrap());
}

#[test]
fn adopt_enforces_agent_frame_and_fd_validation_and_arms_cloexec() {
    let (peer, child) = UnixStream::pair().unwrap();
    let raw = child.as_raw_fd().to_string();
    let agent_env = std::collections::BTreeMap::from([
        (
            crate::harness::launch::ENV_AGENT_KIND.to_owned(),
            "claude".to_owned(),
        ),
        (LAUNCH_ANSWERS_ENV.to_owned(), raw),
    ]);
    assert!(
        crate::utils::env::with_frame(agent_env, PathBuf::from("/"), || {
            AnswerChannel::adopt_from_env()
        })
        .is_none()
    );
    let frame_env = std::collections::BTreeMap::from([(
        LAUNCH_ANSWERS_ENV.to_owned(),
        child.as_raw_fd().to_string(),
    )]);
    assert!(
        crate::utils::env::with_frame(frame_env, PathBuf::from("/"), || {
            AnswerChannel::adopt_from_env()
        })
        .is_none()
    );
    assert!(rustix::io::fcntl_getfd(&child).is_ok());
    drop((peer, child));

    for invalid in [
        None,
        Some(""),
        Some("nope"),
        Some("-1"),
        Some("+4"),
        Some("0"),
        Some("1"),
        Some("2"),
        Some("999999"),
    ] {
        assert!(
            AnswerChannel::adopt_from_raw(invalid).is_none(),
            "expected None for {invalid:?}"
        );
    }

    let (pipe_r, pipe_w) = nix::unistd::pipe().unwrap();
    assert!(AnswerChannel::adopt_from_raw(Some(&pipe_r.as_raw_fd().to_string())).is_none());
    assert!(rustix::io::fcntl_getfd(&pipe_r).is_ok());
    drop((pipe_r, pipe_w));

    let file = tempfile::tempfile().unwrap();
    assert!(AnswerChannel::adopt_from_raw(Some(&file.as_raw_fd().to_string())).is_none());
    assert!(rustix::io::fcntl_getfd(&file).is_ok());
    drop(file);

    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("listen.sock")).unwrap();
    assert!(AnswerChannel::adopt_from_raw(Some(&listener.as_raw_fd().to_string())).is_none());
    assert!(rustix::io::fcntl_getfd(&listener).is_ok());
    drop(listener);

    let (dgram_a, dgram_b) = UnixDatagram::pair().unwrap();
    assert!(AnswerChannel::adopt_from_raw(Some(&dgram_a.as_raw_fd().to_string())).is_none());
    assert!(rustix::io::fcntl_getfd(&dgram_a).is_ok());
    drop((dgram_a, dgram_b));

    let unconnected = rustix::net::socket(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::STREAM,
        None,
    )
    .unwrap();
    assert!(AnswerChannel::adopt_from_raw(Some(&unconnected.as_raw_fd().to_string())).is_none());
    assert!(rustix::io::fcntl_getfd(&unconnected).is_ok());
    drop(unconnected);

    let (temp_a, temp_b) = UnixStream::pair().unwrap();
    let closed_low = temp_a.as_raw_fd();
    drop((temp_a, temp_b));
    assert!(
        AnswerChannel::adopt_from_raw(Some(&closed_low.to_string())).is_none(),
        "closed low fd {closed_low} must not alias helper pair"
    );

    let (mut peer, child) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    rustix::io::fcntl_setfd(&child, rustix::io::FdFlags::empty()).unwrap();
    let raw_num = child.into_raw_fd();
    let adopted = AnswerChannel::adopt_from_raw(Some(&raw_num.to_string()))
        .expect("valid connected unix stream socketpair must adopt");
    let adopted_flags = rustix::io::fcntl_getfd(&adopted.stream).unwrap();
    assert!(
        adopted_flags.contains(rustix::io::FdFlags::CLOEXEC),
        "adopted fd must have FD_CLOEXEC set: {adopted_flags:?}"
    );
    drop(adopted);
    assert_eq!(
        peer.read(&mut [0]).unwrap(),
        0,
        "original raw fd stayed open after adopt"
    );

    let (dropped_peer, orphan_child) = UnixStream::pair().unwrap();
    drop(dropped_peer);
    rustix::io::fcntl_setfd(&orphan_child, rustix::io::FdFlags::empty()).unwrap();
    let raw_num = orphan_child.into_raw_fd();
    let mut orphan_channel = AnswerChannel::adopt_from_raw(Some(&raw_num.to_string()))
        .expect("socketpair whose host already dropped must still adopt so ask declines");
    assert!(!orphan_channel.ask(&LaunchAsk::UnmanagedCheckout {
        text: "enter?".to_owned(),
        name: "review".to_owned(),
        path: "/tmp/review".to_owned(),
    }));
}

#[test]
fn large_work_in_progress_refusal_over_old_cap_round_trips() {
    let prompt = "p\"\\\n".repeat(32 * 1024);
    assert_eq!(prompt.len(), 128 * 1024);
    let refusal = LaunchRefusal::WorkInProgress {
        name: "demo".to_owned(),
        facts: vec![
            "worktree `demo`: created 1m ago".to_owned(),
            "last agent activity: 1m ago".to_owned(),
            "2 uncommitted files; branch `demo`".to_owned(),
        ],
        existing: vec![
            "rimz".to_owned(),
            "teams".to_owned(),
            "solo#demo".to_owned(),
            "--existing".to_owned(),
            prompt.clone(),
        ],
        resume: Some(vec![
            "rimz".to_owned(),
            "teams".to_owned(),
            "resume".to_owned(),
            "solo#demo".to_owned(),
            prompt,
        ]),
    };
    let encoded_len = serde_json::to_vec(&refusal).unwrap().len();
    assert!(
        encoded_len > 256 * 1024,
        "refusal payload must exceed old 256 KiB cap, got {encoded_len}"
    );

    let (mut host, mut channel) = pair().unwrap();
    let expected = refusal.clone();
    let writer = std::thread::spawn(move || {
        channel.send_refusal(&refusal).unwrap();
    });
    let received = wait_recv(&mut host);
    writer.join().unwrap();
    assert_eq!(
        received,
        RecvStatus::Message(ChildMessage::Refused(expected))
    );
}

#[test]
fn host_shuts_down_stream_when_closing_oversized_line_so_writer_unblocks() {
    let (mut host, mut channel) = pair().unwrap();
    let ask = LaunchAsk::UnmanagedCheckout {
        text: "enter?".to_owned(),
        name: "review".to_owned(),
        path: "/tmp/review".to_owned(),
    };
    let mut payload = serde_json::to_vec(&ask).unwrap();
    payload.push(b'\n');
    payload.resize(payload.len() + 4 * 1024 * 1024, b'x');
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let res = write_all_blocking(&mut channel.stream, &payload);
        let _ = done_tx.send(res);
    });

    assert_eq!(
        wait_recv(&mut host),
        RecvStatus::Message(ChildMessage::Ask(ask))
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        match host.try_recv() {
            RecvStatus::Pending if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            status => break status,
        }
    };
    assert_eq!(status, RecvStatus::Closed);

    let write_result = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    if write_result.is_err() {
        drop(host);
        let _ = writer.join();
        panic!("child writer remained blocked after host closed oversized line");
    }
    let err = write_result.unwrap();
    assert!(
        err.is_err(),
        "expected write error after host close, got Ok"
    );
    writer.join().unwrap();
    drop(host);
}
