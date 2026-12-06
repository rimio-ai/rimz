use super::*;
use crate::ids::MuxName;

#[test]
fn listing_positions_reach_tabs_and_legacy_frames_omit_them() {
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        panes: vec![pane("terminal_1", "tab_0", None, false)],
        views: Vec::new(),
        positions: vec![("tab_0".to_owned(), 4)],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: None,
    });
    let json = serde_json::to_value(&frame.tabs[0]).unwrap();
    let mut legacy = json.clone();
    legacy.as_object_mut().unwrap().remove("position");
    let legacy: TabFrame = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        (
            frame.tabs[0].position,
            json.get("position"),
            legacy.position,
            serde_json::to_value(legacy)
                .unwrap()
                .get("position")
                .cloned()
        ),
        (Some(4), Some(&serde_json::json!(4)), None, None),
    );
}

fn pane(raw: &str, view: &str, command: Option<&str>, _focused: bool) -> PaneRef {
    PaneRef {
        pane_id: PaneId::from_parts(MuxName::Zellij, raw),
        session_name: "rimz-test".to_owned(),
        view_id: Some(view.to_owned()),
        view_kind: Some(ViewKind::Tab),
        view_name: None,
        title: None,
        is_floating: false,
        command: command.map(ToOwned::to_owned),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some("/repo/main".to_owned()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

#[test]
fn listing_naming_is_lifted_by_view_and_old_frames_default_to_user() {
    let naming = crate::mux::tab_name::ViewNaming {
        automatic: false,
        owner: Some(crate::mux::tab_name::TabOwnerRecord {
            base: "opus".to_owned(),
            founders: vec![PaneId::from_parts(MuxName::Zellij, "terminal_1")],
        }),
    };
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        panes: vec![
            pane("terminal_1", "tab_0", None, false),
            pane("terminal_2", "tab_1", None, false),
        ],
        views: vec![("tab_0".to_owned(), naming.clone())],
        positions: Vec::new(),
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: None,
    });
    assert_eq!(frame.tabs[0].naming, naming);
    assert_eq!(frame.tabs[1].naming, Default::default());
    let mut old = serde_json::to_value(&frame).unwrap();
    old["tabs"][0].as_object_mut().unwrap().remove("naming");
    assert_eq!(
        serde_json::from_value::<PaneFrame>(old).unwrap().tabs[0].naming,
        Default::default()
    );
}

#[test]
fn floating_flag_survives_frame_round_trip() {
    let mut pane = pane("terminal_1", "tab_0", Some("codex"), true);
    pane.is_floating = true;
    pane.foreground_cmdline = Some("codex resume session".to_owned());

    let frame = assemble_frame(vec![pane], 7, "rimz-test");
    assert!(frame.tabs[0].panes[0].is_floating);
    assert_eq!(
        frame.tabs[0].panes[0].current.foreground_cmdline.as_deref(),
        Some("codex resume session")
    );

    let projected = frame.to_pane_refs();
    assert_eq!(projected.len(), 1);
    assert!(projected[0].is_floating);
    assert_eq!(
        projected[0].foreground_cmdline.as_deref(),
        Some("codex resume session")
    );
}

#[test]
fn hosted_pid_round_trips_and_defaults_when_absent() {
    let pane = pane("terminal_1", "tab_0", Some("zsh"), true);
    let mut frame = assemble_frame(vec![pane], 7, "rimz-test");
    frame.tabs[0].panes[0].current.hosted_agent_pid = Some(12);
    let read: PaneFrame = serde_json::from_str(&serde_json::to_string(&frame).unwrap()).unwrap();
    assert_eq!(read.tabs[0].panes[0].current.hosted_agent_pid, Some(12));

    frame.tabs[0].panes[0].current.hosted_agent_pid = None;
    let older = serde_json::to_string(&frame).unwrap();
    assert!(!older.contains("hosted_agent_pid"));
    let read: PaneFrame = serde_json::from_str(&older).unwrap();
    assert_eq!(read.tabs[0].panes[0].current.hosted_agent_pid, None);
}

#[test]
fn launch_title_survives_frame_serialization_without_history_repair() {
    let mut pane = pane("terminal_1", "tab_0", Some("zsh"), true);
    pane.title = Some("opus".to_owned());
    let frame = assemble_frame(vec![pane], 7, "rimz-test");
    let mut json = serde_json::to_value(&frame).expect("serialize frame");
    let decoded: PaneFrame = serde_json::from_value(json.clone()).expect("decode frame");
    assert_eq!(decoded.to_pane_refs()[0].title.as_deref(), Some("opus"));

    json["tabs"][0]["panes"][0]
        .as_object_mut()
        .expect("pane object")
        .remove("title");
    let mut legacy: PaneFrame = serde_json::from_value(json).expect("legacy frame");
    legacy.rotate_against_prior(&frame);
    assert_eq!(legacy.to_pane_refs()[0].title, None);
}

#[test]
fn kiro_resume_id_is_stamped_from_direct_mux_command() {
    let session = "sess_11111111-1111-4111-8111-111111111111";
    for command in [
        format!("kiro-cli chat --v3 --resume-id {session}"),
        format!("kiro-cli-chat --resume-id={session}"),
    ] {
        let frame = assemble_frame(
            vec![pane("terminal_1", "tab_0", Some(&command), true)],
            7,
            "rimz-test",
        );
        assert_eq!(
            frame.tabs[0].panes[0].current.resumed_session_id.as_deref(),
            Some(session),
            "{command}"
        );
    }
}

#[test]
fn client_view_sets_session_focus_register() {
    let viewed = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let (frame, diagnostics) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), true),
            pane("terminal_2", "tab_1", Some("codex"), false),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: std::slice::from_ref(&viewed),
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });

    assert!(diagnostics.is_empty());
    assert_eq!(frame.focused_pane, Some(viewed));
    assert_eq!(frame.focus_origin, FocusOrigin::ClientView);
    assert!(frame.client_view_fresh);
}

#[test]
fn session_focus_wins_when_live() {
    let authoritative = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let stale_client = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let prior = PaneFrame {
        focused_pane: Some(stale_client.clone()),
        ..assemble_frame(
            vec![
                pane("terminal_1", "tab_0", Some("zsh"), false),
                pane("terminal_2", "tab_1", Some("codex"), false),
            ],
            6,
            "rimz-test",
        )
    };

    let (frame, diagnostics) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), true),
            pane("terminal_2", "tab_1", Some("codex"), false),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: Some(authoritative.clone()),
        client_viewed: std::slice::from_ref(&stale_client),
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: Some(&prior),
    });

    assert!(diagnostics.is_empty());
    assert_eq!(frame.focused_pane, Some(authoritative));
    assert_eq!(frame.focus_origin, FocusOrigin::SessionFocus);
}

fn focus_prior() -> PaneFrame {
    PaneFrame {
        focused_pane: Some(PaneId::from_parts(MuxName::Zellij, "terminal_1")),
        ..assemble_frame(
            vec![
                pane("terminal_1", "tab_0", Some("zsh"), false),
                pane("terminal_2", "tab_1", Some("zsh"), false),
            ],
            6,
            "rimz-test",
        )
    }
}

fn focus_after(
    prior: &PaneFrame,
    panes: &[&str],
    viewed: Option<&str>,
    client_view_fresh: bool,
    client_sample_withheld: bool,
) -> PaneFrame {
    let viewed = viewed.map(|raw| PaneId::from_parts(MuxName::Zellij, raw));
    assemble_frame_from_inputs(FrameInputs {
        panes: panes
            .iter()
            .map(|raw| pane(raw, "tab_0", Some("zsh"), false))
            .collect(),
        views: Vec::new(),
        positions: Vec::new(),
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: viewed.as_slice(),
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh,
        client_sample_withheld,
        prior: Some(prior),
    })
    .0
}

#[test]
fn withheld_sample_admits_a_new_pane() {
    let frame = focus_after(
        &focus_prior(),
        &["terminal_1", "terminal_2", "terminal_3"],
        Some("terminal_3"),
        true,
        true,
    );
    assert_eq!(
        frame.focused_pane,
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_3"))
    );
    assert_eq!(frame.focus_origin, FocusOrigin::ClientView);
}

#[test]
fn withheld_sample_keeps_prior_instead_of_a_preexisting_pane() {
    let prior = focus_after(
        &focus_prior(),
        &["terminal_1", "terminal_2", "terminal_3"],
        Some("terminal_3"),
        true,
        false,
    );
    let frame = focus_after(
        &prior,
        &["terminal_1", "terminal_2", "terminal_3"],
        Some("terminal_1"),
        true,
        true,
    );
    assert_eq!(frame.focused_pane, prior.focused_pane);
    assert_eq!(frame.focus_origin, FocusOrigin::Prior);
    assert!(frame.client_sample_withheld);
}

#[test]
fn withheld_sample_keeps_prior_when_the_roster_grows() {
    let prior = focus_prior();
    let frame = focus_after(
        &prior,
        &["terminal_1", "terminal_2", "terminal_3"],
        Some("terminal_1"),
        true,
        true,
    );
    assert_eq!(frame.focused_pane, prior.focused_pane);
    assert_eq!(frame.focus_origin, FocusOrigin::Prior);
}

#[test]
fn withheld_sample_admits_a_preexisting_pane_when_prior_closed() {
    let frame = focus_after(
        &focus_prior(),
        &["terminal_2"],
        Some("terminal_2"),
        true,
        true,
    );
    assert_eq!(
        frame.focused_pane,
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_2"))
    );
    assert_eq!(frame.focus_origin, FocusOrigin::ClientView);
}

#[test]
fn settled_sample_admits_a_preexisting_pane() {
    let frame = focus_after(
        &focus_prior(),
        &["terminal_1", "terminal_2", "terminal_3"],
        Some("terminal_2"),
        true,
        false,
    );
    assert_eq!(
        frame.focused_pane,
        Some(PaneId::from_parts(MuxName::Zellij, "terminal_2"))
    );
    assert_eq!(frame.focus_origin, FocusOrigin::ClientView);
}

#[test]
fn withheld_empty_sample_keeps_live_prior() {
    let prior = focus_prior();
    let frame = focus_after(
        &prior,
        &["terminal_1", "terminal_2", "terminal_3"],
        None,
        true,
        true,
    );
    assert_eq!(frame.focused_pane, prior.focused_pane);
    assert_eq!(frame.focus_origin, FocusOrigin::Prior);
}

#[test]
fn withheld_unavailable_sample_keeps_live_prior_across_roster_change() {
    let prior = focus_prior();
    let frame = focus_after(
        &prior,
        &["terminal_1", "terminal_2", "terminal_3"],
        None,
        false,
        true,
    );
    assert_eq!(frame.focused_pane, prior.focused_pane);
    assert_eq!(frame.focus_origin, FocusOrigin::Prior);
}

#[test]
fn dead_session_focus_and_fresh_empty_clients_clear() {
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![pane("terminal_1", "tab_0", Some("zsh"), true)],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: Some(PaneId::from_parts(MuxName::Zellij, "terminal_9")),
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });

    assert_eq!(frame.focused_pane, None);
    assert_eq!(frame.focus_origin, FocusOrigin::None);
}

#[test]
fn distinct_client_views_abstain_and_one_fresh_view_wins() {
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let second = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let prior = PaneFrame {
        focused_pane: Some(second.clone()),
        ..assemble_frame(
            vec![
                pane("terminal_1", "tab_0", Some("zsh"), false),
                pane("terminal_2", "tab_1", Some("codex"), false),
            ],
            6,
            "rimz-test",
        )
    };

    let (sticky, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), false),
            pane("terminal_2", "tab_1", Some("codex"), false),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[first.clone(), second.clone()],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: Some(&prior),
    });
    assert_eq!(sticky.focused_pane, None);

    let (freshest, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), false),
            pane("terminal_2", "tab_1", Some("codex"), false),
        ],
        produced_at_ms: 8,
        observed_at_ms: 8,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: std::slice::from_ref(&first),
        client_views: &[],
        client_view_at_ms: 8,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: Some(&prior),
    });
    assert_eq!(freshest.focused_pane, Some(first));
}

#[test]
fn full_client_map_requires_every_client_to_agree_on_one_terminal() {
    let terminal = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let plugin = PaneId::from_parts(MuxName::Zellij, "plugin_2");
    let panes = vec![
        pane("terminal_1", "tab_0", Some("zsh"), false),
        PaneRef {
            pane_id: plugin.clone(),
            ..pane("terminal_2", "tab_0", Some("compact-bar"), false)
        },
    ];
    let agree = [
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: terminal.clone(),
        },
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: terminal.clone(),
        },
    ];
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: panes.clone(),
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: std::slice::from_ref(&terminal),
        client_views: &agree,
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });
    assert_eq!(frame.focused_pane, Some(terminal.clone()));

    let distinct = [
        agree[0].clone(),
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(2),
            pane_id: plugin,
        },
    ];
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes,
        produced_at_ms: 8,
        observed_at_ms: 8,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: std::slice::from_ref(&terminal),
        client_views: &distinct,
        client_view_at_ms: 8,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });
    assert_eq!(frame.focused_pane, None);
}

#[test]
fn tmux_client_map_resolves_one_live_pane_and_abstains_on_distinct_views() {
    let first = PaneId::from_parts(MuxName::Tmux, "%1");
    let second = PaneId::from_parts(MuxName::Tmux, "%2");
    let tmux_pane = |pane_id: &PaneId, view: &str| PaneRef {
        pane_id: pane_id.clone(),
        view_kind: Some(ViewKind::Window),
        ..pane(pane_id.raw(), view, Some("zsh"), false)
    };
    let panes = vec![tmux_pane(&first, "@1"), tmux_pane(&second, "@2")];
    let first_view = crate::pane::ClientPaneView {
        client_id: crate::ids::MuxClientId::Tmux("client-a".to_owned()),
        pane_id: first.clone(),
    };
    let (single, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: panes.clone(),
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: std::slice::from_ref(&first),
        client_views: std::slice::from_ref(&first_view),
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });
    assert_eq!(single.focused_pane, Some(first.clone()));

    let distinct_views = [
        first_view,
        crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Tmux("client-b".to_owned()),
            pane_id: second.clone(),
        },
    ];
    let (distinct, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes,
        produced_at_ms: 8,
        observed_at_ms: 8,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[first, second],
        client_views: &distinct_views,
        client_view_at_ms: 8,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });
    assert_eq!(distinct.focused_pane, None);
}

#[test]
fn multiple_client_views_ignore_prior_missing_from_live_frame() {
    let first = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let second = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let stale = PaneId::from_parts(MuxName::Zellij, "terminal_3");
    let prior = PaneFrame {
        focused_pane: Some(stale.clone()),
        ..assemble_frame(
            vec![
                pane("terminal_1", "tab_0", Some("zsh"), false),
                pane("terminal_2", "tab_1", Some("codex"), false),
                pane("terminal_3", "tab_2", Some("vim"), false),
            ],
            6,
            "rimz-test",
        )
    };

    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), false),
            pane("terminal_2", "tab_1", Some("codex"), false),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[first.clone(), second, stale],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: Some(&prior),
    });

    assert_eq!(frame.focused_pane, None);
}

#[test]
fn summarized_client_view_ignores_dead_panes_when_one_live_pane_remains() {
    let live = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let dead = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![pane("terminal_1", "tab_0", Some("zsh"), false)],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[dead, live.clone()],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });

    assert_eq!(frame.focused_pane, Some(live));
}

#[test]
fn unavailable_client_sample_holds_live_prior_without_raw_fallback() {
    let prior_focus = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let prior = PaneFrame {
        focused_pane: Some(prior_focus.clone()),
        ..assemble_frame(
            vec![
                pane("terminal_1", "tab_0", Some("zsh"), false),
                pane("terminal_2", "tab_0", Some("codex"), false),
            ],
            6,
            "rimz-test",
        )
    };
    let (carried, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), true),
            pane("terminal_2", "tab_0", Some("codex"), false),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: Some(&prior),
    });
    assert_eq!(carried.focused_pane, Some(prior_focus));
    assert_eq!(carried.focus_origin, FocusOrigin::Prior);
    assert!(!carried.client_view_fresh);

    let (raw, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), false),
            pane("terminal_2", "tab_0", Some("codex"), true),
        ],
        produced_at_ms: 8,
        observed_at_ms: 8,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 8,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: None,
    });
    assert_eq!(raw.focused_pane, None);
}

#[test]
fn unavailable_client_sample_clears_prior_when_the_roster_changes() {
    let prior = PaneFrame {
        focused_pane: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
        ..assemble_frame(
            vec![
                pane("terminal_1", "tab_0", Some("zsh"), false),
                pane("terminal_2", "tab_0", Some("codex"), false),
            ],
            6,
            "rimz-test",
        )
    };
    for panes in [
        vec![
            pane("terminal_1", "tab_0", Some("zsh"), false),
            pane("terminal_2", "tab_0", Some("codex"), false),
            pane("terminal_3", "tab_1", Some("zsh"), false),
        ],
        vec![pane("terminal_2", "tab_0", Some("codex"), false)],
    ] {
        let (frame, _) = assemble_frame_from_inputs(FrameInputs {
            panes,
            views: Vec::new(),
            positions: Vec::new(),
            produced_at_ms: 7,
            observed_at_ms: 7,
            session_name: "rimz-test".to_owned(),
            session_focus: None,
            client_viewed: &[],
            client_views: &[],
            client_view_at_ms: 7,
            client_view_fresh: false,
            client_sample_withheld: false,
            prior: Some(&prior),
        });
        assert_eq!(
            frame.focused_pane, None,
            "a live prior must not survive a changed roster"
        );
        assert_eq!(frame.focus_origin, FocusOrigin::None);
    }
}

#[test]
fn detached_ambiguous_raw_marks_clear_without_live_prior() {
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), true),
            pane("terminal_2", "tab_0", Some("codex"), true),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: None,
    });

    assert_eq!(frame.focused_pane, None);
}

#[test]
fn sidebar_pane_can_be_the_session_focus_register() {
    let own = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let (frame, _) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("rimz sidebar serve"), false),
            pane("terminal_2", "tab_0", Some("zsh"), false),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: std::slice::from_ref(&own),
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: true,
        client_sample_withheld: false,
        prior: None,
    });

    assert_eq!(frame.focused_pane, Some(own));
}

#[test]
fn duplicate_pane_ids_keep_first_and_report_diagnostic() {
    let (frame, diagnostics) = assemble_frame_from_inputs(FrameInputs {
        views: Vec::new(),
        positions: Vec::new(),
        panes: vec![
            pane("terminal_1", "tab_0", Some("zsh"), false),
            pane("terminal_1", "tab_0", Some("cargo build"), true),
        ],
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: 7,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: None,
    });

    assert_eq!(frame.pane_states().count(), 1);
    assert_eq!(
        frame.tabs[0].panes[0].current.command.as_deref(),
        Some("zsh")
    );
    assert!(matches!(
        diagnostics.as_slice(),
        [DiagEvent::DuplicatePaneId { pane_id }] if pane_id.raw() == "terminal_1"
    ));
}

#[test]
fn spawn_handoff_rotation_matches_wrapper_identity() {
    let old_start: Timestamp = "2026-06-05T12:00:00Z".parse().unwrap();
    let wrapper = "/home/me/.cargo/bin/rimz agents exec codex --worktree-path /repo/main";
    for (name, command, spawn_command, expected_start, expected_previous) in [
        ("spawn wrapper changed", "zsh", "zsh", None, Some("codex")),
        (
            "same spawn wrapper",
            "/usr/bin/codex",
            wrapper,
            Some(old_start),
            None,
        ),
    ] {
        let mut prior = assemble_frame(
            vec![PaneRef {
                command: Some("codex".to_owned()),
                spawn_command: Some(wrapper.to_owned()),
                ..pane("terminal_1", "tab_0", Some("codex"), false)
            }],
            1,
            "rimz-test",
        );
        prior.tabs[0].panes[0].current.started_at = Some(old_start);
        let mut fresh = assemble_frame(
            vec![PaneRef {
                command: Some(command.to_owned()),
                spawn_command: Some(spawn_command.to_owned()),
                ..pane("terminal_1", "tab_0", Some(command), false)
            }],
            2,
            "rimz-test",
        );

        fresh.rotate_against_prior(&prior);

        let state = &fresh.tabs[0].panes[0];
        assert_eq!(state.current.command.as_deref(), Some(command), "{name}");
        assert_eq!(state.current.started_at, expected_start, "{name}");
        assert_eq!(
            state
                .previous
                .as_ref()
                .and_then(|previous| previous.command.as_deref()),
            expected_previous,
            "{name}"
        );
    }
}

#[test]
fn unchanged_command_repairs_raced_nulls_and_keeps_previous() {
    let mut prior = assemble_frame(
        vec![pane("terminal_1", "tab_0", Some("claude"), false)],
        1,
        "rimz-test",
    );
    prior.tabs[0].panes[0].current.pid = Some(42);
    prior.tabs[0].panes[0].current.foreground_cmdline = Some("claude --resume session".to_owned());
    prior.tabs[0].panes[0].current.spawn_command = Some("rimz agents exec claude".to_owned());
    prior.tabs[0].panes[0].previous = Some(PaneProcess {
        pid: Some(41),
        command: Some("zsh".to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some("/repo/main".to_owned()),
        started_at: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        hosted_agent_pid: None,
        resumed_session_id: None,
        elevated_agent: None,
    });
    let mut fresh = assemble_frame(
        vec![PaneRef {
            command: None,
            cwd: None,
            pane_pid: None,
            ..pane("terminal_1", "tab_0", None, false)
        }],
        2,
        "rimz-test",
    );

    fresh.rotate_against_prior(&prior);

    let state = &fresh.tabs[0].panes[0];
    assert_eq!(state.current.command.as_deref(), Some("claude"));
    assert_eq!(
        state.current.foreground_cmdline.as_deref(),
        Some("claude --resume session")
    );
    assert_eq!(
        state.current.spawn_command.as_deref(),
        Some("rimz agents exec claude")
    );
    assert_eq!(state.current.cwd.as_deref(), Some("/repo/main"));
    // The pid is never rotation-carried: only the metrics layer restores
    // it, behind its starttime pid-reuse guard.
    assert_eq!(state.current.pid, None);
    assert_eq!(
        state
            .previous
            .as_ref()
            .and_then(|previous| previous.command.as_deref()),
        Some("zsh")
    );
}

#[test]
fn null_fresh_command_backfill_matrix_matches_process_identity() {
    let start: Timestamp = "2026-06-05T12:00:00Z".parse().unwrap();
    for (name, prior_command, prior_pid, fresh_pid, expected_command) in [
        (
            "active command without fresh pid",
            "git push",
            None,
            None,
            None,
        ),
        (
            "active command with same pid",
            "cargo build",
            Some(42),
            Some(42),
            Some("cargo build"),
        ),
        ("idle command", "zsh", None, None, Some("zsh")),
    ] {
        let mut prior = assemble_frame(
            vec![pane("terminal_1", "tab_0", Some(prior_command), false)],
            1,
            "rimz-test",
        );
        prior.tabs[0].panes[0].current.pid = prior_pid;
        prior.tabs[0].panes[0].current.spawn_command = Some("zsh".to_owned());
        prior.tabs[0].panes[0].current.started_at = Some(start);
        let mut fresh = assemble_frame(
            vec![PaneRef {
                cwd: None,
                pane_pid: fresh_pid,
                ..pane("terminal_1", "tab_0", None, false)
            }],
            2,
            "rimz-test",
        );

        fresh.rotate_against_prior(&prior);

        let state = &fresh.tabs[0].panes[0];
        assert_eq!(state.current.command.as_deref(), expected_command, "{name}");
        assert_eq!(
            state.current.spawn_command.as_deref(),
            Some("zsh"),
            "{name}"
        );
        assert_eq!(state.current.cwd.as_deref(), Some("/repo/main"), "{name}");
        assert_eq!(state.current.started_at, Some(start), "{name}");
    }
}

#[test]
fn pid_change_rejects_prior_tenant_stamp_even_with_same_command() {
    let old_start: Timestamp = "2026-06-05T12:00:00Z".parse().unwrap();
    let mut prior = assemble_frame(
        vec![pane("terminal_1", "tab_0", Some("codex"), false)],
        1,
        "rimz-test",
    );
    prior.tabs[0].panes[0].current.pid = Some(100);
    prior.tabs[0].panes[0].current.started_at = Some(old_start);
    let mut fresh = assemble_frame(
        vec![pane("terminal_1", "tab_0", Some("codex"), false)],
        2,
        "rimz-test",
    );
    fresh.tabs[0].panes[0].current.pid = Some(200);

    fresh.rotate_against_prior(&prior);

    let state = &fresh.tabs[0].panes[0];
    assert_eq!(state.current.pid, Some(200));
    assert_eq!(state.current.started_at, None);
    assert_eq!(
        state.previous.as_ref().and_then(|previous| previous.pid),
        Some(100)
    );
}

#[test]
fn own_view_derives_from_the_own_tab() {
    let own = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let sibling = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    let frame = assemble_frame(
        vec![
            pane("terminal_1", "tab_0", Some("rimz-sidebar"), false),
            pane("terminal_2", "tab_0", Some("zsh"), true),
            pane("terminal_3", "tab_1", Some("cargo build"), true),
        ],
        1,
        "rimz-test",
    );

    // The pane in `tab_1` is not a sibling: the own view counts and names only
    // the panes sharing the own tab.
    let view = SidebarOwnView::from_frame(&own, &frame).expect("own pane is present");

    assert_eq!(view.sibling_count, 1);
    assert_eq!(
        view.working_pane_ids,
        vec![sibling],
        "the working set names only this tab's siblings"
    );
}

fn own_view(own: &str, panes: Vec<PaneRef>) -> Option<SidebarOwnView> {
    let own = PaneId::from_parts(MuxName::Zellij, own);
    SidebarOwnView::from_frame(&own, &assemble_frame(panes, 1, "rimz-test"))
}

#[test]
fn own_view_edge_cases_are_explicit() {
    let view = own_view(
        "terminal_1",
        vec![
            pane("terminal_1", "tab_0", Some("zsh"), true),
            pane("terminal_2", "tab_0", Some("zsh"), false),
        ],
    )
    .expect("own pane is present");

    assert_eq!(
        view.working_pane_ids,
        vec![PaneId::from_parts(MuxName::Zellij, "terminal_2")]
    );

    // A view the caller cannot find itself in is unknowable — never close.
    let panes = vec![pane("terminal_1", "tab_0", Some("zsh"), true)];
    assert!(own_view("terminal_404", panes).is_none());

    let unfocused_view = own_view(
        "terminal_52",
        vec![
            pane("terminal_52", "tab_11", Some("zsh"), false),
            pane("terminal_53", "tab_11", Some("zsh"), true),
        ],
    )
    .expect("own pane is present");

    assert_eq!(
        unfocused_view.working_pane_ids,
        vec![PaneId::from_parts(MuxName::Zellij, "terminal_53")]
    );
}

/// A pane fixture with a view name, so a test can build the `rimzd` daemon
/// view the tmux window-name fallback recognises.
fn pane_named(raw: &str, view: &str, command: &str, view_name: &str) -> PaneRef {
    PaneRef {
        view_name: Some(view_name.to_owned()),
        ..pane(raw, view, Some(command), false)
    }
}

#[test]
fn own_view_daemon_detection_matches_host_panes() {
    // No view_name on these fixtures: the daemon view is recognised by the
    // host command markers alone, covering builds that omit tab names.
    let zellij = own_view(
        "terminal_0",
        vec![
            pane("terminal_0", "tab_0", Some("rimz-sidebar"), false),
            pane(
                "terminal_1",
                "tab_0",
                Some("claude remote-control --spawn worktree"),
                false,
            ),
            pane(
                "terminal_2",
                "tab_0",
                Some("rimz codex app-server serve"),
                false,
            ),
        ],
    )
    .expect("own pane present");
    assert!(zellij.own_view_is_daemon);

    // tmux: both managed background views (`dashboard` and `rimzd`) are
    // recognised by the window-name fallback even when their commands carry no
    // host marker.
    for view_name in [
        crate::pane::DASHBOARD_VIEW_NAME,
        crate::pane::DAEMONS_VIEW_NAME,
    ] {
        let tmux = own_view(
            "terminal_0",
            vec![
                pane_named("terminal_0", view_name, "rimz-sidebar", view_name),
                pane_named("terminal_1", view_name, "claude", view_name),
            ],
        )
        .expect("own pane present");
        assert!(tmux.own_view_is_daemon, "{view_name}");
    }

    let working = own_view(
        "terminal_0",
        vec![
            pane("terminal_0", "tab_1", Some("rimz-sidebar"), false),
            pane("terminal_1", "tab_1", Some("zsh"), false),
        ],
    )
    .expect("own pane present");
    assert!(!working.own_view_is_daemon);

    let loop_run = own_view(
        "terminal_0",
        vec![
            pane_named("terminal_0", "tab_2", "rimz-sidebar", "loop rimzd"),
            pane_named("terminal_1", "tab_2", "claude", "loop rimzd"),
        ],
    )
    .expect("run tab has its own sidebar");
    assert!(!loop_run.own_view_is_daemon);
    assert_eq!(
        loop_run.working_pane_ids,
        vec![PaneId::from_parts(MuxName::Zellij, "terminal_1")]
    );
}

fn work_frame(
    prior: Option<&PaneFrame>,
    panes: &[(&str, &str, &str)],
    focused: Option<&str>,
    client_view_fresh: bool,
    client_sample_withheld: bool,
) -> PaneFrame {
    work_frame_at(
        prior,
        panes,
        focused,
        client_view_fresh,
        client_sample_withheld,
        7,
    )
}

fn work_frame_at(
    prior: Option<&PaneFrame>,
    panes: &[(&str, &str, &str)],
    focused: Option<&str>,
    client_view_fresh: bool,
    client_sample_withheld: bool,
    client_view_at_ms: u64,
) -> PaneFrame {
    let client_views: Vec<_> = focused
        .map(|raw| crate::pane::ClientPaneView {
            client_id: crate::ids::MuxClientId::Zellij(1),
            pane_id: PaneId::from_parts(MuxName::Zellij, raw),
        })
        .into_iter()
        .collect();
    assemble_frame_from_inputs(FrameInputs {
        panes: panes
            .iter()
            .map(|(raw, view, command)| pane(raw, view, Some(command), false))
            .collect(),
        views: Vec::new(),
        positions: Vec::new(),
        produced_at_ms: 7,
        observed_at_ms: 7,
        session_name: "rimz-test".to_owned(),
        session_focus: None,
        client_viewed: &[],
        client_views: &client_views,
        client_view_at_ms,
        client_view_fresh,
        client_sample_withheld,
        prior,
    })
    .0
}

fn work_panes(frame: &PaneFrame) -> Vec<(&str, Option<&str>)> {
    frame
        .tabs
        .iter()
        .map(|tab| {
            (
                tab.view_id.as_str(),
                tab.work_pane.as_ref().map(PaneId::raw),
            )
        })
        .collect()
}

#[test]
fn work_pane_follows_fresh_focus_and_carries_by_pane_id() {
    let room = [
        ("terminal_0", "tab_0", "rimz-sidebar"),
        ("terminal_1", "tab_0", "zsh"),
        ("terminal_2", "tab_0", "zsh"),
    ];
    let focused = work_frame(None, &room, Some("terminal_2"), true, false);
    assert_eq!(
        work_panes(&focused),
        [("tab_0", Some("terminal_2"))],
        "fresh focus sets it"
    );

    let on_sidebar = work_frame(Some(&focused), &room, Some("terminal_0"), true, false);
    assert_eq!(
        work_panes(&on_sidebar),
        [("tab_0", Some("terminal_2"))],
        "focus on the sidebar holds it"
    );

    let renumbered = room.map(|(raw, _, command)| (raw, "tab_1", command));
    let moved = work_frame(Some(&on_sidebar), &renumbered, None, false, false);
    assert_eq!(
        work_panes(&moved),
        [("tab_1", Some("terminal_2"))],
        "the tab's view id changed and the pane carried with it"
    );

    let closed = work_frame(Some(&moved), &renumbered[..2], None, false, false);
    assert_eq!(work_panes(&closed), [("tab_1", None)], "the pane closed");

    let mut turned = renumbered;
    turned[2].2 = "rimz-sidebar";
    let turned = work_frame(Some(&moved), &turned, None, false, false);
    assert_eq!(
        work_panes(&turned),
        [("tab_1", None)],
        "the pane turned sidebar"
    );
}

#[test]
fn withheld_or_stale_samples_leave_the_work_pane() {
    let room = [
        ("terminal_0", "tab_0", "rimz-sidebar"),
        ("terminal_1", "tab_0", "zsh"),
        ("terminal_2", "tab_0", "zsh"),
    ];
    let prior = work_frame(None, &room, Some("terminal_1"), true, false);
    for (fresh, withheld) in [(true, true), (false, false)] {
        let frame = work_frame(Some(&prior), &room, Some("terminal_2"), fresh, withheld);
        assert_eq!(
            work_panes(&frame),
            [("tab_0", Some("terminal_1"))],
            "fresh {fresh}, withheld {withheld}"
        );
    }

    // A native split withholds the plugin's clients; the host's own sample still
    // names the new pane, and the focus ladder admits it, so it is remembered too.
    let split = [room[0], room[1], room[2], ("terminal_3", "tab_0", "zsh")];
    let frame = work_frame(Some(&prior), &split, Some("terminal_3"), true, true);
    assert_eq!(frame.focus_origin, FocusOrigin::ClientView);
    assert_eq!(work_panes(&frame), [("tab_0", Some("terminal_3"))]);
}

#[test]
fn work_pane_round_trips_and_older_frames_read_none() {
    let room = [
        ("terminal_0", "tab_0", "rimz-sidebar"),
        ("terminal_1", "tab_0", "zsh"),
    ];
    let frame = work_frame(None, &room, Some("terminal_1"), true, false);
    let json = serde_json::to_value(&frame.tabs[0]).unwrap();
    assert_eq!(json["work_pane"], serde_json::json!("zellij:terminal_1"));
    let mut legacy = json.clone();
    legacy.as_object_mut().unwrap().remove("work_pane");
    let legacy: TabFrame = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.work_pane, None);
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("work_pane")
            .is_none()
    );
}

#[test]
fn remembering_skips_sidebars_unknown_panes_and_older_observations() {
    let room = [
        ("terminal_0", "tab_0", "rimz-sidebar"),
        ("terminal_1", "tab_0", "zsh"),
        ("terminal_2", "tab_0", "zsh"),
    ];
    let mut frame = work_frame(None, &room, Some("terminal_1"), true, false);
    let id = |raw| PaneId::from_parts(MuxName::Zellij, raw);
    assert!(!frame.remember_work_pane(&id("terminal_0"), 9), "a sidebar");
    assert!(
        !frame.remember_work_pane(&id("terminal_9"), 9),
        "no tab holds it"
    );
    assert!(
        !frame.remember_work_pane(&id("terminal_2"), 6),
        "older than the pull"
    );
    assert_eq!(work_panes(&frame), [("tab_0", Some("terminal_1"))]);
    assert!(
        frame.remember_work_pane(&id("terminal_2"), 7),
        "a tie goes to the later report"
    );
    assert_eq!(work_panes(&frame), [("tab_0", Some("terminal_2"))]);
}

#[test]
fn a_client_view_sampled_after_the_listing_outranks_an_event_sent_between() {
    let room = [
        ("terminal_0", "tab_0", "rimz-sidebar"),
        ("terminal_1", "tab_0", "zsh"),
        ("terminal_2", "tab_0", "zsh"),
    ];
    // The listing is observed at 7 and the client sampled at 9.
    let mut frame = work_frame_at(None, &room, Some("terminal_2"), true, false, 9);
    let sent_between = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    assert!(!frame.remember_work_pane(&sent_between, 8));
    assert_eq!(work_panes(&frame), [("tab_0", Some("terminal_2"))]);
}

#[test]
fn a_moved_in_pane_yields_to_the_tabs_own_then_the_newer_memory() {
    let id = |raw| PaneId::from_parts(MuxName::Zellij, raw);
    let room = [
        ("terminal_0", "tab_0", "rimz-sidebar"),
        ("terminal_1", "tab_0", "zsh"),
        ("terminal_2", "tab_1", "zsh"),
    ];
    for (first_at_ms, into, expected) in [(9, "tab_1", "terminal_2"), (3, "tab_9", "terminal_2")] {
        let mut prior = work_frame(None, &room, None, false, false);
        for (tab, (raw, at_ms)) in prior
            .tabs
            .iter_mut()
            .zip([("terminal_1", first_at_ms), ("terminal_2", 5)])
        {
            tab.work_pane = Some(id(raw));
            tab.work_pane_at_ms = at_ms;
        }
        let joined = [
            ("terminal_0", "tab_0", "rimz-sidebar"),
            ("terminal_1", into, "zsh"),
            ("terminal_2", into, "zsh"),
        ];
        let frame = work_frame(Some(&prior), &joined, None, false, false);
        let tab = frame
            .tabs
            .iter()
            .find(|tab| tab.view_id.as_str() == into)
            .unwrap();
        assert_eq!(
            tab.work_pane.as_ref().map(PaneId::raw),
            Some(expected),
            "joined into {into}, the first prior tab's pane seen at {first_at_ms}"
        );
    }
}
