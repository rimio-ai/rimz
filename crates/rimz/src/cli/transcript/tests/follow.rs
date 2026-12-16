use super::*;

fn temp_store_room(
    dir: &tempfile::TempDir,
    caller_channel: &str,
) -> (rimz::ResolvedWorkspace, rimz::StatePaths, rimz::Store) {
    let project_root = dir.path().join("repo");
    let caller_root = dir.path().join(caller_channel);
    std::fs::create_dir_all(&project_root).expect("project dir");
    std::fs::create_dir_all(&caller_root).expect("caller dir");
    let workspace_id = rimz::WorkspaceId::from_project_root(&project_root);
    let workspace = rimz::ResolvedWorkspace {
        workspace_id: workspace_id.clone(),
        project_root,
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Directory,
        worktree_root: caller_root,
        worktree_branch: None,
        session_name: "follow-unit-test".to_owned(),
        mux_hint: None,
    };
    let paths =
        rimz::StatePaths::under(workspace_id, &dir.path().join("state")).expect("state paths");
    let runtime = rimz::RuntimePaths::for_state(&paths).expect("runtime paths");
    let store = rimz::Store::open(paths.clone(), runtime).expect("open store");
    store
        .record_workspace(&workspace)
        .expect("record workspace");
    (workspace, paths, store)
}

struct SeedSession<'a> {
    kind: &'a str,
    session_id: &'a str,
    launch_id: Option<&'a str>,
    epoch: Option<u32>,
    role: Option<&'a str>,
    channel: &'a str,
    pane: &'a str,
}

fn seed_store_session(
    store: &rimz::Store,
    workspace: &rimz::ResolvedWorkspace,
    seed: SeedSession<'_>,
    signal: rimz::agents::LifecycleSignal,
) {
    seed_store_session_with_pid(store, workspace, seed, std::process::id(), signal);
}

fn seed_store_session_with_pid(
    store: &rimz::Store,
    workspace: &rimz::ResolvedWorkspace,
    seed: SeedSession<'_>,
    agent_pid: u32,
    signal: rimz::agents::LifecycleSignal,
) {
    let mut observation =
        rimz::agents::AgentLifecycleObservation::new(Some(seed.session_id.into()), signal);
    observation.launch.role = seed.role.map(str::to_owned);
    observation.launch.lane = Some(
        rimz::worktree::own_lane(&workspace.project_root, &workspace.project_root)
            .adopt(Some(seed.channel)),
    );
    observation.launch.epoch = seed.epoch;
    observation.agent_pid = Some(agent_pid);
    observation.pane_id = Some(rimz::ids::PaneId::from_parts(
        rimz::ids::MuxName::Zellij,
        seed.pane,
    ));
    let hook = match observation.signal {
        rimz::agents::LifecycleSignal::Ended => "SessionEnd",
        _ => "SessionStart",
    };
    if let Some(launch_id) = seed.launch_id
        && !matches!(observation.signal, rimz::agents::LifecycleSignal::Ended)
    {
        let mut launch_params = observation.launch.clone();
        launch_params.epoch = seed.epoch;
        let agent_name = seed.role.map_or_else(
            || seed.session_id.to_owned(),
            |role| format!("{role}-{}", seed.session_id),
        );
        let payload = rimz::store::event::AgentLaunchPayload {
            agent_id: seed.session_id.into(),
            launch_id: Some(launch_id.into()),
            system_prompt_digest: None,
            agent_name,
            agent_name_explicit: false,
            launch: launch_params,
            state: rimz::store::event::AgentLaunchState::Bound,
            run_id: None,
            pane_id: observation.pane_id.clone(),
            runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                seed.session_id,
                agent_pid,
                None,
            )),
            worktree_path: None,
            worktree_branch: None,
            prompt: None,
            description: None,
        };
        store
            .append_event(&rimz::EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked(seed.kind),
                payload,
            ))
            .expect("append launch");
    }
    store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            seed.kind,
            hook,
            &observation,
        ))
        .expect("append lifecycle");
}

fn append_role_entry(
    paths: &rimz::StatePaths,
    kind: &str,
    session_id: &str,
    role: Option<&str>,
    channel: &str,
    text: &str,
    at: jiff::Timestamp,
) {
    let mut entry = log_entry(kind, session_id, TranscriptKind::Prompt, None, text);
    entry.role = role.map(str::to_owned);
    entry.channel = Some(rimz::ids::LaneName::dashed(channel));
    entry.at = at;
    rimz::transcript::append(paths, &entry).expect("append transcript");
}

fn poll_follow_texts(
    workspace: &rimz::ResolvedWorkspace,
    paths: &rimz::StatePaths,
    target: Option<&str>,
    pinned: &mut Option<PinnedAgent>,
    cursor: &mut Option<FollowCursor>,
) -> Result<(RenderedChat, Vec<String>)> {
    let view = chat_view_for_scope(
        workspace,
        paths,
        target,
        None,
        None,
        false,
        ViewMode {
            hidden: Hidden::Show,
            flat: true,
            since: jiff::Timestamp::UNIX_EPOCH,
        },
        Some(pinned),
    )?;
    let texts = match cursor {
        None => {
            *cursor = Some(FollowCursor::seed(&view));
            view.entries
                .iter()
                .map(|entry| entry.chat.text.clone())
                .collect()
        }
        Some(cursor) => cursor
            .advance(&view)
            .into_iter()
            .map(|index| view.entries[index].chat.text.clone())
            .collect(),
    };
    Ok((view, texts))
}

#[test]
fn follow_first_read_refuses_unresolved_target() {
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, _store) = temp_store_room(&dir, "caller");
    append_role_entry(
        &paths,
        "claude",
        "coder-probe",
        Some("coder"),
        "probe",
        "initial",
        now,
    );

    let mut pinned = None;
    let mut cursor = None;
    let err = poll_follow_texts(
        &workspace,
        &paths,
        Some("@nobody"),
        &mut pinned,
        &mut cursor,
    )
    .expect_err("unresolved target must fail on first read");
    assert!(
        matches!(
            err.downcast_ref::<rimz::address::TargetErr>(),
            Some(rimz::address::TargetErr::NoMatch { .. })
        ),
        "expected TargetErr::NoMatch, got: {err:#}"
    );
    let rendered = err.to_string();
    assert_eq!(
        rendered,
        "no agent matches target `@nobody`; run `rimz agents list` to see live agents"
    );
    assert!(pinned.is_none());
}

#[test]
fn follow_first_read_matches_one_shot_and_widens_live_launch_mates() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();

    // One live row: first follow view matches one-shot chat_view_with_mode.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "sess-1",
                launch_id: Some("launch-1"),
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "claude",
            "sess-1",
            Some("coder"),
            "caller",
            "live turn",
            now + jiff::SignedDuration::from_secs(60),
        );

        let one_shot = chat_view_with_mode(
            &workspace,
            &paths,
            Some("@coder"),
            None,
            None,
            false,
            ViewMode {
                hidden: Hidden::Show,
                flat: true,
                since: jiff::Timestamp::UNIX_EPOCH,
            },
        )
        .expect("one-shot view");
        let one_shot_texts: Vec<_> = one_shot
            .entries
            .iter()
            .map(|entry| entry.chat.text.clone())
            .collect();
        let mut pinned = None;
        let mut cursor = None;
        let (first, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("first follow poll");
        assert_eq!(first.channel, one_shot.channel);
        assert_eq!(first.focus, one_shot.focus);
        assert_eq!(first_texts, one_shot_texts);
    }

    // Closed agent (zero rows in runtime snapshot): first follow view matches one-shot.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "closed-sess",
                launch_id: Some("launch-closed"),
                epoch: None,
                role: Some("coder"),
                channel: "probe",
                pane: "terminal_1",
            },
            Registered,
        );
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "closed-sess",
                launch_id: None,
                epoch: None,
                role: Some("coder"),
                channel: "probe",
                pane: "terminal_1",
            },
            Ended,
        );
        append_role_entry(
            &paths,
            "claude",
            "closed-sess",
            Some("coder"),
            "probe",
            "closed turn",
            now,
        );

        let one_shot = chat_view_with_mode(
            &workspace,
            &paths,
            Some("@coder"),
            None,
            None,
            false,
            ViewMode {
                hidden: Hidden::Show,
                flat: true,
                since: jiff::Timestamp::UNIX_EPOCH,
            },
        )
        .expect("one-shot closed view");
        let one_shot_texts: Vec<_> = one_shot
            .entries
            .iter()
            .map(|entry| entry.chat.text.clone())
            .collect();
        let mut pinned = None;
        let mut cursor = None;
        let (first, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("first closed follow poll");
        assert_eq!(first.channel, one_shot.channel);
        assert_eq!(first.focus, one_shot.focus);
        assert_eq!(first_texts, one_shot_texts);
    }

    // Two live rows sharing one launch id at the same epoch (provider fork /
    // /clear predecessor still live): first read widens immediately so the
    // second poll does not emit the mate's history as new.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "sess-1",
                launch_id: Some("launch-pair"),
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "sess-mate",
                launch_id: Some("launch-pair"),
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_2",
            },
            Registered,
        );
        assert_eq!(
            store.snapshot_cached().expect("snapshot").agents.len(),
            2,
            "both launch-mates must be live simultaneously"
        );
        append_role_entry(
            &paths,
            "claude",
            "sess-1",
            Some("coder"),
            "caller",
            "sess-1 turn",
            now + jiff::SignedDuration::from_secs(60),
        );
        append_role_entry(
            &paths,
            "claude",
            "sess-mate",
            Some("coder"),
            "caller",
            "sess-mate turn",
            now + jiff::SignedDuration::from_secs(70),
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("sess-1"), &mut pinned, &mut cursor)
                .expect("first read widens live launch-mates");
        assert_eq!(first_texts, vec!["sess-1 turn", "sess-mate turn"]);

        let (_, second_texts) =
            poll_follow_texts(&workspace, &paths, Some("sess-1"), &mut pinned, &mut cursor)
                .expect("second read sees nothing new");
        assert!(
            second_texts.is_empty(),
            "launch-mate history must not arrive on the second poll: {second_texts:?}"
        );
    }

    // Ended session targeted by exact id while another session of the same
    // launch is live: one-shot shows the ended session, whereas follow's first
    // read expands to the live successor and shows it instead.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "sess-old",
                launch_id: Some("launch-swap"),
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "sess-old",
                launch_id: None,
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Ended,
        );
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "sess-live",
                launch_id: Some("launch-swap"),
                epoch: Some(1),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_2",
            },
            Registered,
        );
        let snap = store.snapshot_cached().expect("snapshot");
        assert_eq!(
            snap.agents.len(),
            1,
            "only the live successor stays in the runtime snapshot: {:?}",
            snap.agents
        );
        assert_eq!(snap.agents[0].agent_id.as_str(), "sess-live");
        append_role_entry(
            &paths,
            "claude",
            "sess-old",
            Some("coder"),
            "caller",
            "ended turn",
            now - jiff::SignedDuration::from_secs(60),
        );
        append_role_entry(
            &paths,
            "claude",
            "sess-live",
            Some("coder"),
            "caller",
            "live successor turn",
            now + jiff::SignedDuration::from_secs(60),
        );

        let one_shot = chat_view_with_mode(
            &workspace,
            &paths,
            Some("sess-old"),
            None,
            None,
            false,
            ViewMode {
                hidden: Hidden::Show,
                flat: true,
                since: jiff::Timestamp::UNIX_EPOCH,
            },
        )
        .expect("one-shot ended session view");
        let one_shot_texts: Vec<_> = one_shot
            .entries
            .iter()
            .map(|entry| entry.chat.text.clone())
            .collect();
        assert_eq!(one_shot_texts, vec!["ended turn"]);

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) = poll_follow_texts(
            &workspace,
            &paths,
            Some("sess-old"),
            &mut pinned,
            &mut cursor,
        )
        .expect("first follow read expands ended session to live launch successor");
        assert_eq!(first_texts, vec!["live successor turn"]);

        let (_, second_texts) = poll_follow_texts(
            &workspace,
            &paths,
            Some("sess-old"),
            &mut pinned,
            &mut cursor,
        )
        .expect("second poll emits nothing new");
        assert!(
            second_texts.is_empty(),
            "live successor history must not repeat on the second poll: {second_texts:?}"
        );
    }
}

#[test]
fn follow_keeps_closed_cross_channel_agent_when_it_resumes() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, store) = temp_store_room(&dir, "caller");
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "coder-probe",
            launch_id: Some("launch-coder"),
            epoch: None,
            role: Some("coder"),
            channel: "probe",
            pane: "terminal_1",
        },
        Registered,
    );
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "coder-probe",
            launch_id: None,
            epoch: None,
            role: Some("coder"),
            channel: "probe",
            pane: "terminal_1",
        },
        Ended,
    );
    append_role_entry(
        &paths,
        "claude",
        "coder-probe",
        Some("coder"),
        "probe",
        "before resume",
        now,
    );

    let mut pinned = None;
    let mut cursor = None;
    let (first, first_texts) =
        poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
            .expect("first follow poll");
    assert_eq!(first.channel.as_deref(), Some("probe"));
    assert_eq!(first.focus.as_deref(), Some("@coder"));
    assert_eq!(first_texts, vec!["before resume"]);

    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "coder-probe",
            launch_id: Some("launch-coder"),
            epoch: None,
            role: Some("coder"),
            channel: "probe",
            pane: "terminal_1",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "coder-probe",
        Some("coder"),
        "probe",
        "after resume",
        now + jiff::SignedDuration::from_secs(60),
    );
    let (second, second_texts) =
        poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
            .expect("poll must keep running when agent resumes in #probe");
    assert_eq!(second.channel.as_deref(), Some("probe"));
    assert_eq!(second.focus.as_deref(), Some("@coder"));
    assert_eq!(second_texts, vec!["after resume"]);
}

#[test]
fn follow_keeps_closed_agent_across_fresh_restart_via_retained_launch() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, store) = temp_store_room(&dir, "caller");
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "coder-closed",
            launch_id: Some("launch-closed-restart"),
            epoch: Some(0),
            role: Some("coder"),
            channel: "probe",
            pane: "terminal_1",
        },
        Registered,
    );
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "coder-closed",
            launch_id: None,
            epoch: Some(0),
            role: Some("coder"),
            channel: "probe",
            pane: "terminal_1",
        },
        Ended,
    );
    assert!(
        store.snapshot_cached().expect("snapshot").agents.is_empty(),
        "closed agent must be absent from the runtime snapshot"
    );
    assert!(
        store
            .audit_rows()
            .expect("audit rows")
            .find("claude", &AgentSessionId::from("coder-closed"))
            .is_some(),
        "closed agent must remain in retained audit rows"
    );
    append_role_entry(
        &paths,
        "claude",
        "coder-closed",
        Some("coder"),
        "probe",
        "before restart",
        now - jiff::SignedDuration::from_secs(60),
    );

    let mut pinned = None;
    let mut cursor = None;
    let (first, first_texts) =
        poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
            .expect("first follow poll resolves closed agent");
    assert_eq!(first.channel.as_deref(), Some("probe"));
    assert_eq!(first.focus.as_deref(), Some("@coder"));
    assert_eq!(first_texts, vec!["before restart"]);

    // Fresh restart onto the same launch id at a higher epoch under a new session id.
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "coder-fresh",
            launch_id: Some("launch-closed-restart"),
            epoch: Some(1),
            role: Some("coder"),
            channel: "probe",
            pane: "terminal_2",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "coder-fresh",
        Some("coder"),
        "probe",
        "after fresh restart",
        now + jiff::SignedDuration::from_secs(60),
    );
    let (_, second_texts) =
        poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
            .expect("poll follows fresh restart of closed agent via retained launch id");
    assert_eq!(second_texts, vec!["after fresh restart"]);
}

#[test]
fn follow_ignores_later_namesake_under_another_launch() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, store) = temp_store_room(&dir, "caller");
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "old-worker",
            launch_id: Some("launch-old"),
            epoch: None,
            role: Some("worker"),
            channel: "caller",
            pane: "terminal_1",
        },
        Registered,
    );
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "old-worker",
            launch_id: None,
            epoch: None,
            role: Some("worker"),
            channel: "caller",
            pane: "terminal_1",
        },
        Ended,
    );
    append_role_entry(
        &paths,
        "claude",
        "old-worker",
        Some("worker"),
        "caller",
        "old worker line",
        now,
    );

    let mut pinned = None;
    let mut cursor = None;
    let (_, first_texts) = poll_follow_texts(
        &workspace,
        &paths,
        Some("@worker"),
        &mut pinned,
        &mut cursor,
    )
    .expect("first poll resolves closed worker");
    assert_eq!(first_texts, vec!["old worker line"]);

    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "new-worker",
            launch_id: Some("launch-new"),
            epoch: None,
            role: Some("worker"),
            channel: "caller",
            pane: "terminal_2",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "new-worker",
        Some("worker"),
        "caller",
        "new namesake line",
        now + jiff::SignedDuration::from_secs(60),
    );
    let (_, second_texts) = poll_follow_texts(
        &workspace,
        &paths,
        Some("@worker"),
        &mut pinned,
        &mut cursor,
    )
    .expect("second poll stays pinned");
    assert!(
        second_texts.is_empty(),
        "later namesake under another launch must be ignored, got {second_texts:?}"
    );
}

#[test]
fn follow_stays_with_agent_across_picker_revive_restart_and_molt() {
    use rimz::agents::LifecycleSignal::Registered;
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, store) = temp_store_room(&dir, "caller");
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "sess-1",
            launch_id: Some("launch-a"),
            epoch: Some(0),
            role: Some("coder"),
            channel: "caller",
            pane: "terminal_1",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "sess-1",
        Some("coder"),
        "caller",
        "initial turn",
        now + jiff::SignedDuration::from_secs(60),
    );

    // Target by exact session id so handle re-resolution cannot satisfy swaps by accident.
    let mut pinned = None;
    let mut cursor = None;
    let (_, first_texts) =
        poll_follow_texts(&workspace, &paths, Some("sess-1"), &mut pinned, &mut cursor)
            .expect("initial follow");
    assert_eq!(first_texts, vec!["initial turn"]);

    // Picker revive rebinds sess-1 from launch-a to launch-b through the real fold.
    store
        .append_event(&rimz::EventEnvelope::agent_attached(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentAttachPayload {
                record: None,
                tier: None,
                middleware: None,
                labels: Default::default(),
                mode: None,
                agent_id: "sess-1".into(),
                isolation: None,
                effective_isolation: None,
                launch_id: Some("launch-b".into()),
                epoch: Some(1),
                login: None,
                pane_id: rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, "terminal_1"),
                pane_pid: None,
                runtime_owner: rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "sess-1",
                    std::process::id(),
                    None,
                ),
            },
        ))
        .expect("append picker revive attach");
    let revived_snap = store.snapshot_cached().expect("snapshot after revive");
    let revived_row = revived_snap
        .agents
        .iter()
        .find(|row| row.agent_id.as_str() == "sess-1")
        .expect("revived row");
    assert_eq!(
        revived_row.launch_id.as_ref().map(|id| id.as_str()),
        Some("launch-b")
    );
    assert_eq!(
        revived_row.prior_launch_ids,
        vec![AgentSessionId::from("launch-a")]
    );

    // Poll observes the picker-revived row so launch-b is absorbed into the pin.
    let (_, revive_texts) =
        poll_follow_texts(&workspace, &paths, Some("sess-1"), &mut pinned, &mut cursor)
            .expect("poll after picker revive");
    assert!(revive_texts.is_empty(), "{revive_texts:?}");

    // Fresh restart onto launch-b (swaps do not copy prior_launch_ids).
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "sess-2",
            launch_id: Some("launch-b"),
            epoch: Some(2),
            role: Some("coder"),
            channel: "caller",
            pane: "terminal_2",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "sess-2",
        Some("coder"),
        "caller",
        "after fresh restart",
        now + jiff::SignedDuration::from_secs(70),
    );
    let (_, restart_texts) =
        poll_follow_texts(&workspace, &paths, Some("sess-1"), &mut pinned, &mut cursor)
            .expect("poll after fresh restart");
    assert_eq!(restart_texts, vec!["after fresh restart"]);

    // Cross-kind molt onto launch-b stays followed through launch_members.
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "codex",
            session_id: "sess-3",
            launch_id: Some("launch-b"),
            epoch: Some(3),
            role: Some("coder"),
            channel: "caller",
            pane: "terminal_3",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "codex",
        "sess-3",
        Some("coder"),
        "caller",
        "after molt",
        now + jiff::SignedDuration::from_secs(80),
    );
    let (_, molt_texts) =
        poll_follow_texts(&workspace, &paths, Some("sess-1"), &mut pinned, &mut cursor)
            .expect("poll after cross-kind molt");
    assert_eq!(molt_texts, vec!["after molt"]);
}

#[test]
fn follow_follows_hand_started_clear_successor() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, store) = temp_store_room(&dir, "caller");
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "hand-sess-1",
            launch_id: None,
            epoch: None,
            role: None,
            channel: "caller",
            pane: "terminal_1",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "hand-sess-1",
        None,
        "caller",
        "before clear",
        now + jiff::SignedDuration::from_secs(60),
    );

    let mut pinned = None;
    let mut cursor = None;
    let (_, first_texts) = poll_follow_texts(
        &workspace,
        &paths,
        Some("@claude"),
        &mut pinned,
        &mut cursor,
    )
    .expect("hand-started agent resolves");
    assert_eq!(first_texts, vec!["before clear"]);

    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "hand-sess-1",
            launch_id: None,
            epoch: None,
            role: None,
            channel: "caller",
            pane: "terminal_1",
        },
        Ended,
    );
    seed_store_session(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "hand-sess-2",
            launch_id: None,
            epoch: None,
            role: None,
            channel: "caller",
            pane: "terminal_1",
        },
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "hand-sess-2",
        None,
        "caller",
        "after clear",
        now + jiff::SignedDuration::from_secs(70),
    );

    let (_, second_texts) = poll_follow_texts(
        &workspace,
        &paths,
        Some("@claude"),
        &mut pinned,
        &mut cursor,
    )
    .expect("pinned follow stays with the hand-started agent across /clear");
    assert_eq!(second_texts, vec!["after clear"]);
}

#[test]
fn follow_follows_clear_successor_across_log_rotation() {
    use rimz::agents::LifecycleSignal::Registered;
    let now = jiff::Timestamp::now();
    let pid = std::process::id();
    #[cfg(unix)]
    let other_pid = std::os::unix::process::parent_id();
    #[cfg(not(unix))]
    let other_pid = pid.wrapping_add(1);
    assert_ne!(pid, other_pid);
    let mut outcomes = Vec::new();

    for (label, kind, launch_id, role, target, stamp_successor, successor_pid) in [
        (
            "hand_started_codex",
            "codex",
            None,
            None,
            "@codex",
            false,
            pid,
        ),
        (
            "launched_codex_stamped",
            "codex",
            Some("launch-coder"),
            Some("coder"),
            "@coder",
            true,
            pid,
        ),
        (
            "launched_codex_unstamped",
            "codex",
            Some("launch-coder"),
            Some("coder"),
            "@coder",
            false,
            pid,
        ),
        (
            "different_pid_after_rotation",
            "codex",
            None,
            None,
            "@codex",
            false,
            other_pid,
        ),
    ] {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session_with_pid(
            &store,
            &workspace,
            SeedSession {
                kind,
                session_id: "sess-1",
                launch_id,
                epoch: launch_id.map(|_| 0),
                role,
                channel: "caller",
                pane: "terminal_1",
            },
            pid,
            Registered,
        );
        append_role_entry(
            &paths,
            kind,
            "sess-1",
            role,
            "caller",
            "before clear",
            now + jiff::SignedDuration::from_secs(60),
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some(target), &mut pinned, &mut cursor)
                .expect("initial follow poll");
        assert_eq!(first_texts, vec!["before clear"], "{label}");

        // Rotate the event log so sess-1 lives only in agents-carryover.json.
        assert!(
            store
                .rotate_event_log(1, None)
                .expect("rotate event log")
                .rotation
                .is_rotated(),
            "{label}: event log must rotate"
        );

        // Register /clear successor via lifecycle hook only (no AgentLaunch and
        // no SessionEnd for sess-1).
        let mut obs =
            rimz::agents::AgentLifecycleObservation::new(Some("sess-2".into()), Registered);
        obs.agent_pid = Some(successor_pid);
        obs.pane_id = Some(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Zellij,
            "terminal_1",
        ));
        obs.origin = Some(rimz::agents::SessionOrigin::Fresh);
        if stamp_successor {
            obs.launch_id = launch_id.map(Into::into);
            obs.agent_name = role.map(str::to_owned);
        }
        store
            .append_event(&rimz::EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                kind,
                "SessionStart",
                &obs,
            ))
            .expect("append successor registration");
        append_role_entry(
            &paths,
            kind,
            "sess-2",
            role,
            "caller",
            "after rotated clear",
            now + jiff::SignedDuration::from_secs(70),
        );

        let (_, second_texts) =
            poll_follow_texts(&workspace, &paths, Some(target), &mut pinned, &mut cursor)
                .expect("follow poll after rotated /clear");
        outcomes.push((label, second_texts));
    }

    assert_eq!(
        outcomes,
        vec![
            ("hand_started_codex", vec!["after rotated clear".to_owned()]),
            (
                "launched_codex_stamped",
                vec!["after rotated clear".to_owned()],
            ),
            (
                "launched_codex_unstamped",
                vec!["after rotated clear".to_owned()],
            ),
            ("different_pid_after_rotation", Vec::new()),
        ],
        "pinned follow must stay with same-process hand-started and launched agents across rotation + /clear and skip a different process"
    );
}

#[test]
fn follow_does_not_follow_different_process_later_in_same_pane() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();
    let dir = tempfile::TempDir::new().unwrap();
    let (workspace, paths, store) = temp_store_room(&dir, "caller");
    let first_pid = std::process::id();
    #[cfg(unix)]
    let second_pid = std::os::unix::process::parent_id();
    #[cfg(not(unix))]
    let second_pid = first_pid.wrapping_add(1);
    assert_ne!(first_pid, second_pid);

    seed_store_session_with_pid(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "hand-sess-1",
            launch_id: None,
            epoch: None,
            role: None,
            channel: "caller",
            pane: "terminal_1",
        },
        first_pid,
        Registered,
    );
    append_role_entry(
        &paths,
        "claude",
        "hand-sess-1",
        None,
        "caller",
        "before process exit",
        now + jiff::SignedDuration::from_secs(60),
    );

    let mut pinned = None;
    let mut cursor = None;
    let (_, first_texts) = poll_follow_texts(
        &workspace,
        &paths,
        Some("@claude"),
        &mut pinned,
        &mut cursor,
    )
    .expect("hand-started agent resolves");
    assert_eq!(first_texts, vec!["before process exit"]);

    seed_store_session_with_pid(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "hand-sess-1",
            launch_id: None,
            epoch: None,
            role: None,
            channel: "caller",
            pane: "terminal_1",
        },
        first_pid,
        Ended,
    );
    seed_store_session_with_pid(
        &store,
        &workspace,
        SeedSession {
            kind: "claude",
            session_id: "hand-sess-2",
            launch_id: None,
            epoch: None,
            role: None,
            channel: "caller",
            pane: "terminal_1",
        },
        second_pid,
        Registered,
    );
    let snap = store.snapshot_cached().expect("snapshot after new process");
    let second = snap
        .agents
        .iter()
        .find(|row| row.agent_id.as_str() == "hand-sess-2")
        .expect("second process is visible in runtime snapshot");
    assert_eq!(
        second.launch_id, None,
        "a different process in the same pane must stay unlinked"
    );
    append_role_entry(
        &paths,
        "claude",
        "hand-sess-2",
        None,
        "caller",
        "skip-other-process",
        now + jiff::SignedDuration::from_secs(70),
    );

    let (_, second_texts) = poll_follow_texts(
        &workspace,
        &paths,
        Some("@claude"),
        &mut pinned,
        &mut cursor,
    )
    .expect("pinned follow stays on hand-sess-1");
    assert!(
        second_texts.is_empty(),
        "a different process started later in the same pane must not join the pin: {second_texts:?}"
    );
}

#[test]
fn follow_does_not_join_other_kind_with_same_session_id() {
    use rimz::agents::LifecycleSignal::{Ended, Registered};
    let now = jiff::Timestamp::now();

    // Live no-launch-id session: another kind reusing the same session id text
    // must not join the pin.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "shared-sess",
                launch_id: None,
                epoch: None,
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "claude",
            "shared-sess",
            Some("coder"),
            "caller",
            "before other kind",
            now + jiff::SignedDuration::from_secs(60),
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("first poll pins live no-launch-id session");
        assert_eq!(first_texts, vec!["before other kind"]);

        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "codex",
                session_id: "shared-sess",
                launch_id: None,
                epoch: None,
                role: Some("other"),
                channel: "caller",
                pane: "terminal_2",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "codex",
            "shared-sess",
            Some("other"),
            "caller",
            "skip-other-kind",
            now + jiff::SignedDuration::from_secs(70),
        );
        append_role_entry(
            &paths,
            "claude",
            "shared-sess",
            Some("coder"),
            "caller",
            "same-kind-turn",
            now + jiff::SignedDuration::from_secs(80),
        );

        let (_, second_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("second poll ignores other-kind session id collision");
        assert_eq!(
            second_texts,
            vec!["same-kind-turn"],
            "other-kind row sharing a no-launch-id session id must not join: {second_texts:?}"
        );
    }

    // Closed no-launch-id session pinned through retained audit rows: another
    // kind with the same session id text must not join either.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "closed-shared",
                launch_id: None,
                epoch: None,
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "closed-shared",
                launch_id: None,
                epoch: None,
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Ended,
        );
        append_role_entry(
            &paths,
            "claude",
            "closed-shared",
            Some("coder"),
            "caller",
            "closed initial",
            now,
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("first poll pins closed no-launch-id session");
        assert_eq!(first_texts, vec!["closed initial"]);

        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "codex",
                session_id: "closed-shared",
                launch_id: None,
                epoch: None,
                role: Some("other"),
                channel: "caller",
                pane: "terminal_2",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "codex",
            "closed-shared",
            Some("other"),
            "caller",
            "skip-closed-other-kind",
            now + jiff::SignedDuration::from_secs(60),
        );

        let (_, second_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("second poll stays pinned on closed claude session");
        assert!(
            second_texts.is_empty(),
            "other-kind row sharing a closed no-launch-id session id must not join: {second_texts:?}"
        );
    }

    // Known-launch session: a row of another kind whose launch_id equals the
    // followed session's id (e.g. a hand-started other provider restarted via
    // swap_identity) must not join because expansion queries launch keys alone.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "known-sess",
                launch_id: Some("launch-claude"),
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "claude",
            "known-sess",
            Some("coder"),
            "caller",
            "before swap collision",
            now + jiff::SignedDuration::from_secs(60),
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("first poll pins known-launch session");
        assert_eq!(first_texts, vec!["before swap collision"]);

        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "codex",
                session_id: "codex-swap",
                launch_id: Some("known-sess"),
                epoch: Some(1),
                role: Some("other"),
                channel: "caller",
                pane: "terminal_2",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "codex",
            "codex-swap",
            Some("other"),
            "caller",
            "skip-other-kind-swap",
            now + jiff::SignedDuration::from_secs(70),
        );
        append_role_entry(
            &paths,
            "claude",
            "known-sess",
            Some("coder"),
            "caller",
            "claude-own-turn",
            now + jiff::SignedDuration::from_secs(80),
        );

        let (_, second_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("second poll ignores other-kind swap carrying followed session id");
        assert_eq!(
            second_texts,
            vec!["claude-own-turn"],
            "other-kind row with launch_id equal to a known-launch session id must not join: {second_texts:?}"
        );
    }
}

#[test]
fn follow_survives_pruned_store_rows_gone_run_and_swept_log() {
    use rimz::agents::LifecycleSignal::Registered;
    let now = jiff::Timestamp::now();

    // A run_<id> target resolves once, keeps printing new entries after the run
    // record and store rows disappear, and waits silently when buckets are swept.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "run-sess",
                launch_id: Some("launch-run"),
                epoch: None,
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        let mut run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            "ship it".to_owned(),
            workspace.project_root.clone(),
        );
        run.agent_id = Some("run-sess".into());
        rimz::harness::run::create(&paths, &run).expect("create run record");
        append_role_entry(
            &paths,
            "claude",
            "run-sess",
            Some("coder"),
            "caller",
            "run start",
            now + jiff::SignedDuration::from_secs(60),
        );

        let target = run.run_id.to_string();
        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some(&target), &mut pinned, &mut cursor)
                .expect("run target resolves on first read");
        assert_eq!(first_texts, vec!["run start"]);

        std::fs::remove_dir_all(&paths.runs_dir).expect("remove runs");
        std::fs::remove_file(&paths.workspace_record).expect("remove workspace record");
        append_role_entry(
            &paths,
            "claude",
            "run-sess",
            Some("coder"),
            "caller",
            "after prune",
            now + jiff::SignedDuration::from_secs(70),
        );
        let (_, after_prune) =
            poll_follow_texts(&workspace, &paths, Some(&target), &mut pinned, &mut cursor)
                .expect("follow survives deleted run record and absent store rows");
        assert_eq!(after_prune, vec!["after prune"]);

        std::fs::remove_dir_all(&paths.transcript_dir).expect("sweep transcript");
        let (_, swept) =
            poll_follow_texts(&workspace, &paths, Some(&target), &mut pinned, &mut cursor)
                .expect("swept transcript waits silently");
        assert!(swept.is_empty(), "{swept:?}");
    }

    // A closed agent with no retained store row at first read pins its session
    // alone and keeps waiting silently after transcript buckets are swept.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, _store) = temp_store_room(&dir, "caller");
        append_role_entry(
            &paths,
            "claude",
            "orphan-sess",
            Some("coder"),
            "caller",
            "only log",
            now,
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("closed agent without retained row resolves");
        assert_eq!(first_texts, vec!["only log"]);

        std::fs::remove_dir_all(&paths.transcript_dir).expect("sweep transcript");
        let (second, second_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("orphan pin keeps waiting silently after sweep");
        assert_eq!(second.channel.as_deref(), Some("caller"));
        assert_eq!(second.focus.as_deref(), Some("@coder"));
        assert!(second_texts.is_empty(), "{second_texts:?}");
    }

    // A closed agent with no retained store row at first read pins its session
    // id as its own launch key, so when it comes back under a launch id and
    // later fresh-restarts, follow absorbs that launch and stays with it.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        append_role_entry(
            &paths,
            "claude",
            "orphan-comeback",
            Some("coder"),
            "caller",
            "orphan initial",
            now - jiff::SignedDuration::from_secs(60),
        );
        assert!(
            store
                .audit_rows()
                .expect("audit rows")
                .find("claude", &AgentSessionId::from("orphan-comeback"))
                .is_none(),
            "orphan session must have no retained row at first read"
        );

        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("orphan session resolves on first read");
        assert_eq!(first_texts, vec!["orphan initial"]);

        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "orphan-comeback",
                launch_id: Some("launch-comeback"),
                epoch: Some(0),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        let (_, revive_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("poll absorbs launch id when orphan returns");
        assert!(revive_texts.is_empty(), "{revive_texts:?}");

        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "orphan-fresh",
                launch_id: Some("launch-comeback"),
                epoch: Some(1),
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_2",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "claude",
            "orphan-fresh",
            Some("coder"),
            "caller",
            "after comeback restart",
            now + jiff::SignedDuration::from_secs(60),
        );
        let (_, restart_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("follow stays with orphan across restart after comeback");
        assert_eq!(restart_texts, vec!["after comeback restart"]);
    }
}

#[test]
fn follow_poll_fails_on_unreadable_transcript_or_store() {
    use rimz::agents::LifecycleSignal::Registered;
    let now = jiff::Timestamp::now();

    // Unreadable transcript bucket fails the follow poll.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "log-sess",
                launch_id: Some("launch-log"),
                epoch: None,
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "claude",
            "log-sess",
            Some("coder"),
            "caller",
            "before log failure",
            now + jiff::SignedDuration::from_secs(60),
        );
        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("initial read");
        assert_eq!(first_texts, vec!["before log failure"]);

        let bucket = paths.transcript_dir.join("2026-06-01.jsonl");
        std::fs::create_dir_all(&bucket).expect("corrupt bucket as dir");
        assert!(
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .is_err(),
            "unreadable transcript log must fail the follow poll"
        );
    }

    // Unreadable store snapshot/event log fails the follow poll.
    {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, store) = temp_store_room(&dir, "caller");
        seed_store_session(
            &store,
            &workspace,
            SeedSession {
                kind: "claude",
                session_id: "store-sess",
                launch_id: Some("launch-store"),
                epoch: None,
                role: Some("coder"),
                channel: "caller",
                pane: "terminal_1",
            },
            Registered,
        );
        append_role_entry(
            &paths,
            "claude",
            "store-sess",
            Some("coder"),
            "caller",
            "before store failure",
            now + jiff::SignedDuration::from_secs(60),
        );
        let mut pinned = None;
        let mut cursor = None;
        let (_, first_texts) =
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .expect("initial read");
        assert_eq!(first_texts, vec!["before store failure"]);

        if let Some(latest) = paths.latest_snapshot() {
            let _ = std::fs::remove_file(latest);
        }
        let _ = std::fs::remove_file(&paths.events_log);
        std::fs::create_dir_all(&paths.events_log).expect("corrupt events log as dir");
        assert!(
            poll_follow_texts(&workspace, &paths, Some("@coder"), &mut pinned, &mut cursor)
                .is_err(),
            "unreadable store must fail the follow poll"
        );
    }
}

#[test]
fn place_follow_resolves_each_poll_and_picks_up_newcomers() {
    let now = jiff::Timestamp::now();
    for (target, caller, expected_channel, entry_channel) in [
        (Some("#docs"), "root", Some("docs"), "docs"),
        (Some("@all"), "root", None, "docs"),
        (Some("@all#docs"), "root", Some("docs"), "docs"),
        (None, "root", Some("root"), "root"),
    ] {
        let dir = tempfile::TempDir::new().unwrap();
        let (workspace, paths, _store) = temp_store_room(&dir, caller);
        append_role_entry(
            &paths,
            "claude",
            "first-agent",
            Some("alpha"),
            entry_channel,
            "first in place",
            now,
        );

        let mut pinned = None;
        let mut cursor = None;
        let (first, first_texts) =
            poll_follow_texts(&workspace, &paths, target, &mut pinned, &mut cursor)
                .expect("initial place follow");
        assert_eq!(first.channel.as_deref(), expected_channel, "{target:?}");
        assert!(pinned.is_none(), "place target must not pin: {target:?}");
        assert_eq!(first_texts, vec!["first in place"], "{target:?}");

        append_role_entry(
            &paths,
            "codex",
            "second-agent",
            Some("beta"),
            entry_channel,
            "newcomer in place",
            now + jiff::SignedDuration::from_secs(60),
        );
        let (second, second_texts) =
            poll_follow_texts(&workspace, &paths, target, &mut pinned, &mut cursor)
                .expect("place follow picks up newcomer");
        assert_eq!(second.channel.as_deref(), expected_channel, "{target:?}");
        assert!(
            pinned.is_none(),
            "place target must stay unpinned: {target:?}"
        );
        assert_eq!(second_texts, vec!["newcomer in place"], "{target:?}");
    }
}
