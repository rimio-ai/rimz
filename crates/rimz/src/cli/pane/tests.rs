#[test]
fn capture_lines_rejects_zero_and_accepts_positive_bounds() {
    use clap::Parser;
    let err =
        crate::cli::Cli::try_parse_from(["rimz", "pane", "capture", "tmux:%1", "--lines", "0"])
            .expect_err("zero is not a useful capture bound");
    assert_eq!(err.exit_code(), 2);
    for n in ["1", "500", "65535"] {
        assert!(
            crate::cli::Cli::try_parse_from(["rimz", "pane", "capture", "tmux:%1", "--lines", n,])
                .is_ok()
        );
    }
}

use super::*;
use clap::Parser;
use jiff::Timestamp;
use rimz::agents::AgentStatus;
use rimz::ids::{AgentSessionId, MuxName};
use rimz::store::snapshot::SidebarSnapshot;

#[derive(Debug, Parser)]
struct Harness {
    #[command(flatten)]
    args: PaneArgs,
}

#[test]
fn pane_help_orders_the_user_actions() {
    let help = crate::cli::Cli::try_parse_from(["rimz", "pane", "--help"])
        .unwrap_err()
        .to_string();
    let mut previous = 0;
    for verb in [
        "list",
        "capture",
        "send",
        "focus",
        "zoom",
        "split",
        "detach",
        "bandwidth",
    ] {
        let position = help.find(&format!("  {verb} ")).expect("verb in help");
        assert!(position > previous, "{help}");
        previous = position;
    }
    assert!(
        help.contains("rimz message") && help.contains("rimz transcript"),
        "{help}"
    );
}

#[test]
fn focus_hides_but_accepts_the_process_guard() {
    let help = Harness::try_parse_from(["rimz", "focus", "--help"])
        .unwrap_err()
        .to_string();
    assert!(!help.contains("pane-process-start"), "{help}");
    assert!(
        Harness::try_parse_from(["rimz", "focus", "tmux:%7", "--pane-process-start", "123"])
            .is_ok()
    );
}

#[test]
fn send_help_explains_order_and_keys() {
    let help = Harness::try_parse_from(["rimz", "send", "--help"])
        .unwrap_err()
        .to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains("Sends in a fixed order: TEXT, then each --key, then Enter."),
        "{help}"
    );
    assert!(
        help.contains("rimz message") && help.contains("rimz answer"),
        "{help}"
    );
    for key in "enter escape tab shift-tab backspace up down left right ctrl-c ctrl-d ctrl-u space delete home end page-up page-down ctrl-a ctrl-e ctrl-l alt-m ctrl-x ctrl-s alt-enter".split_whitespace() {
        assert!(help.contains(key), "{key}: {help}");
    }
    for key in NamedKey::NAMES {
        assert!(help.contains(key), "{key}: {help}");
    }
}

#[test]
fn bare_tmux_id_uses_the_selected_backend() {
    for mux in ["tmux", "zellij"] {
        let globals = crate::cli::Cli::try_parse_from(["rimz", "--mux", mux])
            .unwrap()
            .global;
        let resolved = resolve_pane_target("%7", &globals);
        if mux == "tmux" {
            let Ok(ResolvedPaneTarget::Pane { pane, .. }) = resolved else {
                panic!("bare tmux id resolves to a pane");
            };
            assert_eq!(pane, PaneId::from_parts(MuxName::Tmux, "%7"));
        } else {
            assert!(
                resolved
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("invalid pane target")
            );
        }
    }
}

#[test]
fn channel_target_explains_how_to_choose_a_pane() {
    let error = classify_pane_target("#lane").unwrap_err().to_string();
    assert!(error.contains("channel holds several panes"), "{error}");
    assert!(
        error.contains("rimz pane list") && error.contains("@handle#channel"),
        "{error}"
    );
}

#[test]
fn send_refuses_unescaped_hyphen_text_and_accepts_double_dash_escape() {
    for value in ["--dry-run first", "-x"] {
        for argv in [
            ["rimz", "send", "@coder", "--enter", value],
            ["rimz", "send", "@coder", value, "--enter"],
        ] {
            let err = Harness::try_parse_from(argv).expect_err("hyphen text needs --");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
        }
    }
    for argv in [
        ["rimz", "send", "@coder", "--enter", "plain text"],
        ["rimz", "send", "@coder", "plain text", "--enter"],
    ] {
        let PaneSubcmd::Send {
            target,
            text,
            enter,
            ..
        } = Harness::try_parse_from(argv)
            .expect("parse send")
            .args
            .command
        else {
            panic!("send verb");
        };
        assert_eq!(target, "@coder");
        assert_eq!(text.as_deref(), Some("plain text"));
        assert!(enter);
    }
    for value in ["--dry-run first", "-x", "--enter", "-h", "--help"] {
        let PaneSubcmd::Send { text, enter, .. } =
            Harness::try_parse_from(["rimz", "send", "@coder", "--enter", "--", value])
                .unwrap()
                .args
                .command
        else {
            panic!("send verb");
        };
        assert_eq!(text.as_deref(), Some(value));
        assert!(enter);
    }
}

#[test]
fn classify_pane_target_accepts_ids_and_agent_addresses() {
    assert_eq!(
        classify_pane_target("zellij:terminal_3").expect("zellij pane id"),
        PaneTarget::Id(PaneId::from_parts(MuxName::Zellij, "terminal_3"))
    );
    assert_eq!(
        classify_pane_target("tmux:%1").expect("tmux pane id"),
        PaneTarget::Id(PaneId::from_parts(MuxName::Tmux, "%1"))
    );
    assert_eq!(
        classify_pane_target("@coder#lane").expect("agent address"),
        PaneTarget::Address("@coder#lane".to_owned())
    );
    assert_eq!(
        classify_pane_target("sidebar").expect("sidebar target"),
        PaneTarget::Sidebar
    );
}

#[test]
fn classify_pane_target_error_points_at_addresses_and_pane_list() {
    let err = classify_pane_target("garbage").expect_err("invalid target");
    let message = err.to_string();
    assert!(message.contains("agent address (`@coder`, `@coder#lane`)"));
    assert!(message.contains("`sidebar`"));
    assert!(message.contains("rimz pane list"));
}

fn pane(raw: &str, view: &str, name: &str, command: &str, cwd: &str) -> PaneRef {
    PaneRef {
        view_id: Some(view.to_owned()),
        view_name: Some(name.to_owned()),
        is_floating: false,
        command: Some(command.to_owned()),
        cwd: Some(cwd.to_owned()),
        ..PaneRef::from_id(PaneId::from_parts(MuxName::Zellij, raw))
    }
}

fn agent_on(pane_raw: &str, kind: &str, branch: &str) -> AgentState {
    let now = Timestamp::now();
    let mut agent = AgentState {
        kind_ordinal: Some(1),
        status: AgentStatus::Running,
        phase: rimz::agents::TurnPhase::Reasoning,
        pane: Some(PaneRef::from_id(PaneId::from_parts(
            MuxName::Zellij,
            pane_raw,
        ))),
        worktree_path: Some(format!("/repo/{branch}")),
        worktree_branch: Some(branch.to_owned()),
        ..rimz::testkit::agent_state(kind, "sess-1", now)
    };
    if branch == rimz::ids::LaneName::TRUNK {
        rimz::testkit::set_trunk(&mut agent);
    } else {
        rimz::testkit::set_own_lane(&mut agent);
    }
    agent
}

#[test]
fn group_by_tab_buckets_panes_in_first_seen_order() {
    let panes = vec![
        pane("terminal_1", "tab_0", "#auth", "claude", "/repo/auth"),
        pane("terminal_2", "tab_1", "shell", "zsh", "/repo"),
        pane("terminal_3", "tab_0", "#auth", "zsh", "/repo/auth"),
    ];
    let tabs = group_by_tab(&panes);
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0].label(), "#auth");
    assert_eq!(tabs[0].panes.len(), 2, "both auth panes land under one tab");
    assert_eq!(tabs[1].label(), "shell");
    assert_eq!(tabs[1].panes.len(), 1);
}

#[test]
fn pane_list_scope_and_all_parse() {
    use clap::Parser;
    for args in [
        vec!["rimz", "pane", "list", "#auth", "--all"],
        vec!["rimz", "pane", "list", "-w", "auth"],
    ] {
        assert!(crate::cli::Cli::try_parse_from(args).is_ok());
    }
    assert!(
        crate::cli::Cli::try_parse_from(["rimz", "pane", "list", "#auth", "-w", "auth"]).is_err()
    );
}

#[test]
fn pane_table_strips_and_numbers_repeated_headings() {
    let panes = vec![
        pane("terminal_1", "tab_0", "brainstormer ?", "zsh", "/repo"),
        pane("terminal_2", "tab_1", "brainstormer ?", "zsh", "/repo"),
    ];
    let (table, hidden) = pane_table(&panes, None, None, false);
    let mut out = Vec::new();
    table.render(&mut out).unwrap();
    let raw = String::from_utf8(out).unwrap();
    let text = anstream::adapter::strip_str(&raw).to_string();
    assert!(text.lines().any(|line| line == "brainstormer"), "{text}");
    assert!(
        text.lines().any(|line| line == "brainstormer (2)"),
        "{text}"
    );
    assert_eq!(hidden, 0);
    let tabs = group_by_tab(&panes);
    for tab in &tabs {
        let json = serde_json::to_value(TabJson {
            view_id: tab.view_id.as_deref(),
            name: tab.name.as_deref(),
            panes: Vec::new(),
        })
        .unwrap();
        assert_eq!(json["name"], "brainstormer");
    }
}

#[test]
fn pane_table_omits_sidebar_only_tabs_and_reports_hidden_count() {
    let panes = vec![pane(
        "terminal_1",
        "tab_0",
        "sidebar-only",
        rimz::pane::SIDEBAR_CHROME_TITLE,
        "/repo",
    )];
    let (table, hidden) = pane_table(&panes, None, None, false);
    let mut out = Vec::new();
    table.render(&mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains("sidebar-only"), "{text}");
    assert_eq!(hidden, 1);
    assert_eq!(sidebar_hint(hidden), "+1 sidebar · --all shows it");
    assert_eq!(sidebar_hint(34), "+34 sidebars · --all shows them");
    let (table, hidden) = pane_table(&panes, None, None, true);
    let mut out = Vec::new();
    table.render(&mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("sidebar-only"));
    assert_eq!(hidden, 0);
}

#[test]
fn pane_scope_keeps_nonagent_tabmates_but_filters_each_agent() {
    let panes = vec![
        PaneRef {
            hosted_agent_kind: Some(rimz::ids::AgentKind::new_unchecked("codex")),
            ..pane("terminal_1", "tab_0", "#auth", "rimz", "/repo/auth")
        },
        pane("terminal_2", "tab_0", "#auth", "zsh", "/elsewhere"),
        pane(
            "terminal_3",
            "tab_0",
            "#auth",
            rimz::pane::SIDEBAR_CHROME_TITLE,
            "/repo",
        ),
        pane("terminal_4", "tab_1", "#auth", "zsh", "/repo/auth"),
        PaneRef {
            spawn_command: Some("rimz agents exec claude --worktree-path /repo/other".to_owned()),
            ..pane("terminal_5", "tab_0", "#auth", "rimz", "/repo/other")
        },
    ];
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
        vec![
            agent_on("terminal_1", "codex", "auth"),
            agent_on("terminal_5", "claude", "other"),
        ],
        Timestamp::now(),
    )
    .with_live_panes(panes.clone(), None);
    for scope in ["auth", "#auth"] {
        let selected = filter_panes_by_scope(panes.clone(), &snapshot, scope);
        assert_eq!(
            selected
                .iter()
                .map(|pane| pane.pane_id.raw())
                .collect::<Vec<_>>(),
            ["terminal_1", "terminal_2", "terminal_3"]
        );
    }
    assert!(filter_panes_by_scope(panes.clone(), &snapshot, "missing").is_empty());
    let (table, _) = pane_table(&panes, Some(&snapshot), None, false);
    let mut out = Vec::new();
    table.render(&mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("COMMAND") && text.contains("codex") && !text.contains("  rimz  "),
        "{text}"
    );
}

#[test]
fn pane_json_annotates_the_bound_agent_with_its_handle() {
    let pane = pane("terminal_1", "tab_0", "#root", "claude", "/repo/root");
    let agent = agent_on("terminal_1", "claude", "root");
    let peers: Vec<&AgentState> = vec![&agent];
    let json = pane_json(&pane, Some(&agent), &peers, false, agent.last_activity);
    assert_eq!(json.kind, "agent");
    let bound = json.agent.as_ref().expect("agent bound");
    assert_eq!(bound.handle, "@claude#root");
    assert_eq!(bound.kind, "claude");
    assert_eq!(bound.worktree.as_deref(), Some("root"));
    let serialized = serde_json::to_value(&json).expect("pane JSON");
    assert!(serialized.get("focused").is_none());
    assert!(serialized.get("self").is_none());
    assert_eq!(json.pane_id, "zellij:terminal_1");
}

#[test]
fn pane_list_role_handle_counts_only_same_lane_historical_roots() {
    for same_lane in [false, true] {
        let mut live = agent_on("terminal_1", "codex", "root");
        live.role = Some("coder".to_owned());
        let mut historical =
            rimz::testkit::agent_state("codex", "sess-historical", Timestamp::now());
        historical.role = Some("coder".to_owned());
        if same_lane {
            historical.worktree_path = Some("/repo/root".to_owned());
            historical.worktree_branch = Some("main".to_owned());
            rimz::testkit::set_trunk(&mut historical);
        }
        let pane = pane("terminal_1", "tab_0", "#root", "codex", "/repo/root");
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
            vec![live, historical],
            Timestamp::now(),
        )
        .with_live_panes(vec![pane.clone()], None);

        let peers = pane_handle_peers(&snapshot);
        let live = snapshot
            .agent_bound_to_pane(&pane)
            .expect("live agent bound");
        let handle = pane_json(&pane, Some(live), &peers, false, snapshot.now)
            .agent
            .expect("bound agent")
            .handle;
        if same_lane {
            assert_ne!(handle, "@coder#root");
        } else {
            assert_eq!(handle, "@coder#root");
        }
        let context = rimz::address::AddressContext {
            channel: Some("root".parse().unwrap()),
            origin: rimz::address::ChannelOrigin::Explicit,
        };
        assert_eq!(
            rimz::address::resolve_one(&snapshot, &handle, None, &context)
                .expect("handle resolves uniquely")
                .agent_id,
            live.agent_id
        );
    }
}

pub(super) fn root_and_launched_child_panes() -> (SidebarSnapshot, Vec<PaneRef>) {
    let mut root = agent_on("terminal_1", "codex", "root");
    root.agent_id = AgentSessionId::from("sess-root");
    root.profile = Some("explorer".to_owned());
    let mut parent = agent_on("terminal_3", "codex", "root");
    parent.agent_id = AgentSessionId::from("sess-parent");
    parent.kind_ordinal = Some(3);
    let mut child = agent_on("terminal_2", "codex", "root");
    child.agent_id = AgentSessionId::from("sess-child");
    child.kind_ordinal = Some(2);
    child.profile = Some("explorer".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch_depth = Some(1);
    child.launch_id = Some(AgentSessionId::from("launch-child"));
    assert!(child.is_launched_child());

    let mut panes = vec![
        pane("terminal_1", "tab_0", "#root", "codex", "/repo/root"),
        pane("terminal_2", "tab_0", "#root", "codex", "/repo/root"),
        pane("terminal_3", "tab_0", "#root", "codex", "/repo/root"),
    ];
    for (pane, pid) in panes.iter_mut().zip(101..) {
        pane.pane_pid = Some(pid);
    }
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
        vec![root, child, parent],
        Timestamp::now(),
    )
    .with_live_panes(panes.clone(), None);
    (snapshot, panes)
}

#[test]
fn pane_list_root_and_launched_child_profile_handles_round_trip() {
    let (snapshot, panes) = root_and_launched_child_panes();
    let peers = pane_handle_peers(&snapshot);
    let (table, _) = pane_table(&panes, Some(&snapshot), None, false);
    let mut out = Vec::new();
    table.render(&mut out).unwrap();
    let raw = String::from_utf8(out).unwrap();
    let text = anstream::adapter::strip_str(&raw).to_string();
    let context = rimz::address::AddressContext {
        channel: Some("root".parse().unwrap()),
        origin: rimz::address::ChannelOrigin::Explicit,
    };
    for (pane, (agent_id, expected)) in panes.iter().zip([
        ("sess-root", "@codex-1#root"),
        ("sess-child", "@codex-2#root"),
        ("sess-parent", "@codex-3#root"),
    ]) {
        let agent = snapshot.agent_bound_to_pane(pane).expect("pane bound");
        assert_eq!(agent.agent_id.as_str(), agent_id);
        let json_handle = pane_json(pane, Some(agent), &peers, false, snapshot.now)
            .agent
            .expect("agent JSON")
            .handle;
        let text_handle = text
            .lines()
            .find(|line| line.contains(&pane.pane_id.to_string()))
            .and_then(|line| line.split_whitespace().next())
            .expect("agent table row");
        for handle in [json_handle.as_str(), text_handle] {
            assert_eq!(handle, expected);
            assert_eq!(
                rimz::address::resolve_one(&snapshot, handle, None, &context)
                    .expect("handle resolves uniquely")
                    .agent_id,
                agent.agent_id
            );
        }
    }
}

#[test]
fn pane_list_live_overlay_keeps_ordinal_disambiguation() {
    let mut first = agent_on("terminal_1", "codex", "root");
    first.agent_id = AgentSessionId::from("sess-1");
    first.kind_ordinal = Some(1);
    let mut second = agent_on("terminal_2", "codex", "root");
    second.agent_id = AgentSessionId::from("sess-2");
    second.kind_ordinal = Some(2);
    let first_pane = pane("terminal_1", "tab_0", "#root", "codex", "/repo/root");
    let second_pane = pane("terminal_2", "tab_0", "#root", "codex", "/repo/root");
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
        vec![first, second],
        Timestamp::now(),
    )
    .with_live_panes(vec![first_pane.clone(), second_pane.clone()], None);
    let peers = pane_handle_peers(&snapshot);

    let first = snapshot
        .agent_bound_to_pane(&first_pane)
        .expect("first pane bound");
    let second = snapshot
        .agent_bound_to_pane(&second_pane)
        .expect("second pane bound");
    assert_eq!(
        pane_json(&first_pane, Some(first), &peers, false, snapshot.now)
            .agent
            .expect("first agent")
            .handle,
        "@codex-1#root"
    );
    assert_eq!(
        pane_json(&second_pane, Some(second), &peers, false, snapshot.now)
            .agent
            .expect("second agent")
            .handle,
        "@codex-2#root"
    );
}

#[test]
fn pane_json_leaves_a_plain_pane_unannotated() {
    let pane = pane("terminal_2", "tab_1", "shell", "zsh", "/home/x");
    let json = pane_json(&pane, None, &[], false, jiff::Timestamp::UNIX_EPOCH);
    assert!(json.agent.is_none(), "a bare shell carries no agent");
    assert_eq!(json.kind, "process");
    assert_eq!(json.command, Some("zsh"), "command is retained in json");
    assert_eq!(json.pane_id, "zellij:terminal_2");
}

#[test]
fn pane_json_labels_the_sidebar_pane() {
    let pane = pane(
        "terminal_3",
        "tab_1",
        "shell",
        rimz::pane::SIDEBAR_CHROME_TITLE,
        "/home/x",
    );
    let json = pane_json(&pane, None, &[], false, jiff::Timestamp::UNIX_EPOCH);

    assert_eq!(json.kind, "sidebar");
    assert!(json.agent.is_none());
    let serialized = serde_json::to_value(&json).expect("pane JSON");
    assert!(serialized.get("self").is_none());
}

#[test]
fn pane_json_marks_the_calling_pane() {
    let pane = pane("terminal_2", "tab_1", "shell", "zsh", "/home/x");
    let json = pane_json(&pane, None, &[], true, jiff::Timestamp::UNIX_EPOCH);

    let serialized = serde_json::to_value(&json).expect("pane JSON");
    assert_eq!(serialized.get("self"), Some(&serde_json::json!(true)));
}

#[test]
fn pane_row_labels_a_calling_sidebar_before_any_agent_overlay() {
    let pane = pane(
        "terminal_3",
        "tab_1",
        "shell",
        rimz::pane::SIDEBAR_CHROME_TITLE,
        "/home/x",
    );
    let agent = agent_on("terminal_3", "codex", "root");
    let peers = vec![&agent];
    let mut table = render::Table::new(["AGENT", "NAME", "STATUS", "COMMAND", "CWD", "PANE"]);
    table.row(pane_row(
        &pane,
        Some(&agent),
        &peers,
        true,
        agent.last_activity,
    ));
    let mut raw = Vec::new();

    table.render(&mut raw).expect("pane row");
    let raw = String::from_utf8(raw).expect("utf-8");
    let plain = anstream::adapter::strip_str(&raw).to_string();

    assert!(plain.contains("sidebar"));
    assert!(plain.contains("zellij:terminal_3 (self)"));
    assert!(!plain.contains("@codex"));
}

#[test]
fn overlay_binds_a_row_its_owner_chain_proves_from_the_raw_listing() {
    // `pane list` folds the raw listing, with no hosted stamp: the listed root
    // pid on the owner's recorded chain proves the pane though its program is
    // a shell and its process started after the agent's last activity.
    let t1: Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let t2: Timestamp = "2026-06-01T01:00:00Z".parse().unwrap();
    let mut agent = agent_on("terminal_1", "codex", "root");
    agent.last_activity = t1;
    agent.runtime_owner = Some(rimz::pane::RuntimeOwner {
        ancestors: vec![84, 12],
        ..rimz::pane::RuntimeOwner::new(rimz::pane::RuntimeOwnerKind::Agent, "sess-1", 90, None)
    });
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
        vec![agent],
        t2,
    );
    let listed = PaneRef {
        pane_pid: Some(84),
        pane_process_start: Some(t2),
        ..pane("terminal_1", "tab_0", "shell", "zsh", "/repo/root")
    };
    assert_eq!(
        snapshot
            .agent_bound_to_pane(&listed)
            .map(|bound| bound.kind.as_str()),
        Some("codex")
    );
    let other_kind = PaneRef {
        command: Some("claude".to_owned()),
        ..listed.clone()
    };
    assert!(
        snapshot.agent_bound_to_pane(&other_kind).is_none(),
        "another kind in the foreground rejects the proven row"
    );
    let elsewhere = PaneRef {
        pane_pid: Some(85),
        ..listed
    };
    assert!(snapshot.agent_bound_to_pane(&elsewhere).is_none());
}

#[test]
fn overlay_refuses_an_agent_whose_pane_was_reused() {
    // The overlay binds through the snapshot's stamped-pane guard, so a pane
    // the multiplexer has handed to a shell since the agent left never
    // inherits that agent — the same rule the sidebar card binds by.
    let t1: Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let t2: Timestamp = "2026-06-01T01:00:00Z".parse().unwrap();
    let mut agent = agent_on("terminal_1", "codex", "root");
    agent.last_activity = t1;
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
        vec![agent],
        t2,
    );

    // terminal_1 is now a shell whose process started after the agent's last
    // activity: the pane was reused, so nothing binds.
    let reused = PaneRef {
        command: Some("zsh".to_owned()),
        pane_process_start: Some(t2),
        ..pane("terminal_1", "tab_0", "shell", "zsh", "/repo")
    };
    assert!(
        snapshot.agent_bound_to_pane(&reused).is_none(),
        "a reused pane carries no agent"
    );

    // The same pane still running codex binds as before.
    let live = pane("terminal_1", "tab_0", "#root", "codex", "/repo/root");
    let bound = snapshot
        .agent_bound_to_pane(&live)
        .expect("the live codex pane still binds");
    assert_eq!(bound.kind.as_str(), "codex");
}

#[test]
fn pane_table_names_a_differing_agent_name_in_its_own_column() {
    let panes = vec![
        pane("terminal_1", "tab_0", "#root", "codex", "/repo/root"),
        pane("terminal_2", "tab_0", "#root", "claude", "/repo/root"),
        pane("terminal_3", "tab_0", "#root", "zsh", "/repo/root"),
    ];
    let mut named = agent_on("terminal_1", "codex", "root");
    named.name = Some("round-binder".to_owned());
    let mut plain = agent_on("terminal_2", "claude", "root");
    plain.name = Some("claude".to_owned());
    let snapshot = SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-pane-test")),
        vec![named, plain],
        Timestamp::now(),
    )
    .with_live_panes(panes.clone(), None);
    let (table, _) = pane_table(&panes, Some(&snapshot), None, false);
    let mut out = anstream::StripStream::new(Vec::new());
    table.render(&mut out).unwrap();
    let text = String::from_utf8(out.into_inner()).unwrap();
    let under = |header, key| crate::cli::render::cell_under(&text, header, key);
    assert_eq!(under("AGENT", "terminal_1"), "@codex#root", "{text}");
    assert_eq!(under("NAME", "terminal_1"), "@round-binder", "{text}");
    assert_eq!(under("NAME", "terminal_2"), "-", "{text}");
    assert_eq!(under("NAME", "terminal_3"), "-", "{text}");
    assert_eq!(under("STATUS", "terminal_3"), "-", "{text}");
}
