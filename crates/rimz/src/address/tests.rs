use std::collections::HashMap;

use jiff::Timestamp;

use super::*;
use crate::agents::AgentStatus;
use crate::ids::{AgentKind, AgentSessionId, Lane, LaneHome, MuxName, WorkspaceId};
use crate::pane::PaneRef;
use crate::store::message::{
    HarnessNotice, HeaderKind, MessageRecord, MessageSender, parse_message_header,
};

fn context(channel: Option<&str>) -> AddressContext {
    AddressContext {
        channel: channel.map(|channel| channel.parse().unwrap()),
        origin: ChannelOrigin::Stamped,
    }
}

#[test]
fn paste_addresses_round_trip_from_every_reader() {
    let mut snapshot = empty_snapshot();
    let mut agents = vec![
        agent("claude", "session-a", Some("a"), "terminal_1"),
        agent("claude", "session-b", Some("b"), "terminal_2"),
        agent("codex", "session-review", Some("b"), "terminal_3"),
        agent("claude", "session-pair-one", Some("pair"), "terminal_4"),
        agent("claude", "session-pair-two", Some("pair"), "terminal_5"),
        agent("codex", "session-root", Some("main"), "terminal_6"),
        agent("claude", "session-loose", None, "terminal_7"),
        agent("claude", "launch_loose", None, "terminal_9"),
    ];
    agents[0].role = Some("coder".into());
    agents[1].role = Some("coder".into());
    agents[2].role = Some("reviewer".into());
    agents[3].name = Some("bright-fox".into());
    agents[4].name = Some("calm-owl".into());
    agents[6].name = Some("lucid-atlas".into());
    snapshot.agents = agents.into();
    for reader in [
        context(None),
        context(Some("a")),
        context(Some("b")),
        context(Some("pair")),
        AddressContext {
            channel: Some("root".parse().unwrap()),
            origin: ChannelOrigin::Root,
        },
    ] {
        for agent in addressable_agents(&snapshot) {
            let address = paste_address(agent, &snapshot, &reader);
            let resolved = resolve_many(&snapshot, &address, None, &reader);
            assert!(
                matches!(&resolved, Ok(matches) if matches.as_slice() == [agent]),
                "{address} for {} from {reader:?}: {resolved:?}",
                agent.agent_id
            );
        }
    }
    assert_eq!(
        paste_address(&snapshot.agents[0], &snapshot, &context(Some("a"))),
        "@coder"
    );
    assert_eq!(
        paste_address(&snapshot.agents[0], &snapshot, &context(None)),
        "@coder#a"
    );
    assert_eq!(
        paste_address(&snapshot.agents[2], &snapshot, &context(None)),
        "@reviewer"
    );
    assert_eq!(
        paste_address(&snapshot.agents[2], &snapshot, &context(Some("a"))),
        "@reviewer#b"
    );
    assert_eq!(
        paste_address(&snapshot.agents[6], &snapshot, &context(Some("root"))),
        "@session-loose"
    );
    assert_eq!(
        paste_address(&snapshot.agents[7], &snapshot, &context(Some("root"))),
        "zellij:terminal_9"
    );
    let mut stale = snapshot.agents[0].clone();
    stale.agent_id = "session-ended".into();
    stale.ended_at = Some(Timestamp::UNIX_EPOCH);
    for reader in [context(None), context(Some("a")), context(Some("b"))] {
        let address = paste_address(&stale, &snapshot, &reader);
        assert_eq!(address, "@session-ended");
        assert!(resolve_many(&snapshot, &address, None, &reader).is_err());
        let mut audit = snapshot.clone();
        std::sync::Arc::make_mut(&mut audit.agents).push(stale.clone());
        assert_eq!(
            resolve_one(&audit, &address, None, &reader).unwrap(),
            &stale
        );
    }
    let absent = agent("claude", "absent", Some("elsewhere"), "terminal_8");
    assert_eq!(paste_address(&absent, &snapshot, &context(None)), "@absent");
    let absent_launch = agent("claude", "launch_absent", Some("elsewhere"), "terminal_10");
    assert_eq!(
        paste_address(&absent_launch, &snapshot, &context(None)),
        agent_handle(&absent_launch, &addressable_agents(&snapshot), true)
    );
}

#[test]
fn instance_address_pins_the_agent_instance_across_peer_arrivals() {
    let mut snapshot = empty_snapshot();
    let mut roled = agent("claude", "sess-roled", Some("pair"), "terminal_1");
    roled.role = Some("coder".into());
    roled.name = Some("swift-otter".into());

    let mut roleless = agent("codex", "sess-roleless", Some("pair"), "terminal_2");
    roleless.name = Some("calm-owl".into());

    let mut profiled = agent("claude", "sess-profiled", Some("pair"), "terminal_3");
    profiled.profile = Some("fast".into());
    profiled.name = Some("bold-fox".into());

    let mut provisional = agent("claude", "launch_provisional", Some("pair"), "terminal_4");
    provisional.pane = None;
    provisional.name = Some("neat-jay".into());

    let mut loose = agent("claude", "sess-loose", None, "terminal_5");
    loose.name = Some("lucid-atlas".into());

    let mut legacy_leader = agent("claude", "sess-legacy", Some("pair"), "terminal_6");
    legacy_leader.name = Some("leader".into());
    legacy_leader.name_explicit = true;

    let mut role_named = agent("claude", "sess-role-named", Some("pair"), "terminal_7");
    role_named.role = Some("reviewer".into());
    role_named.name = Some("reviewer".into());

    let unnamed = agent("claude", "sess-unnamed", Some("pair"), "terminal_8");
    let unnamed_prov_pane = agent("claude", "launch_prov_pane", Some("pair"), "terminal_9");
    let mut unnamed_prov_bare = agent("claude", "launch_prov_bare", Some("pair"), "terminal_10");
    unnamed_prov_bare.pane = None;

    snapshot.agents = vec![
        roled.clone(),
        roleless.clone(),
        profiled.clone(),
        provisional.clone(),
        loose.clone(),
        legacy_leader.clone(),
        role_named.clone(),
        unnamed.clone(),
        unnamed_prov_pane.clone(),
        unnamed_prov_bare.clone(),
    ]
    .into();

    let mut peer_roled = agent("claude", "sess-peer-roled", Some("pair"), "terminal_11");
    peer_roled.role = Some("coder".into());
    peer_roled.name = Some("keen-wren".into());
    let mut peer_roleless = agent("codex", "sess-peer-roleless", Some("pair"), "terminal_12");
    peer_roleless.name = Some("warm-lynx".into());
    let mut peer_profiled = agent("claude", "sess-peer-profiled", Some("pair"), "terminal_13");
    peer_profiled.profile = Some("fast".into());
    peer_profiled.name = Some("cool-hare".into());
    let mut peer_role_named = agent(
        "claude",
        "sess-peer-role-named",
        Some("pair"),
        "terminal_14",
    );
    peer_role_named.role = Some("reviewer".into());
    peer_role_named.name = Some("brisk-vole".into());

    let mut after_arrivals = snapshot.clone();
    std::sync::Arc::make_mut(&mut after_arrivals.agents).extend([
        peer_roled,
        peer_roleless,
        peer_profiled,
        peer_role_named,
    ]);

    for reader in [context(None), context(Some("pair")), context(Some("other"))] {
        for pinned in [
            &roled,
            &roleless,
            &profiled,
            &provisional,
            &legacy_leader,
            &role_named,
            &unnamed,
            &unnamed_prov_pane,
        ] {
            let pin = instance_address(pinned, &snapshot, &reader);
            let resolved = resolve_many(&after_arrivals, &pin, None, &reader);
            assert!(
                matches!(&resolved, Ok(matches) if matches.as_slice() == [pinned]),
                "pin {pin} for {} from {reader:?} must survive peer arrivals: {resolved:?}",
                pinned.agent_id
            );

            let mut without_pinned = after_arrivals.clone();
            std::sync::Arc::make_mut(&mut without_pinned.agents)
                .retain(|candidate| candidate.agent_id != pinned.agent_id);
            assert!(
                resolve_many(&without_pinned, &pin, None, &reader).is_err(),
                "pin {pin} for {} must not follow a peer after exit",
                pinned.agent_id
            );
        }
    }

    assert_eq!(
        instance_address(&roled, &snapshot, &context(Some("pair"))),
        "@swift-otter#pair"
    );
    assert_eq!(
        instance_address(&provisional, &snapshot, &context(Some("pair"))),
        "@neat-jay#pair"
    );
    assert_eq!(
        instance_address(&loose, &snapshot, &context(None)),
        "@lucid-atlas"
    );
    assert_eq!(
        instance_address(&loose, &snapshot, &context(Some("pair"))),
        "@sess-loose"
    );
    assert_eq!(
        instance_address(&legacy_leader, &snapshot, &context(Some("pair"))),
        "@sess-legacy"
    );
    assert_eq!(
        instance_address(&role_named, &snapshot, &context(Some("pair"))),
        "@sess-role-named"
    );
    assert_eq!(
        instance_address(&unnamed, &snapshot, &context(Some("pair"))),
        "@sess-unnamed"
    );
    assert_eq!(
        instance_address(&unnamed_prov_pane, &snapshot, &context(Some("pair"))),
        "zellij:terminal_9"
    );
    assert_eq!(
        instance_address(&unnamed_prov_bare, &snapshot, &context(Some("pair"))),
        "@launch_prov_bare"
    );

    let absent_reg = agent("claude", "sess-absent", Some("pair"), "terminal_20");
    assert_eq!(
        instance_address(&absent_reg, &snapshot, &context(None)),
        "@sess-absent"
    );
    let mut absent_prov = agent("claude", "launch_absent", Some("pair"), "terminal_21");
    absent_prov.name = Some("quiet-dove".into());
    assert_eq!(
        instance_address(&absent_prov, &snapshot, &context(None)),
        "@quiet-dove#pair"
    );
    absent_prov.name = None;
    assert_eq!(
        instance_address(&absent_prov, &snapshot, &context(None)),
        "@launch_absent"
    );
}

#[test]
fn resolve_prefers_name_ordinal_kind_then_session_prefix() {
    let mut snapshot = empty_snapshot();
    let mut alpha = agent("claude", "session-alpha", Some("main"), "terminal_1");
    alpha.name = Some("lucid-atlas".to_owned());
    alpha.kind_ordinal = Some(1);
    let mut beta = agent("claude", "session-beta", Some("feature/x.y"), "terminal_2");
    beta.name = Some("bright-beacon".to_owned());
    beta.kind_ordinal = Some(2);
    snapshot.agents = vec![alpha, beta].into();

    assert_eq!(
        resolve_one(&snapshot, "@lucid-atlas", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-alpha"
    );
    assert_eq!(
        resolve_one(&snapshot, "@claude-2", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-beta"
    );
    assert!(matches!(
        resolve_one(&snapshot, "@claude", None, &context(None)),
        Err(TargetErr::Ambiguous { .. })
    ));
    assert_eq!(
        resolve_one(&snapshot, "@claude#x.y", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-beta",
        "compact channel form picks the worktree basename"
    );
    assert_eq!(
        resolve_one(&snapshot, "@lucid-atlas#root", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-alpha"
    );
    assert_eq!(
        resolve_one(&snapshot, "@bright-beacon#x.y", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-beta"
    );
    assert_eq!(
        resolve_one(&snapshot, "@session-a", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-alpha"
    );
    assert!(
        matches!(
            resolve_one(&snapshot, "@claude@main", None, &context(None)),
            Err(TargetErr::NoMatch { .. })
        ),
        "claude@main is an unknown name, not a channel infix"
    );
}

#[test]
fn provisional_launch_id_is_not_a_session_prefix() {
    let mut snapshot = empty_snapshot();
    let mut launch = agent("codex", "launch_queued", Some("main"), "terminal_1");
    launch.name = Some("swift-otter".to_owned());
    launch.kind_ordinal = Some(1);
    snapshot.agents = vec![launch].into();

    assert!(matches!(
        resolve_one(&snapshot, "@launch_queued", None, &context(None)),
        Err(TargetErr::NoMatch { .. })
    ));
    assert_eq!(
        resolve_one(&snapshot, "@swift-otter", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "launch_queued"
    );
}

#[test]
fn require_mention_demands_the_sigil() {
    assert!(require_mention("claude").is_err());
    assert!(require_mention("@claude").is_ok());
    assert!(require_mention("@all").is_ok());
    assert!(require_mention("tmux:%1").is_ok(), "pane ids bypass `@`");
    assert!(
        require_mention("claude@main").is_err(),
        "removed selector@worktree infix is not a mention"
    );
}

#[test]
fn broadcast_and_group_prefix_selectors() {
    assert!(is_broadcast("@all"));
    assert!(is_broadcast("@all#root"));
    assert!(is_broadcast("all"));
    assert!(!is_broadcast("@claude"));
    assert!(!is_broadcast("@planner"));
    assert!(!is_broadcast("tmux:%1"));
    assert!(!is_broadcast("@all#"));
    assert!(!is_broadcast("all#"));
    assert!(!is_broadcast("@@all"));
    assert_eq!(
        parse_target("@all#"),
        Ok(Target::Mention {
            selector: AgentSelector::NameOrSession("all#".to_owned()),
            channel: None,
        })
    );

    assert_eq!(group_prefixed("@all", "hi"), "@all, hi");
    assert_eq!(group_prefixed("@all#root", "hi"), "@all, hi");
    assert_eq!(group_prefixed("@claude", "go"), "@claude, go");
    assert_eq!(group_prefixed("@claude#design", "go"), "@claude, go");
}

#[test]
fn pane_id_bypasses_sigils() {
    let mut snapshot = empty_snapshot();
    let agent = agent("claude", "session-pane", Some("main"), "terminal_7");
    snapshot.agents = vec![agent].into();
    assert_eq!(
        resolve_one(
            &snapshot,
            "zellij:terminal_7",
            None,
            &context(Some("other"))
        )
        .unwrap()
        .agent_id
        .as_str(),
        "session-pane"
    );
}

#[test]
fn at_kind_ordinal_never_falls_through_to_session_prefix() {
    let mut snapshot = empty_snapshot();
    let mut agent = agent("codex", "claude-1-session", Some("main"), "terminal_1");
    agent.name = Some("solid-lumen".to_owned());
    snapshot.agents = vec![agent].into();

    assert!(matches!(
        resolve_one(&snapshot, "@claude-1", None, &context(None)),
        Err(TargetErr::NoMatch { .. })
    ));
}

#[test]
fn at_kind_fans_out_but_resolve_one_is_ambiguous() {
    let mut snapshot = empty_snapshot();
    let mut one = agent("claude", "session-1", Some("main"), "terminal_1");
    one.kind_ordinal = Some(1);
    let mut two = agent("claude", "session-2", Some("main"), "terminal_2");
    two.kind_ordinal = Some(2);
    let codex = agent("codex", "session-3", Some("main"), "terminal_3");
    snapshot.agents = vec![one, two, codex].into();

    let many = resolve_many(&snapshot, "@claude", None, &context(None)).unwrap();
    assert_eq!(many.len(), 2);
    assert!(matches!(
        resolve_one(&snapshot, "@claude", None, &context(None)),
        Err(TargetErr::Ambiguous { .. })
    ));
    assert_eq!(
        resolve_one(&snapshot, "@claude-2", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-2"
    );
}

#[test]
fn ambiguity_lists_round_tripping_addresses_and_full_count() {
    let mut snapshot = empty_snapshot();
    for n in 0..11 {
        let mut peer = agent(
            "claude",
            &format!("session-{n}"),
            Some("main"),
            &format!("terminal_{n}"),
        );
        peer.name = Some(format!("peer-{n}"));
        peer.role = Some("coder".to_owned());
        if n == 0 {
            in_lane(&mut peer, "docs");
        }
        std::sync::Arc::make_mut(&mut snapshot.agents).push(peer);
    }
    let error = resolve_one(&snapshot, "@coder", None, &context(None)).unwrap_err();
    let message = error.to_string();
    assert!(
        message.starts_with("target `@coder` matches 11 agents: "),
        "{message}"
    );
    assert!(
        message.ends_with("(+3 more; `rimz agents list --all` lists agents)"),
        "{message}"
    );
    let addresses = message
        .split_once(": ")
        .unwrap()
        .1
        .split(" (+")
        .next()
        .unwrap();
    assert_eq!(addresses.split(", ").count(), 8);
    let matches = resolve_many(&snapshot, "@coder", None, &context(None)).unwrap();
    for (address, peer) in addresses.split(", ").zip(matches) {
        assert_eq!(
            resolve_one(&snapshot, address, None, &context(None))
                .unwrap()
                .agent_id,
            peer.agent_id
        );
    }
    assert!(!message.contains('\n'));
}

#[test]
fn ambiguity_uses_the_search_pool_not_only_the_matches() {
    let mut snapshot = empty_snapshot();
    for (kind, id, role) in [
        ("claude", "first", "coder"),
        ("codex", "second", "coder"),
        ("claude", "third", "other"),
    ] {
        let mut peer = agent(kind, id, Some("main"), id);
        peer.name = Some(id.to_owned());
        peer.role = Some(role.to_owned());
        std::sync::Arc::make_mut(&mut snapshot.agents).push(peer);
    }
    let error = resolve_one(&snapshot, "@coder", None, &context(None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "target `@coder` matches 2 agents: @first#root, @codex#root"
    );
    assert_eq!(
        resolve_one(&snapshot, "@first#root", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "first"
    );
}

#[test]
fn ambiguity_for_unbound_panes_uses_pane_addresses() {
    let peers = [
        lazy_pane("claude", "/repo/main", "terminal_1"),
        lazy_pane("claude", "/repo/main", "terminal_2"),
    ];
    let candidates = peers.iter().collect::<Vec<_>>();
    assert_eq!(
        render_candidates(&candidates, &candidates),
        "2 agents: zellij:terminal_1, zellij:terminal_2"
    );
    for pane in &peers {
        let matches = Pool::new(&candidates, &candidates)
            .resolve(&pane.pane_id.to_string(), None, &context(None))
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].pane_id, pane.pane_id);
    }
}

#[test]
fn at_all_fans_to_the_channel_only() {
    let mut snapshot = empty_snapshot();
    let feat_claude = agent("claude", "session-a", Some("feat"), "terminal_1");
    let feat_codex = agent("codex", "session-b", Some("feat"), "terminal_2");
    let main_claude = agent("claude", "session-c", Some("main"), "terminal_3");
    snapshot.agents = vec![feat_claude, feat_codex, main_claude].into();

    let ids: Vec<&str> = resolve_many(&snapshot, "@all", None, &context(Some("feat")))
        .unwrap()
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(ids, vec!["session-a", "session-b"]);
}

#[test]
fn pane_owner_shadows_co_resident_session_from_every_address() {
    let mut snapshot = empty_snapshot();
    let mut older = agent("codex", "session-older", Some("main"), "terminal_1");
    older.name = Some("coder-agent".to_owned());
    older.kind_ordinal = Some(1);
    older.role = Some("coder".to_owned());
    older.origin = Some(crate::agents::SessionOrigin::Fresh);
    let mut owner = agent("codex", "session-owner", Some("main"), "terminal_1");
    owner.name = Some("coder-agent".to_owned());
    owner.kind_ordinal = Some(2);
    owner.role = Some("coder".to_owned());
    owner.origin = Some(crate::agents::SessionOrigin::Fresh);
    let mut hidden_fork = agent("codex", "session-fork", Some("main"), "terminal_1");
    hidden_fork.name = Some("coder-agent".to_owned());
    hidden_fork.kind_ordinal = Some(3);
    hidden_fork.role = Some("coder".to_owned());
    hidden_fork.origin = Some(crate::agents::SessionOrigin::Forked);
    snapshot.agents = vec![older, owner, hidden_fork].into();
    let mut pane = bound_pane("codex", 2, "owner", "session-owner", "main", "terminal_1");
    pane.role = Some("coder".to_owned());
    snapshot.agent_panes = vec![pane].into();

    let matches = resolve_many(&snapshot, "@coder", None, &context(Some("root"))).unwrap();
    assert_eq!(
        matches
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["session-owner"]
    );
    assert!(matches!(
        resolve_one(&snapshot, "@session-older", None, &context(None)),
        Err(TargetErr::NoMatch { .. })
    ));
    assert_eq!(
        resolve_many(&snapshot, "@all", None, &context(Some("root")))
            .unwrap()
            .len(),
        1
    );

    let unfiltered = snapshot.root_agents().collect::<Vec<_>>();
    assert_eq!(
        agent_handle(&snapshot.agents[1], &unfiltered, false),
        "@codex-2"
    );
    let peers = addressable_agents(&snapshot);
    assert_eq!(agent_handle(peers[0], &peers, false), "@coder");
    let sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("codex"),
        name: Some("coder-agent".to_owned()),
        profile: None,
        role: Some("coder".to_owned()),
        channel: Some(crate::ids::LaneName::dashed("root")),
    };
    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("root"))).as_deref(),
        Some("Type: AGENT_MESSAGE\nFrom: @coder (codex)\nContent:\n")
    );
}

#[test]
fn pane_shadowing_preserves_distinct_and_closed_agents() {
    let mut snapshot = empty_snapshot();
    let mut first = agent("codex", "session-first", Some("main"), "terminal_1");
    first.role = Some("coder".to_owned());
    let mut second = agent("codex", "session-second", Some("main"), "terminal_2");
    second.role = Some("coder".to_owned());
    let mut closed = agent("codex", "session-closed", Some("main"), "terminal_closed");
    closed.role = Some("coder".to_owned());
    snapshot.agents = vec![first, second, closed].into();
    snapshot.agent_panes = vec![
        bound_pane("codex", 1, "first", "session-first", "main", "terminal_1"),
        bound_pane("codex", 2, "second", "session-second", "main", "terminal_2"),
        lazy_pane("codex", "/repo/main", "terminal_lazy"),
    ]
    .into();

    assert_eq!(
        resolve_many(&snapshot, "@coder", None, &context(Some("root")))
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        resolve_one(&snapshot, "@session-closed", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-closed"
    );
}

#[test]
fn current_channel_scoping_rules() {
    let mut snapshot = empty_snapshot();
    let feat = agent("claude", "session-feat", Some("feat"), "terminal_1");
    let main = agent("claude", "session-main", Some("main"), "terminal_2");
    snapshot.agents = vec![feat, main].into();

    assert_eq!(
        resolve_one(&snapshot, "@claude", None, &context(Some("feat")))
            .unwrap()
            .agent_id
            .as_str(),
        "session-feat"
    );
    assert_eq!(
        resolve_one(&snapshot, "@claude", None, &context(Some("root")))
            .unwrap()
            .agent_id
            .as_str(),
        "session-main"
    );
    assert_eq!(
        resolve_one(&snapshot, "@session-feat", None, &context(Some("root")))
            .unwrap()
            .agent_id
            .as_str(),
        "session-feat"
    );
    assert!(
        matches!(
            resolve_one(&snapshot, "@claude", None, &context(None)),
            Err(TargetErr::Ambiguous { .. })
        ),
        "no current channel sees every lane rather than narrowing"
    );
}

#[test]
fn stamped_in_place_team_channel_scopes_without_team_fallback() {
    let mut snapshot = empty_snapshot();
    let mut planner = agent("claude", "session-planner", None, "terminal_1");
    planner.worktree_path = Some("/code/team-channel".to_owned());
    in_lane(&mut planner, "team-channel/forge");
    let mut coder = agent("codex", "session-coder", None, "terminal_2");
    coder.worktree_path = Some("/code/team-channel".to_owned());
    in_lane(&mut coder, "team-channel/forge");
    let mut other = agent("codex", "session-other", None, "terminal_3");
    other.worktree_path = Some("/code/team-channel".to_owned());
    in_lane(&mut other, "team-channel/docs");
    snapshot.agents = vec![planner, coder, other].into();

    assert_eq!(
        snapshot.agents[0]
            .lane_name()
            .as_ref()
            .map(LaneName::as_str),
        Some("team-channel/forge")
    );
    assert_eq!((&snapshot.agents[0]).channel_label(), "team-channel/forge");
    assert!((&snapshot.agents[0]).in_lane(&LaneSelector::parse(Some("team-channel/forge"))));
    assert!(!(&snapshot.agents[0]).in_lane(&LaneSelector::parse(Some("team-channel"))));

    let ids: Vec<&str> = resolve_many(
        &snapshot,
        "@all",
        None,
        &context(Some("team-channel/forge")),
    )
    .unwrap()
    .iter()
    .map(|agent| agent.agent_id.as_str())
    .collect();
    assert_eq!(ids, vec!["session-planner", "session-coder"]);
}

#[test]
fn channel_team_reads_the_stamped_team_of_each_lane_shape() {
    let mut planner = agent("claude", "session-planner", None, "terminal_1");
    planner.worktree_path = Some("/code/team-channel".to_owned());
    in_lane(&mut planner, "forge");
    planner.team = Some("forge".to_owned());
    let mut scout = agent("codex", "session-scout", None, "terminal_2");
    scout.worktree_path = Some("/code/feat-x".to_owned());
    in_lane(&mut scout, "feat-x");
    scout.team = Some("forge".to_owned());
    let mut solo = agent("claude", "session-solo", None, "terminal_3");
    solo.worktree_path = Some("/code/team-channel".to_owned());
    in_lane(&mut solo, "docs");
    let agents = vec![planner, scout, solo];

    assert_eq!(
        channel_team(&agents, &"forge".parse().unwrap()),
        Some("forge")
    );
    assert_eq!(
        channel_team(&agents, &"feat-x".parse().unwrap()),
        Some("forge")
    );
    assert_eq!(channel_team(&agents, &"docs".parse().unwrap()), None);
    assert_eq!(
        channel_team(&agents, &"unknown-lane".parse().unwrap()),
        None
    );
}

#[test]
fn channel_team_declines_a_lane_holding_two_teams() {
    let mut forge = agent("claude", "session-forge", None, "terminal_1");
    in_lane(&mut forge, "shared");
    forge.team = Some("forge".to_owned());
    let mut docs = agent("codex", "session-docs", None, "terminal_2");
    in_lane(&mut docs, "shared");
    docs.team = Some("docs".to_owned());
    let agents = vec![forge, docs];

    assert_eq!(channel_team(&agents, &"shared".parse().unwrap()), None);
}

#[test]
fn launch_stamped_worktree_team_channel_renders_flat_worktree() {
    let mut team_agent = agent("claude", "session-feat", Some("feat/auth"), "terminal_1");
    team_agent.team = Some("forge".to_owned());
    in_lane(&mut team_agent, "auth");

    assert_eq!(
        team_agent.lane_name().as_ref().map(LaneName::as_str),
        Some("auth")
    );
    assert_eq!((&team_agent).channel_label(), "auth");
    assert!((&team_agent).in_lane(&LaneSelector::parse(Some("auth"))));
    assert!(!(&team_agent).in_lane(&LaneSelector::parse(Some("auth/forge"))));
}

#[test]
fn lane_name_and_in_lane_use_directory_not_branch() {
    let mut team_agent = agent("claude", "session-feat", Some("feat/auth"), "terminal_1");
    team_agent.team = Some("forge".to_owned());
    team_agent.worktree_branch = Some("scratch".to_owned());

    assert_eq!(
        team_agent.lane_name().as_ref().map(LaneName::as_str),
        Some("auth")
    );
    assert_eq!((&team_agent).channel_label(), "auth");
    assert!(!(&team_agent).in_lane(&LaneSelector::parse(Some("auth/forge"))));
    assert!((&team_agent).in_lane(&LaneSelector::parse(Some("auth"))));
    assert!(!(&team_agent).in_lane(&LaneSelector::parse(Some("scratch"))));
    assert!(!(&team_agent).in_lane(&LaneSelector::parse(Some("feat/auth"))));
}

#[test]
fn branch_style_worktree_filter_matches_dashed_channel() {
    let mut agent = agent("claude", "session-feat", Some("feat-great"), "terminal_1");
    agent.worktree_branch = Some("feat/great".to_owned());

    assert_eq!(
        agent.lane_name().as_ref().map(LaneName::as_str),
        Some("feat-great")
    );
    assert!((&agent).in_lane(&LaneSelector::parse(Some("feat/great"))));
}

#[test]
fn explicit_named_channel_wins_over_worktree_and_team() {
    let mut agent = agent("claude", "session-design", Some("feat/auth"), "terminal_1");
    agent.worktree_path = Some("/code/repo".to_owned());
    agent.team = Some("forge".to_owned());
    in_lane(&mut agent, "design");

    assert_eq!(
        agent.lane_name().as_ref().map(LaneName::as_str),
        Some("design")
    );
    assert_eq!((&agent).channel_label(), "design");
    assert!((&agent).in_lane(&LaneSelector::parse(Some("design"))));
    assert!(!(&agent).in_lane(&LaneSelector::parse(Some("feat/auth"))));
}

#[test]
fn zero_in_channel_but_matches_elsewhere() {
    let mut snapshot = empty_snapshot();
    let main_codex = agent("codex", "session-codex", Some("main"), "terminal_1");
    snapshot.agents = vec![main_codex].into();

    let err = resolve_one(&snapshot, "@codex#cli-docs", None, &context(None)).unwrap_err();
    let message = err.to_string();
    assert!(
        matches!(err, TargetErr::NoMatchInChannel { .. }),
        "expected a channel-scoped miss: {message}"
    );
    assert!(
        message.contains("`root`"),
        "names the real channel: {message}"
    );
}

#[test]
fn root_addresses_the_unstamped_project_root_and_main_does_not() {
    let mut snapshot = empty_snapshot();
    let mut root = agent("codex", "root-session", Some("checkout"), "terminal_1");
    root.name = Some("root-reader".into());
    at_trunk(&mut root);
    let mut stamped = agent("codex", "stamped-session", Some("checkout"), "terminal_2");
    in_lane(&mut stamped, "design");
    let other = agent("codex", "other-session", Some("auth"), "terminal_3");
    snapshot.agents = vec![root, stamped, other].into();
    let scope = context(Some("scratch"));
    assert_eq!(
        resolve_one(&snapshot, "@root-reader#root", None, &scope)
            .map(|agent| agent.agent_id.as_str()),
        Ok("root-session")
    );
    assert!(matches!(
        resolve_one(&snapshot, "@root-reader#main", None, &scope),
        Err(TargetErr::NoMatchInChannel { ref channel, .. }) if channel == "main"
    ));
    assert_eq!(
        resolve_many(&snapshot, "@all", Some("root"), &scope)
            .unwrap()
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["root-session"]
    );
    assert!(resolve_many(&snapshot, "@all", Some("main"), &scope).is_err());
    at_trunk(&mut std::sync::Arc::make_mut(&mut snapshot.agents)[1]);
    assert_eq!(
        resolve_many(&snapshot, "@all#root", None, &scope)
            .unwrap()
            .len(),
        2,
        "root reaches every row in trunk's lane"
    );
    let mut root_pane = lazy_pane("codex", "/repo/checkout", "terminal_4");
    root_pane.root_lane = true;
    root_pane.lane = Some(Lane::own(LaneHome::Trunk, "/repo/checkout"));
    let pane_snapshot = SidebarSnapshot {
        agent_panes: vec![root_pane].into(),
        ..empty_snapshot()
    };
    assert_eq!(
        resolve_targets(&pane_snapshot, "@codex#root", None, &scope)
            .unwrap()
            .len(),
        1
    );
    assert!(resolve_targets(&pane_snapshot, "@codex#main", None, &scope).is_err());
}

#[test]
fn root_lane_handle_round_trips_and_only_root_names_trunk() {
    let mut root = agent("codex", "root-roundtrip", Some("checkout"), "terminal_1");
    at_trunk(&mut root);
    let peers = [&root];
    let rendered = agent_handle(&root, &peers, true);
    assert_eq!(rendered, "@codex#root");
    let scope = context(None);
    assert!(std::ptr::eq(
        resolve_agent(&rendered, None, &scope, &peers).unwrap(),
        &root
    ));
    for target in ["@codex#main", "@codex#checkout", "@codex#/repo/checkout"] {
        assert!(
            resolve_agent(target, None, &scope, &peers).is_err(),
            "{target}"
        );
    }
    assert!(agent_in_lane(&root, &LaneSelector::parse(Some("root"))));
    assert!(!agent_in_lane(&root, &LaneSelector::parse(Some("main"))));
    assert!(!agent_in_lane(
        &root,
        &LaneSelector::parse(Some("checkout"))
    ));
    assert_eq!(
        root.lane_name().as_ref().map(LaneName::as_str),
        Some("root")
    );
}

#[test]
fn an_explicit_trunk_miss_uses_the_root_header_and_an_old_spelling_its_own() {
    let mut snapshot = empty_snapshot();
    snapshot.project_root = Some(std::path::PathBuf::from("/repo/project"));
    let mut fox = agent("claude", "fox-session", Some("feature"), "terminal_1");
    fox.name = Some("fox".to_owned());
    snapshot.agents = vec![fox].into();
    for alias in ["root", "main", "project"] {
        for (raw, flag) in [
            (format!("@fox#{alias}"), None),
            ("@fox".to_owned(), Some(alias)),
        ] {
            let error = resolve_one(&snapshot, &raw, flag, &context(None)).unwrap_err();
            let TargetErr::NoMatchInChannel { channel, .. } = error else {
                panic!("expected scoped miss: {error}");
            };
            assert_eq!(channel, alias, "{raw} {flag:?}");
        }
    }
    let everywhere: Vec<&AgentState> = snapshot.agents.iter().collect();
    for origin in [
        ChannelOrigin::Root,
        ChannelOrigin::Directory,
        ChannelOrigin::Stamped,
    ] {
        let error = no_match_error(
            &everywhere,
            &[],
            "@fox",
            &AgentSelector::NameOrSession("fox".to_owned()),
            Some(&LaneSelector::Trunk),
            origin,
            false,
        );
        let TargetErr::NoMatchInChannel { channel, .. } = error else {
            panic!("expected scoped miss for {origin:?}: {error}");
        };
        assert_eq!(channel, "root", "{origin:?}");
    }
}

#[test]
fn channel_miss_names_origin_root_and_resolving_correction() {
    let mut snapshot = empty_snapshot();
    let mut root = agent("codex", "root-session", Some("checkout"), "terminal_1");
    root.name = Some("root-reader".into());
    at_trunk(&mut root);
    let mut design = root.clone();
    design.agent_id = "design-session".into();
    in_lane(&mut design, "design");
    design.root_lane = false;
    snapshot.agents = vec![root, design].into();
    let mut scope = context(Some("scratchpad"));
    for (origin, note) in [
        (ChannelOrigin::Directory, "taken from a directory's name"),
        (ChannelOrigin::Stamped, ""),
    ] {
        scope.origin = origin;
        let error = resolve_one(&snapshot, "@root-reader", None, &scope).unwrap_err();
        assert!(matches!(error, TargetErr::NoMatchInChannel { .. }));
        let message = error.to_string();
        assert!(message.contains("#scratchpad"), "{message}");
        assert_eq!(
            message.contains("taken from"),
            !note.is_empty(),
            "{message}"
        );
        assert!(message.contains(note), "{message}");
        assert!(message.contains("`root`"), "{message}");
        assert!(message.contains("`design`"), "{message}");
        assert!(message.contains("'@root-reader#root'"), "{message}");
        let correction = shlex::split(message.rsplit_once(": ").unwrap().1).unwrap();
        assert_eq!(
            resolve_one(&snapshot, &correction[0], None, &scope)
                .unwrap()
                .agent_id
                .as_str(),
            "root-session"
        );
    }
    std::sync::Arc::make_mut(&mut snapshot.agents).pop();
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].worktree_path = None;
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].root_lane = false;
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].lane = None;
    let message = resolve_one(&snapshot, "@root-reader", None, &scope)
        .unwrap_err()
        .to_string();
    assert!(message.contains("no-worktree"), "{message}");
    assert!(
        !message.contains("@root-reader#"),
        "no usable correction without a worktree: {message}"
    );
}

#[test]
fn channel_miss_drops_ambient_origin_for_explicit_scopes() {
    let mut snapshot = empty_snapshot();
    let mut root = agent("codex", "root-session", Some("checkout"), "terminal_1");
    root.name = Some("root-reader".into());
    at_trunk(&mut root);
    snapshot.agents = vec![root].into();
    let mut scope = context(Some("ambient"));
    scope.origin = ChannelOrigin::Directory;
    for (target, flag) in [
        ("@root-reader#scratch", None),
        ("@root-reader", Some("scratch")),
    ] {
        let message = resolve_one(&snapshot, target, flag, &scope)
            .unwrap_err()
            .to_string();
        assert!(!message.contains("taken from"), "{message}");
        assert!(message.contains("#scratch"), "{message}");
        if flag.is_some() {
            assert!(
                message.contains("--channel root") && message.contains("--worktree root"),
                "{message}"
            );
            assert!(
                !message.contains("'@root-reader#root'"),
                "the flag must be corrected, not contradicted: {message}"
            );
            assert_eq!(
                resolve_one(&snapshot, "@root-reader", Some("root"), &scope)
                    .unwrap()
                    .agent_id
                    .as_str(),
                "root-session"
            );
        } else {
            assert!(message.contains("'@root-reader#root'"), "{message}");
        }
    }
}

#[test]
fn rejects_conflicting_channels() {
    let snapshot = empty_snapshot();
    assert!(matches!(
        resolve_one(&snapshot, "@claude#root", Some("docs"), &context(None)),
        Err(TargetErr::ChannelMismatch { .. })
    ));
}

#[test]
fn no_match_points_to_the_list_without_dumping_the_roster() {
    let mut snapshot = empty_snapshot();
    let names = ["calm-fox", "bold-pine", "warm-dune"];
    snapshot.agents = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut agent = agent(
                "claude",
                &format!("session-{i}"),
                Some("main"),
                "terminal_1",
            );
            agent.name = Some((*name).to_owned());
            agent
        })
        .collect::<Vec<_>>()
        .into();

    let err = resolve_one(&snapshot, "@missing-name", None, &context(None)).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("run `rimz agents list`"),
        "points at the list: {message}"
    );
    assert!(
        names.iter().all(|name| !message.contains(name)),
        "no roster names leak in: {message}"
    );
}

#[test]
fn no_match_suggests_close_pet_names() {
    let mut snapshot = empty_snapshot();
    let mut close = agent("claude", "session-1", Some("main"), "terminal_1");
    close.name = Some("otter-swift".to_owned());
    let mut far = agent("claude", "session-2", Some("main"), "terminal_2");
    far.name = Some("calm-fox".to_owned());
    snapshot.agents = vec![close, far].into();

    let message = resolve_one(&snapshot, "@swift-otter", None, &context(None))
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("did you mean") && message.contains("otter-swift"),
        "suggests the token-sharing name: {message}"
    );
    assert!(
        !message.contains("calm-fox"),
        "skips unrelated names: {message}"
    );
}

#[test]
fn handle_is_shortest_unambiguous_and_round_trips() {
    let mut snapshot = empty_snapshot();
    let mut solo = agent("claude", "session-solo", Some("docs"), "terminal_1");
    solo.kind_ordinal = Some(1);
    let mut a = agent("claude", "session-a", Some("main"), "terminal_2");
    a.kind_ordinal = Some(1);
    a.name = Some("calm-fox".to_owned());
    let mut b = agent("claude", "session-b", Some("main"), "terminal_3");
    b.kind_ordinal = Some(2);
    b.name = Some("bright-lark".to_owned());
    snapshot.agents = vec![solo, a, b].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(agent_handle(peers[0], &peers, true), "@claude#docs");
    assert_eq!(agent_handle(peers[1], &peers, true), "@calm-fox#root");
    assert_eq!(agent_handle(peers[2], &peers, true), "@bright-lark#root");
    assert_eq!(agent_handle(peers[1], &peers, false), "@calm-fox");
    assert_eq!(
        resolve_one(&snapshot, "@claude-2#root", None, &context(None))
            .unwrap()
            .agent_id,
        peers[2].agent_id
    );

    for &agent in &peers {
        let handle = agent_handle(agent, &peers, true);
        assert_eq!(
            resolve_one(&snapshot, &handle, None, &context(None))
                .unwrap()
                .agent_id
                .as_str(),
            agent.agent_id.as_str(),
            "{handle} round-trips to its agent"
        );
    }
}

#[test]
fn absent_durable_agent_keeps_its_best_effort_handle() {
    let mut offline = agent(
        "claude",
        "session-offline",
        Some("auth"),
        "terminal_offline",
    );
    offline.role = Some("coder".to_owned());

    assert_eq!(agent_handle(&offline, &[], true), "@coder#auth");
}

#[test]
fn absent_agent_prefers_petname_to_ordinal() {
    let mut offline = agent("claude", "offline", Some("auth"), "terminal_1");
    offline.name = Some("calm-fox".to_owned());
    offline.kind_ordinal = Some(2);
    let peer = agent("claude", "peer", Some("auth"), "terminal_2");
    let other = agent("claude", "other", Some("auth"), "terminal_3");
    let peers = [&peer, &other];
    assert_eq!(agent_handle(&offline, &peers, false), "@calm-fox");
    assert_eq!(agent_handle(&offline, &peers, true), "@calm-fox#auth");
}

#[test]
fn handle_falls_back_to_petname_without_an_ordinal() {
    let mut snapshot = empty_snapshot();
    let mut a = agent("codex", "session-a", Some("main"), "terminal_1");
    a.name = Some("swift-otter".to_owned());
    let mut b = agent("codex", "session-b", Some("main"), "terminal_2");
    b.name = Some("brave-lark".to_owned());
    snapshot.agents = vec![a, b].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(agent_handle(peers[0], &peers, false), "@swift-otter");
    assert_eq!(agent_handle(peers[1], &peers, false), "@brave-lark");
}

#[test]
fn handle_with_name_pairs_a_name_only_where_it_differs() {
    for (handle, name, expected) in [
        ("@round-binder", Some("round-binder"), "@round-binder"),
        ("round-binder", Some("round-binder"), "round-binder"),
        ("@coder", Some("round-binder"), "@coder (@round-binder)"),
        ("coder", Some("round-binder"), "coder (@round-binder)"),
        (
            "@round-binder#auth",
            Some("round-binder"),
            "@round-binder#auth",
        ),
        (
            "@sol#root",
            Some("proud-garden"),
            "@sol#root (@proud-garden)",
        ),
        ("@coder", Some("writer"), "@coder (@writer)"),
        ("@agent", None, "@agent"),
    ] {
        assert_eq!(
            handle_with_name(handle, name),
            expected,
            "{handle} {name:?}"
        );
        assert_eq!(
            name.is_some_and(|name| name_differs(handle, name)),
            expected != handle,
            "{handle} {name:?}"
        );
        let column = name
            .filter(|_| expected != handle)
            .map_or_else(|| "-".to_owned(), |name| format!("@{name}"));
        assert_eq!(name_column(handle, name), column, "{handle} {name:?}");
    }
}

#[test]
fn message_header_parser_round_trips_attributed_senders() {
    let body = "ship it";
    for (role, name, profile, expected) in [
        (Some("coder"), Some("calm-fox"), Some("coder"), "@coder"),
        (None, Some("writer"), None, "@writer (claude)"),
        (None, None, None, "@claude"),
        (None, None, Some("brainstormer"), "@claude (brainstormer)"),
        (
            None,
            Some("calm-fox"),
            Some("planner"),
            "@calm-fox (planner)",
        ),
        (
            Some("writer"),
            Some("calm-fox"),
            Some("planner"),
            "@writer (planner)",
        ),
    ] {
        let sender = MessageSender::Agent {
            agent_id: None,
            kind: AgentKind::new_unchecked("claude"),
            name: name.map(str::to_owned),
            profile: profile.map(str::to_owned),
            role: role.map(str::to_owned),
            channel: None,
        };
        let prompt = message_header(&sender, &[], None).unwrap() + body;
        assert_eq!(
            prompt,
            format!("Type: AGENT_MESSAGE\nFrom: {expected}\nContent:\n{body}")
        );
        assert_eq!(
            parse_message_header(&prompt),
            Some((
                HeaderKind::Agent,
                expected.split(' ').next().unwrap().to_owned(),
                body.to_owned()
            ))
        );
    }
    let sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("codex"),
        name: None,
        profile: None,
        role: None,
        channel: Some(crate::ids::LaneName::dashed("design")),
    };

    let same_channel =
        message_header(&sender, &[], Some(&crate::ids::LaneName::dashed("design"))).unwrap() + body;
    assert_eq!(
        parse_message_header(&same_channel),
        Some((HeaderKind::Agent, "@codex".to_owned(), body.to_owned()))
    );

    let cross_channel = message_header(&sender, &[], Some(&LaneName::trunk())).unwrap() + body;
    assert_eq!(
        parse_message_header(&cross_channel),
        Some((
            HeaderKind::Agent,
            "@codex#design".to_owned(),
            body.to_owned()
        ))
    );

    assert_eq!(message_header(&MessageSender::Human, &[], None), None);
    assert_eq!(message_header(&MessageSender::System, &[], None), None);

    let subagent = MessageSender::Harness {
        notice: HarnessNotice::SubagentReport,
    };
    let report = message_header(&subagent, &[], None).unwrap() + body;
    assert_eq!(
        parse_message_header(&report),
        Some((
            HeaderKind::Notice(HarnessNotice::SubagentReport),
            "@rimz".to_owned(),
            body.to_owned()
        ))
    );
    for (notice, kind, header_type) in [
        (
            HarnessNotice::Wait,
            HeaderKind::Notice(HarnessNotice::Wait),
            "WAIT",
        ),
        (
            HarnessNotice::Signal,
            HeaderKind::Notice(HarnessNotice::Signal),
            "SIGNAL",
        ),
        (
            HarnessNotice::Stage,
            HeaderKind::Notice(HarnessNotice::Stage),
            "STAGE",
        ),
        (
            HarnessNotice::CacheKeepalive,
            HeaderKind::Notice(HarnessNotice::CacheKeepalive),
            "CACHE_KEEPALIVE",
        ),
    ] {
        let sender = MessageSender::Harness { notice };
        let prompt = message_header(&sender, &[], None).unwrap() + body;
        assert_eq!(
            prompt,
            format!("Type: {header_type}\nFrom: @rimz\nContent:\n{body}")
        );
        assert_eq!(
            parse_message_header(&prompt),
            Some((kind, "@rimz".to_owned(), body.to_owned()))
        );
        let encoded = serde_json::to_string(&sender).expect("encode notice");
        assert_eq!(
            serde_json::from_str::<MessageSender>(&encoded).expect("decode notice"),
            sender
        );
    }
}

#[test]
fn marked_record_headers_round_trip_through_the_parser() {
    let recipient = agent("claude", "session-recipient", Some("main"), "terminal_1");
    let lane = |name: &str| name.parse::<crate::ids::LaneName>().unwrap();
    for (name, role, channel, from) in [
        (Some("swift-otter"), None, None, "@swift-otter (planner)"),
        (None, Some("planner"), None, "@planner"),
        (
            Some("swift-otter"),
            None,
            Some("auth"),
            "@swift-otter#auth (planner)",
        ),
        (
            Some("swift-otter"),
            None,
            Some("a,b"),
            "@swift-otter#a,b (planner)",
        ),
    ] {
        let mut record = MessageRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
            &recipient,
            "Did it land?".to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
        .with_channel(Some(LaneName::trunk()))
        .with_sender(MessageSender::Agent {
            agent_id: None,
            kind: AgentKind::new_unchecked("claude"),
            name: name.map(str::to_owned),
            profile: Some("planner".to_owned()),
            role: role.map(str::to_owned),
            channel: channel.map(lane),
        });
        let unmarked = record_header(&record, &[]).unwrap();
        assert_eq!(
            unmarked,
            message_header(&record.sender, &[], Some(&LaneName::trunk())).unwrap()
        );
        assert_eq!(
            unmarked,
            format!("Type: AGENT_MESSAGE\nFrom: {from}\nContent:\n")
        );
        record.reply_wanted = true;
        let prompt = record_header(&record, &[]).unwrap() + &record.text;
        assert_eq!(
            prompt,
            format!("Type: AGENT_MESSAGE\nFrom: {from}, wants a reply\nContent:\nDid it land?")
        );
        assert_eq!(
            parse_message_header(&prompt),
            Some((
                HeaderKind::Agent,
                from.split(' ').next().unwrap().to_owned(),
                record.text.clone()
            ))
        );
        let (leading, segments, trailing) =
            crate::store::message::align_submitted_prompt(&prompt, &[&record])
                .expect("marked header aligns");
        assert_eq!((leading, trailing), (None, None));
        assert_eq!(segments, vec![prompt.as_str()]);
    }
}

#[test]
fn unknown_harness_notice_header_and_ack_agree() {
    let sender: MessageSender = serde_json::from_value(serde_json::json!({
        "origin": "harness", "notice": "future_notice"
    }))
    .expect("future harness notice");
    let recipient = agent("claude", "session-recipient", Some("main"), "terminal_1");
    let record = MessageRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        &recipient,
        "ship it".to_owned(),
        crate::store::message::DeliveryGate::Done,
    )
    .with_sender(sender);
    let prompt = message_header(&record.sender, &[], None).expect("harness header") + &record.text;
    assert_eq!(
        prompt,
        "Type: FUTURE_NOTICE\nFrom: @rimz\nContent:\nship it"
    );
    assert_eq!(
        parse_message_header(&prompt),
        Some((
            HeaderKind::Notice(HarnessNotice::Other("future_notice".to_owned())),
            "@rimz".to_owned(),
            record.text.clone()
        ))
    );
    let (leading, segments, trailing) =
        crate::store::message::align_submitted_prompt(&prompt, &[&record]).expect("aligned notice");
    assert_eq!((leading, trailing), (None, None));
    assert_eq!(segments, vec![prompt.as_str()]);
}

#[test]
fn legacy_subagent_sender_still_decodes() {
    let sender = serde_json::from_str::<MessageSender>(
        r#"{"origin":"subagent","kind":"codex","name":"lucid-atlas"}"#,
    )
    .expect("legacy sender");

    assert!(matches!(
        sender,
        MessageSender::Subagent { kind, name }
            if kind.as_str() == "codex" && name == "lucid-atlas"
    ));
}

#[test]
fn channelless_handle_disambiguates_against_same_kind_elsewhere() {
    let mut snapshot = empty_snapshot();
    let mut loose = agent("claude", "session-loose", None, "terminal_1");
    loose.name = Some("lucid-atlas".to_owned());
    loose.kind_ordinal = Some(1);
    let mut in_root = agent("claude", "session-root", Some("main"), "terminal_2");
    in_root.kind_ordinal = Some(2);
    snapshot.agents = vec![loose, in_root].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(agent_handle(peers[0], &peers, true), "@lucid-atlas");
    assert_eq!(agent_handle(peers[1], &peers, true), "@claude#root");
    for &one in &peers {
        let handle = agent_handle(one, &peers, true);
        assert_eq!(
            resolve_one(&snapshot, &handle, None, &context(None))
                .unwrap()
                .agent_id
                .as_str(),
            one.agent_id.as_str(),
            "{handle} round-trips to its agent"
        );
    }
}

#[test]
fn channelless_handle_falls_back_to_session_without_a_petname() {
    let mut snapshot = empty_snapshot();
    let loose = agent("claude", "session-loose", None, "terminal_1");
    let in_main = agent("claude", "session-main", Some("main"), "terminal_2");
    snapshot.agents = vec![loose, in_main].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    let handle = agent_handle(peers[0], &peers, true);
    assert_eq!(handle, "@session-loose");
    assert_eq!(
        resolve_one(&snapshot, &handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-loose"
    );
}

#[test]
fn profile_resolves_as_a_profile_handle_and_renders_first() {
    let mut snapshot = empty_snapshot();
    let mut planner = agent("claude", "session-planner", Some("auth"), "terminal_1");
    planner.profile = Some("planner".to_owned());
    planner.kind_ordinal = Some(1);
    let mut explorer = agent("claude", "session-explorer", Some("auth"), "terminal_2");
    explorer.profile = Some("explorer".to_owned());
    explorer.kind_ordinal = Some(2);
    snapshot.agents = vec![planner, explorer].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(
        resolve_one(&snapshot, "@planner", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-planner"
    );
    assert!(matches!(
        resolve_one(&snapshot, "@claude", None, &context(None)),
        Err(TargetErr::Ambiguous { .. })
    ));
    assert_eq!(agent_handle(peers[0], &peers, true), "@planner#auth");
    assert_eq!(agent_handle(peers[1], &peers, true), "@explorer#auth");
    for &one in &peers {
        let handle = agent_handle(one, &peers, true);
        assert_eq!(
            resolve_one(&snapshot, &handle, None, &context(None))
                .unwrap()
                .agent_id,
            one.agent_id,
            "{handle} round-trips"
        );
    }
}

#[test]
fn embedded_profile_handle_is_bare_and_round_trips() {
    let mut snapshot = empty_snapshot();
    let mut triager = agent("claude", "session-triager", Some("auth"), "terminal_1");
    triager.profile = Some("land~triager".to_owned());
    triager.kind_ordinal = Some(1);
    let mut planner = agent("claude", "session-planner", Some("auth"), "terminal_2");
    planner.profile = Some("planner".to_owned());
    planner.kind_ordinal = Some(2);
    snapshot.agents = vec![triager, planner].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    let handle = agent_handle(peers[0], &peers, true);
    assert_eq!(handle, "@triager#auth");
    assert_eq!(
        resolve_one(&snapshot, &handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-triager"
    );
    let offline = peers[0].clone();
    assert_eq!(agent_handle(&offline, &[], true), "@triager#auth");
}

#[test]
fn explicit_name_renders_and_round_trips_before_profile() {
    let mut snapshot = empty_snapshot();
    let mut named = agent("claude", "session-writer", Some("auth"), "terminal_1");
    named.name = Some("writer".to_owned());
    named.name_explicit = true;
    named.profile = Some("docs".to_owned());
    let mut profiled = agent("codex", "session-profile", Some("auth"), "terminal_2");
    profiled.profile = Some("writer".to_owned());
    snapshot.agents = vec![named, profiled].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    let handle = agent_handle(peers[0], &peers, true);
    assert_eq!(handle, "@writer#auth");
    assert_eq!(
        resolve_one(&snapshot, &handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-writer"
    );

    let profiled_handle = agent_handle(peers[1], &peers, true);
    assert_eq!(profiled_handle, "@codex#auth");
    assert_eq!(
        resolve_one(&snapshot, &profiled_handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-profile"
    );
}

#[test]
fn minted_name_stays_fallback_for_solo_agent() {
    let mut snapshot = empty_snapshot();
    let mut minted = agent("claude", "session-claude", Some("auth"), "terminal_1");
    minted.name = Some("lucid-atlas".to_owned());
    snapshot.agents = vec![minted].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(agent_handle(peers[0], &peers, true), "@claude#auth");
    assert_eq!(
        resolve_one(&snapshot, "@claude#auth", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-claude"
    );
}

#[test]
fn kind_name_profile_handle_uses_round_tripping_disambiguator() {
    let mut snapshot = empty_snapshot();
    let mut bare = agent("claude", "session-bare", Some("main"), "terminal_1");
    bare.kind_ordinal = Some(1);
    let mut profiled = agent("claude", "session-profile", Some("main"), "terminal_2");
    profiled.profile = Some("claude".to_owned());
    profiled.kind_ordinal = Some(2);
    snapshot.agents = vec![bare, profiled].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert!(matches!(
        resolve_one(&snapshot, "@claude#root", None, &context(None)),
        Err(TargetErr::Ambiguous { .. })
    ));
    let handle = agent_handle(peers[1], &peers, true);
    assert_eq!(handle, "@claude-2#root");
    assert_eq!(
        resolve_one(&snapshot, &handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-profile"
    );
}

#[test]
fn shared_profile_degrades_to_the_kind_ordinal_handle() {
    let mut snapshot = empty_snapshot();
    let mut a = agent("claude", "session-a", Some("auth"), "terminal_1");
    a.profile = Some("planner".to_owned());
    a.kind_ordinal = Some(1);
    let mut b = agent("claude", "session-b", Some("auth"), "terminal_2");
    b.profile = Some("planner".to_owned());
    b.kind_ordinal = Some(2);
    snapshot.agents = vec![a, b].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert!(matches!(
        resolve_one(&snapshot, "@planner", None, &context(None)),
        Err(TargetErr::Ambiguous { .. })
    ));
    assert_eq!(agent_handle(peers[0], &peers, true), "@claude-1#auth");
    assert_eq!(agent_handle(peers[1], &peers, true), "@claude-2#auth");
    for &one in &peers {
        let handle = agent_handle(one, &peers, true);
        assert_eq!(
            resolve_one(&snapshot, &handle, None, &context(None))
                .unwrap()
                .agent_id,
            one.agent_id,
            "{handle} round-trips"
        );
    }
}

#[test]
fn role_resolves_before_profile_and_renders_first_when_unique() {
    let mut snapshot = empty_snapshot();
    let mut planner = agent("claude", "session-planner", Some("auth"), "terminal_1");
    planner.profile = Some("claude-planner".to_owned());
    planner.role = Some("planner".to_owned());
    planner.kind_ordinal = Some(1);
    let mut coder = agent("codex", "session-coder", Some("auth"), "terminal_2");
    coder.profile = Some("codex-coder".to_owned());
    coder.role = Some("coder".to_owned());
    coder.kind_ordinal = Some(1);
    snapshot.agents = vec![planner, coder].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(
        resolve_one(&snapshot, "@coder#auth", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-coder"
    );
    assert_eq!(agent_handle(peers[0], &peers, true), "@planner#auth");
    assert_eq!(agent_handle(peers[1], &peers, true), "@coder#auth");
}

#[test]
fn shared_role_requires_fanout_and_degrades_to_profile_or_ordinal() {
    let mut snapshot = empty_snapshot();
    let mut a = agent("claude", "session-a", Some("auth"), "terminal_1");
    a.profile = Some("planner-a".to_owned());
    a.role = Some("planner".to_owned());
    a.kind_ordinal = Some(1);
    let mut b = agent("claude", "session-b", Some("auth"), "terminal_2");
    b.profile = Some("planner-b".to_owned());
    b.role = Some("planner".to_owned());
    b.kind_ordinal = Some(2);
    snapshot.agents = vec![a, b].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();

    assert_eq!(
        resolve_many(&snapshot, "@planner", None, &context(Some("auth")))
            .unwrap()
            .len(),
        2
    );
    assert!(matches!(
        resolve_one(&snapshot, "@planner", None, &context(Some("auth"))),
        Err(TargetErr::Ambiguous { .. })
    ));
    assert_eq!(agent_handle(peers[0], &peers, true), "@planner-a#auth");
    assert_eq!(agent_handle(peers[1], &peers, true), "@planner-b#auth");
}

#[test]
fn message_header_uses_live_handle_and_channel_only_when_crossing_channels() {
    let mut snapshot = empty_snapshot();
    let mut sender = agent("claude", "session-sender", Some("docs"), "terminal_1");
    sender.name = Some("lucid-atlas".to_owned());
    let target = agent("codex", "session-target", Some("docs"), "terminal_2");
    snapshot.agents = vec![sender, target].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();
    let sender = crate::store::message::MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("lucid-atlas".to_owned()),
        profile: None,
        role: None,
        channel: Some(crate::ids::LaneName::dashed("fallback")),
    };

    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("docs"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas (claude)\nContent:\n"
    );
    assert_eq!(
        message_header(&sender, &peers, Some(&LaneName::trunk())).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas#docs (claude)\nContent:\n"
    );
}

#[test]
fn message_header_uses_explicit_live_handle() {
    let mut snapshot = empty_snapshot();
    let mut sender = agent("claude", "session-sender", Some("docs"), "terminal_1");
    sender.name = Some("writer".to_owned());
    sender.name_explicit = true;
    let target = agent("codex", "session-target", Some("docs"), "terminal_2");
    snapshot.agents = vec![sender, target].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();
    let sender = crate::store::message::MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("writer".to_owned()),
        profile: None,
        role: None,
        channel: Some(crate::ids::LaneName::dashed("fallback")),
    };

    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("docs"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @writer (claude)\nContent:\n"
    );
}

#[test]
fn recipient_channel_prefers_bound_then_pane_then_scope() {
    let fresh = fresh_pane("codex", "terminal_9");
    assert_eq!(
        recipient_channel(
            &fresh,
            None,
            Some(&crate::ids::LaneName::dashed("bandwidth-profiling"))
        )
        .as_ref()
        .map(crate::ids::LaneName::as_str),
        Some("bandwidth-profiling")
    );

    let lazy = lazy_pane("codex", "/repo/main", "terminal_9");
    assert_eq!(
        recipient_channel(&lazy, None, Some(&crate::ids::LaneName::dashed("other")))
            .as_ref()
            .map(crate::ids::LaneName::as_str),
        Some("root")
    );

    let bound_target = bound_pane(
        "codex",
        1,
        "swift-otter",
        "session-x",
        "pane-channel",
        "terminal_9",
    );
    let bound = agent("codex", "session-x", Some("auth"), "terminal_9");

    assert_eq!(
        recipient_channel(
            &bound_target,
            Some(&bound),
            Some(&crate::ids::LaneName::dashed("other"))
        )
        .as_ref()
        .map(crate::ids::LaneName::as_str),
        Some("auth")
    );
}

#[test]
fn message_header_uses_recipient_channel_for_same_lane_fresh_pane() {
    let target = fresh_pane("codex", "terminal_9");
    let sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: None,
        profile: None,
        role: None,
        channel: Some(crate::ids::LaneName::dashed("bandwidth-profiling")),
    };

    let same_channel = recipient_channel(
        &target,
        None,
        Some(&crate::ids::LaneName::dashed("bandwidth-profiling")),
    );
    assert_eq!(
        message_header(&sender, &[], same_channel.as_ref()).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @claude\nContent:\n"
    );

    let cross_channel =
        recipient_channel(&target, None, Some(&crate::ids::LaneName::dashed("other")));
    assert_eq!(
        message_header(&sender, &[], cross_channel.as_ref()).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @claude#bandwidth-profiling\nContent:\n"
    );
}

#[test]
fn message_header_live_handle_disambiguates_same_kind_peers() {
    let mut snapshot = empty_snapshot();
    let mut one = agent("claude", "session-a", Some("main"), "terminal_1");
    one.name = Some("calm-fox".to_owned());
    one.kind_ordinal = Some(1);
    let mut two = agent("claude", "session-b", Some("main"), "terminal_2");
    two.name = Some("bright-lark".to_owned());
    two.kind_ordinal = Some(2);
    snapshot.agents = vec![one, two].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();
    let sender = crate::store::message::MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("bright-lark".to_owned()),
        profile: None,
        role: None,
        channel: Some(crate::ids::LaneName::dashed("root")),
    };

    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("root"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @bright-lark (claude)\nContent:\n"
    );
}

#[test]
fn message_header_falls_back_to_stored_identity_when_sender_is_absent() {
    let peers: Vec<&AgentState> = Vec::new();
    let mut sender = crate::store::message::MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("codex"),
        name: Some("lucid-atlas".to_owned()),
        profile: Some("reviewer".to_owned()),
        role: None,
        channel: Some(crate::ids::LaneName::dashed("docs")),
    };

    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("root"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas#docs (reviewer)\nContent:\n"
    );
    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("docs"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas (reviewer)\nContent:\n"
    );
    let MessageSender::Agent { channel, .. } = &mut sender else {
        unreachable!();
    };
    *channel = Some(crate::ids::LaneName::dashed("root"));
    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("docs"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas#root (reviewer)\nContent:\n"
    );
    let MessageSender::Agent { channel, .. } = &mut sender else {
        unreachable!();
    };
    *channel = Some(crate::ids::LaneName::dashed("project"));
    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("docs"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas#project (reviewer)\nContent:\n",
        "project directory name is treated as an ordinary lane, not trunk"
    );
    assert_eq!(
        message_header(
            &sender,
            &peers,
            Some(&crate::ids::LaneName::dashed("project"))
        )
        .unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas (reviewer)\nContent:\n"
    );
}

#[test]
fn message_header_omits_redundant_team_profile() {
    let mut live = agent("claude", "session-sender", Some("docs"), "terminal_1");
    live.name = Some("calm-fox".to_owned());
    live.role = Some("planner".to_owned());
    live.profile = Some("recon.planner".to_owned());
    let sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: live.name.clone(),
        profile: live.profile.clone(),
        role: live.role.clone(),
        channel: Some(crate::ids::LaneName::dashed("docs")),
    };

    for peers in [vec![], vec![&live]] {
        for (channel, handle) in [("docs", "@planner"), (LaneName::TRUNK, "@planner#docs")] {
            let header = message_header(
                &sender,
                &peers,
                Some(&crate::ids::LaneName::dashed(channel)),
            )
            .unwrap();
            assert_eq!(
                header,
                format!("Type: AGENT_MESSAGE\nFrom: {handle}\nContent:\n")
            );
            assert_eq!(
                parse_message_header(&(header + "hello")),
                Some((HeaderKind::Agent, handle.to_owned(), "hello".to_owned()))
            );
        }
    }
}

#[test]
fn message_header_uses_live_petname_and_profile_label() {
    let mut snapshot = empty_snapshot();
    let mut other_planner = agent("claude", "session-other", Some("auth"), "terminal_2");
    other_planner.name = Some("bright-lark".to_owned());
    other_planner.profile = Some("planner".to_owned());
    let mut live = agent("claude", "session-sender", Some("auth"), "terminal_1");
    live.name = Some("calm-fox".to_owned());
    live.profile = Some("planner".to_owned());
    snapshot.agents = vec![other_planner, live].into();
    let peers: Vec<&AgentState> = snapshot.agents.iter().collect();
    let sender = crate::store::message::MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("calm-fox".to_owned()),
        profile: Some("stale-profile".to_owned()),
        role: None,
        channel: Some(crate::ids::LaneName::dashed("auth")),
    };

    assert_eq!(
        message_header(&sender, &peers, Some(&crate::ids::LaneName::dashed("auth"))).unwrap(),
        "Type: AGENT_MESSAGE\nFrom: @calm-fox (planner)\nContent:\n"
    );
}

#[test]
fn pane_binding_distinguishes_exact_provisional_and_lazy_targets() {
    let mut snapshot = empty_snapshot();
    let exact = agent("codex", "session-exact", Some("auth"), "terminal_1");
    let mut provisional = agent("claude", "launch_pending", Some("docs"), "terminal_2");
    provisional.name = Some("fresh-launch".to_owned());
    snapshot.agents = vec![exact, provisional].into();

    let exact_pane = bound_pane("codex", 1, "exact", "session-exact", "auth", "terminal_1");
    let provisional_pane = lazy_pane("claude", "/repo/docs", "terminal_2");
    let lazy = lazy_pane("codex", "/repo/other", "terminal_3");

    let binding = pane_binding(&snapshot, &exact_pane).unwrap();
    assert_eq!(
        binding.exact_agent.map(|agent| agent.agent_id.as_str()),
        Some("session-exact")
    );

    let binding = pane_binding(&snapshot, &provisional_pane).unwrap();
    assert_eq!(
        binding.agent.map(|agent| agent.agent_id.as_str()),
        Some("launch_pending")
    );
    assert!(binding.exact_agent.is_none());

    let binding = pane_binding(&snapshot, &lazy).unwrap();
    assert!(binding.agent.is_none());
}

#[test]
fn pane_binding_rejects_wrong_channel_and_stale_panes() {
    let mut snapshot = empty_snapshot();
    let provisional = agent("claude", "launch_pending", Some("docs"), "terminal_1");
    snapshot.agents = vec![provisional].into();

    let wrong_channel = lazy_pane("claude", "/repo/auth", "terminal_1");
    assert!(
        pane_binding(&snapshot, &wrong_channel)
            .unwrap()
            .agent
            .is_none()
    );

    let stale = bound_pane("claude", 1, "stale", "session-gone", "docs", "terminal_2");
    assert!(pane_binding(&snapshot, &stale).is_none());

    let matching = lazy_pane("claude", "/repo/docs", "terminal_3");
    snapshot.agent_panes = vec![wrong_channel, stale, matching.clone()].into();
    assert_eq!(
        bind_agent(&snapshot, &snapshot.agents[0]).map(|binding| &binding.pane.pane_id),
        Some(&matching.pane_id),
        "provisional card without its own stamped pane binds its lane's first pane"
    );

    let own = bound_pane("claude", 1, "own", "launch_pending", "docs", "terminal_4");
    snapshot.agent_panes = vec![matching, own.clone()].into();
    assert_eq!(
        bind_agent(&snapshot, &snapshot.agents[0]).map(|binding| &binding.pane.pane_id),
        Some(&own.pane_id),
        "a pane stamped with the card's id beats an earlier sessionless pane"
    );
}

#[test]
fn create_mention_extracts_type_handles_but_not_panes_or_broadcast() {
    let create = create_mention("@planner#auth", None, None)
        .unwrap()
        .expect("creatable mention");
    assert_eq!(create.selector, "planner");
    assert_eq!(create.channel.as_deref(), Some("auth"));
    let create = create_mention("@codex", None, Some("root"))
        .unwrap()
        .expect("creatable mention");
    assert_eq!(create.selector, "codex");
    assert_eq!(create.channel.as_deref(), Some("root"));
    let create = create_mention("@claude-2", None, Some("root"))
        .unwrap()
        .expect("instance handle returns its selector for CLI refusal");
    assert_eq!(create.selector, "claude-2");
    assert!(create_mention("tmux:%1", None, None).unwrap().is_none());
    assert!(
        create_mention("@all", None, Some("root"))
            .unwrap()
            .is_none()
    );
}

fn empty_snapshot() -> SidebarSnapshot {
    SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        Vec::new(),
        Timestamp::now(),
    )
}

fn agent(kind: &str, id: &str, branch: Option<&str>, raw_pane: &str) -> AgentState {
    let mut agent = crate::sidebar::test_support::root_agent(kind, id, None);
    agent.name = None;
    agent.kind_ordinal = None;
    agent.status = AgentStatus::Idle;
    agent.pane = Some(PaneRef::from_id(PaneId::from_parts(
        MuxName::Zellij,
        raw_pane,
    )));
    agent.worktree_path = branch.map(|branch| format!("/repo/{branch}"));
    agent.worktree_branch = branch.map(ToOwned::to_owned);
    agent.lane = agent.worktree_path.as_deref().map(checkout_lane);
    agent
}

fn checkout_lane(path: &str) -> Lane {
    let home = if path.ends_with("/main") {
        LaneHome::Trunk
    } else {
        LaneHome::Worktree
    };
    Lane::own(home, path)
}

fn at_trunk(row: &mut AgentState) {
    let path = row
        .worktree_path
        .clone()
        .unwrap_or_else(|| "/repo".to_owned());
    row.lane = Some(Lane::own(LaneHome::Trunk, path));
    row.root_lane = true;
}

fn in_lane(row: &mut AgentState, name: &str) {
    let home = row
        .lane
        .take()
        .unwrap_or_else(|| Lane::own(LaneHome::Trunk, "/repo"));
    row.lane = Some(home.named(name.parse().expect("lane name")));
    row.channel = Some(name.to_owned());
    row.root_lane = false;
}

fn lazy_pane(kind: &str, worktree_path: &str, raw_pane: &str) -> PaneAgent {
    PaneAgent {
        checkout: None,
        root_lane: false,
        lane: Some(checkout_lane(worktree_path)),
        kind: AgentKind::new_unchecked(kind),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: None,
        pane_id: PaneId::from_parts(MuxName::Zellij, raw_pane),
        pane_pid: None,
        worktree_path: Some(worktree_path.to_owned()),
        worktree_branch: None,
    }
}

fn fresh_pane(kind: &str, raw_pane: &str) -> PaneAgent {
    PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: AgentKind::new_unchecked(kind),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: None,
        pane_id: PaneId::from_parts(MuxName::Zellij, raw_pane),
        pane_pid: None,
        worktree_path: None,
        worktree_branch: None,
    }
}

fn bound_pane(
    kind: &str,
    ordinal: u32,
    name: &str,
    session: &str,
    branch: &str,
    raw_pane: &str,
) -> PaneAgent {
    PaneAgent {
        checkout: None,
        root_lane: false,
        lane: Some(checkout_lane(&format!("/repo/{branch}"))),
        kind: AgentKind::new_unchecked(kind),
        kind_ordinal: Some(ordinal),
        name: Some(name.to_owned()),
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(AgentSessionId::from(session)),
        pane_id: PaneId::from_parts(MuxName::Zellij, raw_pane),
        pane_pid: None,
        worktree_path: Some(format!("/repo/{branch}")),
        worktree_branch: Some(branch.to_owned()),
    }
}

#[test]
fn at_kind_matches_a_lazy_agent_pane() {
    let mut snapshot = empty_snapshot();
    snapshot.agent_panes = vec![lazy_pane("codex", "/repo/shimmer-effect", "terminal_170")].into();

    let targets =
        resolve_targets(&snapshot, "@codex", None, &context(Some("shimmer-effect"))).unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].kind.as_str(), "codex");
    assert_eq!(targets[0].agent_id, None);
    assert_eq!(targets[0].pane_id.to_string(), "zellij:terminal_170");
}

#[test]
fn lazy_panes_skip_ordinal_pet_name_and_session_selectors() {
    let mut snapshot = empty_snapshot();
    snapshot.agent_panes = vec![lazy_pane("codex", "/repo/shimmer-effect", "terminal_170")].into();

    assert!(matches!(
        resolve_targets(
            &snapshot,
            "@codex-1",
            None,
            &context(Some("shimmer-effect"))
        ),
        Err(TargetErr::NoMatch { .. }) | Err(TargetErr::NoMatchInChannel { .. })
    ));
    assert!(matches!(
        resolve_targets(
            &snapshot,
            "@swift-otter",
            None,
            &context(Some("shimmer-effect"))
        ),
        Err(TargetErr::NoMatch { .. })
    ));
}

#[test]
fn bound_pane_reaches_its_producer_bound_pane_by_petname_and_ordinal() {
    let mut snapshot = empty_snapshot();
    snapshot.agent_panes = vec![bound_pane(
        "codex",
        1,
        "swift-otter",
        "session-x",
        "shimmer-effect",
        "terminal_5",
    )]
    .into();

    for raw in ["@swift-otter", "@codex-1", "@session-x"] {
        let targets =
            resolve_targets(&snapshot, raw, None, &context(Some("shimmer-effect"))).unwrap();
        assert_eq!(targets.len(), 1, "{raw}");
        assert_eq!(targets[0].pane_id.to_string(), "zellij:terminal_5", "{raw}");
        assert_eq!(
            targets[0].agent_id.as_ref().map(AgentSessionId::as_str),
            Some("session-x"),
            "{raw}"
        );
    }
}

#[test]
fn management_resolution_never_sees_agent_panes() {
    let mut snapshot = empty_snapshot();
    snapshot.agent_panes = vec![lazy_pane("codex", "/repo/shimmer-effect", "terminal_170")].into();

    assert!(matches!(
        resolve_many(&snapshot, "@codex", None, &context(Some("shimmer-effect"))),
        Err(TargetErr::NoMatch { .. }) | Err(TargetErr::NoMatchInChannel { .. })
    ));
}

#[test]
fn at_all_fans_to_in_channel_panes_only() {
    let mut snapshot = empty_snapshot();
    snapshot.agent_panes = vec![
        bound_pane(
            "claude",
            1,
            "calm-fox",
            "session-c",
            "shimmer-effect",
            "terminal_1",
        ),
        lazy_pane("codex", "/repo/shimmer-effect", "terminal_170"),
        lazy_pane("codex", "/repo/other", "terminal_9"),
    ]
    .into();

    let kinds: Vec<String> =
        resolve_targets(&snapshot, "@all", None, &context(Some("shimmer-effect")))
            .unwrap()
            .iter()
            .map(|target| target.kind.to_string())
            .collect();
    assert_eq!(kinds.len(), 2);
    assert!(kinds.contains(&"claude".to_owned()));
    assert!(kinds.contains(&"codex".to_owned()));
}

#[test]
fn team_cohorts_group_live_root_members_by_team_and_lane() {
    let mut planner = agent("claude", "planner", Some("auth"), "terminal_1");
    planner.team = Some("forge".to_owned());
    in_lane(&mut planner, "auth");
    let mut coder = agent("codex", "coder", Some("auth"), "terminal_2");
    coder.team = Some("forge".to_owned());
    in_lane(&mut coder, "auth");
    let mut docs = agent("codex", "docs", Some("docs"), "terminal_3");
    docs.team = Some("forge".to_owned());
    in_lane(&mut docs, "docs");
    let mut child = agent("codex", "child", Some("auth"), "terminal_4");
    child.team = Some("forge".to_owned());
    child.parent_agent_id = Some(planner.agent_id.clone());
    let mut launched = agent("codex", "launched", Some("auth"), "terminal_6");
    launched.team = Some("forge".to_owned());
    in_lane(&mut launched, "auth");
    launched.parent_agent_id = Some(planner.agent_id.clone());
    launched.parent_agent_kind = Some(planner.kind.clone());
    launched.launch_depth = Some(1);
    let mut ended = agent("codex", "ended", Some("auth"), "terminal_5");
    ended.team = Some("forge".to_owned());
    ended.ended_at = Some(Timestamp::UNIX_EPOCH);

    let agents = [planner, coder, docs, child, launched, ended];
    let cohorts = team_cohorts(&agents);

    assert_eq!(cohorts.len(), 2);
    assert_eq!(
        cohorts
            .iter()
            .map(|cohort| (cohort.team(), cohort.channel(), cohort.members.len()))
            .collect::<Vec<_>>(),
        vec![("forge", "auth", 3), ("forge", "docs", 1)]
    );
}

#[test]
fn focus_member_ranks_actionable_members_then_the_leader_then_the_first() {
    let member = |id: &str, role: &str, status: AgentStatus| {
        let mut agent = agent("codex", id, Some("docs"), id);
        agent.team = Some("forge".to_owned());
        agent.channel = Some("docs".to_owned());
        agent.role = Some(role.to_owned());
        agent.status = status;
        agent
    };
    let focus = |agents: &[AgentState], leader: Option<&str>| {
        let scores = HashMap::from([("asking", 10), ("urgent", 50)]);
        let cohorts = team_cohorts(agents);
        let [cohort] = cohorts.as_slice() else {
            panic!("one cohort");
        };
        cohort
            .focus_member(leader, &scores, Timestamp::UNIX_EPOCH)
            .agent_id
            .to_string()
    };
    let asking = member("asking", "coder", AgentStatus::Waiting);
    let urgent = member("urgent", "reviewer", AgentStatus::Failed);
    let first = member("first", "scout", AgentStatus::Idle);
    let lead = member("lead", "planner", AgentStatus::Idle);

    assert_eq!(
        focus(&[asking.clone(), urgent, first.clone()], Some("planner")),
        "urgent",
        "the actionable member with the highest score wins over the leader"
    );
    assert_eq!(
        focus(&[first.clone(), lead.clone()], Some("planner")),
        "lead",
        "with nothing actionable, the leader role"
    );
    assert_eq!(
        focus(&[first.clone(), lead], None),
        focus(std::slice::from_ref(&first), None),
        "without a leader, the first member"
    );
    assert_eq!(focus(&[first], Some("absent")), "first");
}

#[test]
fn team_cohorts_keep_only_the_owner_of_an_inherited_launch_identity() {
    let mut rested = agent("codex", "conversation-a", Some("auth"), "terminal_1");
    rested.launch_id = Some(AgentSessionId::from("launch_coder"));
    rested.team = Some("forge".to_owned());
    rested.role = Some("coder".to_owned());
    in_lane(&mut rested, "auth");
    rested.origin = Some(crate::agents::SessionOrigin::Fresh);
    rested.status = AgentStatus::Success;
    rested.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "conversation-a",
        42,
        Some("agent-start".to_owned()),
    ));
    let mut successor = agent("codex", "conversation-b", Some("auth"), "terminal_1");
    successor.launch_id = Some(AgentSessionId::from("launch_coder"));
    successor.team = Some("forge".to_owned());
    successor.role = Some("coder".to_owned());
    in_lane(&mut successor, "auth");
    successor.origin = Some(crate::agents::SessionOrigin::Fresh);
    successor.status = AgentStatus::Running;
    successor.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "conversation-b",
        42,
        Some("agent-start".to_owned()),
    ));
    let agents = [rested, successor];

    let cohorts = team_cohorts(&agents);

    assert_eq!(cohorts.len(), 1);
    assert_eq!(cohorts[0].members.len(), 1);
    assert_eq!(cohorts[0].members[0].agent_id.as_str(), "conversation-b");
    assert_eq!(
        agent_handle(cohorts[0].members[0], &cohorts[0].members, false),
        "@coder"
    );
}

#[test]
fn launch_role_follows_the_current_conversation_without_a_pane_frame() {
    let mut primary = agent("codex", "primary", Some("auth"), "terminal_1");
    primary.launch_id = Some(AgentSessionId::from("launch_coder"));
    primary.name = Some("primary-card".to_owned());
    primary.role = Some("coder".to_owned());
    primary.team = Some("forge".to_owned());
    primary.status = AgentStatus::Success;
    primary.last_activity = Timestamp::from_second(1_000).unwrap();
    primary.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "primary",
        42,
        Some("agent-start".to_owned()),
    ));
    let mut fork = agent("codex", "fork", Some("auth"), "terminal_1");
    fork.launch_id = Some(AgentSessionId::from("launch_coder"));
    fork.name = Some("fork-card".to_owned());
    fork.role = Some("coder".to_owned());
    fork.team = Some("forge".to_owned());
    fork.status = AgentStatus::Success;
    fork.last_activity = Timestamp::from_second(2_000).unwrap();
    fork.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "fork",
        42,
        Some("agent-start".to_owned()),
    ));
    let mut snapshot = empty_snapshot();
    snapshot.agents = vec![primary.clone(), fork.clone()].into();

    let resolved = resolve_one(&snapshot, "@coder", None, &context(Some("auth"))).unwrap();
    assert_eq!(resolved.agent_id.as_str(), "fork");
    assert_eq!(addressable_agents(&snapshot).len(), 2);
    assert_eq!(
        resolve_one(&snapshot, "@primary-card", None, &context(Some("auth")))
            .unwrap()
            .agent_id
            .as_str(),
        "primary"
    );
    assert_eq!(
        resolve_one(&snapshot, "@primary", None, &context(Some("auth")))
            .unwrap()
            .agent_id
            .as_str(),
        "primary"
    );
    let peers = snapshot.root_agents().collect::<Vec<_>>();
    assert_eq!(
        agent_handle(&snapshot.agents[0], &peers, false),
        "@primary-card"
    );
    assert_eq!(agent_handle(&snapshot.agents[1], &peers, false), "@coder");

    primary.status = AgentStatus::Running;
    primary.last_activity = Timestamp::from_second(3_000).unwrap();
    snapshot.agents = vec![primary, fork].into();
    let resolved = resolve_one(&snapshot, "@coder", None, &context(Some("auth"))).unwrap();
    assert_eq!(resolved.agent_id.as_str(), "primary");
}

#[test]
fn closed_launch_keeps_its_role_handle_and_pane_address() {
    let owner = |session: &str| {
        crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            session,
            42,
            Some("agent-start".to_owned()),
        )
    };
    let mut older = agent("codex", "older", Some("auth"), "terminal_1");
    older.launch_id = Some(AgentSessionId::from("launch_coder"));
    older.role = Some("coder".to_owned());
    older.status = AgentStatus::Success;
    older.ended_at = Some(Timestamp::from_second(1_000).unwrap());
    older.last_activity = Timestamp::from_second(1_000).unwrap();
    older.runtime_owner = Some(owner("older"));
    let mut latest = agent("codex", "latest", Some("auth"), "terminal_1");
    latest.launch_id = Some(AgentSessionId::from("launch_coder"));
    latest.role = Some("coder".to_owned());
    latest.status = AgentStatus::Success;
    latest.ended_at = Some(Timestamp::from_second(2_000).unwrap());
    latest.last_activity = Timestamp::from_second(2_000).unwrap();
    latest.runtime_owner = Some(owner("latest"));
    let mut snapshot = empty_snapshot();
    snapshot.agents = vec![older, latest].into();

    assert_eq!(
        resolve_one(&snapshot, "@coder", None, &context(Some("auth")))
            .unwrap()
            .agent_id
            .as_str(),
        "latest"
    );
    assert_eq!(
        resolve_one(&snapshot, "zellij:terminal_1", None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "latest"
    );
    let peers = snapshot.root_agents().collect::<Vec<_>>();
    assert_eq!(agent_handle(&snapshot.agents[1], &peers, false), "@coder");
}

#[test]
fn ordinal_fallback_does_not_widen_launch_delivery_tiers() {
    let owner = |session: &str| {
        crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            session,
            42,
            Some("agent-start".to_owned()),
        )
    };
    let mut sibling = agent("codex", "sibling", Some("auth"), "terminal_1");
    sibling.launch_id = Some(AgentSessionId::from("launch_coder"));
    sibling.role = Some("coder".to_owned());
    sibling.kind_ordinal = Some(1);
    sibling.status = AgentStatus::Success;
    sibling.runtime_owner = Some(owner("sibling"));
    let mut occupant = agent("codex", "occupant", Some("auth"), "terminal_1");
    occupant.launch_id = Some(AgentSessionId::from("launch_coder"));
    occupant.role = Some("coder".to_owned());
    occupant.kind_ordinal = Some(2);
    occupant.status = AgentStatus::Running;
    occupant.runtime_owner = Some(owner("occupant"));
    let mut snapshot = empty_snapshot();
    snapshot.agents = vec![sibling, occupant].into();

    assert_eq!(
        resolve_one(&snapshot, "@codex-1", None, &context(Some("auth")))
            .unwrap()
            .agent_id
            .as_str(),
        "sibling"
    );
    assert_eq!(
        resolve_many(&snapshot, "@all", None, &context(Some("auth")))
            .unwrap()
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["occupant"]
    );
    assert_eq!(
        resolve_many(&snapshot, "@coder", None, &context(Some("auth")))
            .unwrap()
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["occupant"]
    );
}

#[test]
fn launch_groups_separate_relaunched_processes_reusing_an_id() {
    let mut crashed = agent("codex", "crashed", Some("auth"), "terminal_1");
    crashed.launch_id = Some(AgentSessionId::from("launch_coder"));
    crashed.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "crashed",
        41,
        Some("old-start".to_owned()),
    ));
    let mut relaunched = agent("codex", "relaunched", Some("auth"), "terminal_1");
    relaunched.launch_id = Some(AgentSessionId::from("launch_coder"));
    relaunched.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "relaunched",
        42,
        Some("new-start".to_owned()),
    ));

    let agents = [crashed, relaunched];
    let groups = launch_groups(agents.iter());

    assert_eq!(groups.len(), 2);
    assert!(groups.iter().all(|group| group.len() == 1));
}

#[test]
fn a_reused_roster_answers_every_lookup_as_a_fresh_one_does() {
    let lead = agent("claude", "lead", Some("feat-x"), "terminal_1");
    let twin = agent("claude", "twin", Some("feat-x"), "terminal_2");
    let elsewhere = agent("claude", "elsewhere", Some("other"), "terminal_3");
    let loose = agent("claude", "loose", None, "terminal_4");
    let mut first = agent("codex", "first", Some("feat-x"), "terminal_5");
    first.launch_id = Some("launch-codex".into());
    let mut second = first.clone();
    second.agent_id = "second".into();
    second.launch_id = Some("launch-codex".into());
    let mut adopted = agent("codex", "adopted", Some("feat-x"), "terminal_6");
    adopted.parent_agent_id = Some("launch-codex".into());
    adopted.parent_agent_kind = Some(first.kind.clone());
    adopted.launch_depth = Some(1);
    let snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/rimz-target-test")),
        vec![lead, twin, elsewhere, loose, first, second, adopted],
        Timestamp::now(),
    );
    let fixed = [
        "@claude",
        "@claude#feat-x",
        "@claude#other",
        "@codex",
        "@first",
    ];

    for reader in [
        context(Some("feat-x")),
        context(Some("other")),
        context(None),
    ] {
        let reused = Roster::of(&snapshot);
        let mut addresses = fixed.map(str::to_owned).to_vec();
        for agent in snapshot.agents.iter() {
            let address = reused.paste_address(agent, &reader);
            assert_eq!(address, Roster::of(&snapshot).paste_address(agent, &reader));
            addresses.push(address);
        }
        for address in addresses {
            let ids = |found: Result<Vec<&AgentState>, TargetErr>| {
                found
                    .map(|found| {
                        found
                            .iter()
                            .map(|agent| agent.agent_id.clone())
                            .collect::<Vec<_>>()
                    })
                    .map_err(|err| err.to_string())
            };
            assert_eq!(
                ids(reused.resolve_many(&address, None, &reader)),
                ids(resolve_many(&snapshot, &address, None, &reader)),
                "{address}"
            );
        }
    }
}

#[test]
fn launch_groups_join_the_first_matching_group_of_their_own_launch_in_order() {
    let owned = |id: &str, launch: Option<&str>, owner: &str, pid: u32| {
        let mut row = agent("codex", id, Some("auth"), "terminal_1");
        row.launch_id = launch.map(AgentSessionId::from);
        row.runtime_owner = Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            owner,
            pid,
            Some(format!("{owner}-start")),
        ));
        row
    };
    let mut provider = owned("provider", Some("launch_a"), "first", 41);
    provider.parent_agent_id = Some("first".into());
    let agents = [
        owned("a-first", Some("launch_a"), "first", 41),
        owned("b-only", Some("launch_b"), "other", 43),
        owned("unstamped", None, "first", 41),
        owned("a-relaunch", Some("launch_a"), "second", 42),
        owned("a-first-again", Some("launch_a"), "first", 41),
        provider,
        owned("unstamped-twin", None, "first", 41),
        owned("a-relaunch-again", Some("launch_a"), "second", 42),
    ];

    let groups = launch_groups(agents.iter())
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .map(|agent| agent.agent_id.as_str())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    assert_eq!(
        groups,
        [
            vec!["a-first", "a-first-again"],
            vec!["b-only"],
            vec!["unstamped"],
            vec!["a-relaunch", "a-relaunch-again"],
            vec!["unstamped-twin"],
        ]
    );
}

#[test]
fn launched_children_matches_a_parent_that_adopted_its_provider_session() {
    let mut parent = agent("codex", "provider-parent", None, "terminal_1");
    parent.launch_id = Some("launch-parent".into());
    let mut child = agent("codex", "provider-child", None, "terminal_2");
    child.parent_agent_id = Some("launch-parent".into());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    let agents = [parent.clone(), child.clone()];

    let children = launched_children(&agents, &parent);

    assert_eq!(children.len(), 1);
    assert_eq!(children[0].agent_id, child.agent_id);
}

#[test]
fn launched_children_excludes_peers_and_team_seats() {
    let mut launcher = agent("codex", "provider-launcher", None, "terminal_1");
    launcher.launch_id = Some("launch-launcher".into());
    let mut child = agent("claude", "child", None, "terminal_2");
    child.parent_agent_id = Some("launch-launcher".into());
    child.parent_agent_kind = Some(launcher.kind.clone());
    child.launch_depth = Some(1);
    let mut peer = agent("claude", "peer", None, "terminal_3");
    peer.launch_depth = Some(1);
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: launcher.kind.clone(),
        agent_id: "launch-launcher".into(),
    });
    let mut foreign = peer.clone();
    foreign.agent_id = "foreign-peer".into();
    foreign.launched_by = Some(crate::agents::LaunchedBy {
        kind: launcher.kind.clone(),
        agent_id: "someone-else".into(),
    });
    let mut seat = peer.clone();
    seat.agent_id = "team-seat".into();
    seat.team = Some("forge".into());
    let agents = [launcher.clone(), child, peer, foreign, seat];

    let children = launched_children(&agents, &launcher)
        .into_iter()
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(children, ["child"]);
}

#[test]
fn launched_parent_matches_the_adopted_launch_id() {
    let mut parent = agent("codex", "provider-parent", None, "terminal_1");
    parent.launch_id = Some("launch-parent".into());
    let mut child = agent("claude", "child", None, "terminal_2");
    child.parent_agent_id = Some("launch-parent".into());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    let mut orphan = child.clone();
    orphan.parent_agent_id = Some("missing-parent".into());
    let agents = [parent.clone(), child.clone(), orphan.clone()];

    assert_eq!(
        launched_parent(&agents, &child).map(|agent| &agent.agent_id),
        Some(&parent.agent_id)
    );
    assert!(launched_parent(&agents, &orphan).is_none());
}

#[test]
fn parent_launch_selects_the_live_occupant_and_keeps_legacy_children() {
    let mut old = agent("codex", "a-old", None, "terminal_1");
    old.launch_id = Some("launch-parent".into());
    old.ended_at = Some(Timestamp::from_second(1_000).unwrap());
    old.last_activity = Timestamp::from_second(1_000).unwrap();
    let mut new = old.clone();
    new.agent_id = "z-new".into();
    new.ended_at = None;
    new.last_activity = Timestamp::from_second(2_000).unwrap();
    let mut child = agent("claude", "child", None, "terminal_2");
    child.launch_depth = Some(1);
    child.parent_agent_kind = Some(old.kind.clone());
    child.parent_agent_id = Some("launch-parent".into());
    let mut legacy = child.clone();
    legacy.agent_id = "legacy-child".into();
    legacy.parent_agent_id = Some(old.agent_id.clone());
    let mut native = child.clone();
    native.agent_id = "native-child".into();
    native.launch_depth = None;
    let mut wrong_kind = child.clone();
    wrong_kind.agent_id = "wrong-kind".into();
    wrong_kind.parent_agent_kind = None;
    wrong_kind.parent_agent_id = Some(old.agent_id.clone());
    let mut agents = [old, new, child, legacy, native, wrong_kind];

    for id in ["launch-parent", "a-old", "z-new"] {
        assert_eq!(
            launch_row(&agents, &agents[0].kind, &AgentSessionId::from(id))
                .unwrap()
                .agent_id,
            "z-new"
        );
    }
    assert_eq!(launched_children(&agents, &agents[1]).len(), 2);
    assert_eq!(launched_children(&agents, &agents[0]).len(), 2);
    for child in &agents[2..4] {
        assert_eq!(launched_parent(&agents, child).unwrap().agent_id, "z-new");
    }
    assert!(launched_parent(&agents, &agents[4]).is_none());
    assert!(launched_parent(&agents, &agents[5]).is_none());
    assert!(launch_row(&agents, &agents[4].kind, &agents[4].agent_id).is_none());
    assert!(launch_row(&agents, &agents[0].kind, &AgentSessionId::from("unknown")).is_none());

    agents[1].ended_at = Some(Timestamp::from_second(2_100).unwrap());
    let parent = launched_parent(&agents, &agents[2]).unwrap();
    assert_eq!(parent.agent_id, "z-new");
    assert_eq!(parent.ended_at, agents[1].ended_at);
}

#[test]
fn launch_row_by_a_session_id_skips_a_prior_holder_of_its_launch() {
    let mut root = agent("claude", "sess-1", None, "terminal_1");
    root.ended_at = Some(Timestamp::from_second(1_000).unwrap());
    let mut clear = agent("claude", "sess-2", None, "terminal_1");
    clear.launch_id = Some("sess-1".into());
    clear.last_activity = Timestamp::from_second(2_000).unwrap();
    let mut rebound = agent("claude", "sess-rebound", None, "terminal_2");
    rebound.launch_id = Some("launch-new".into());
    rebound.prior_launch_ids = vec!["sess-1".into()];
    rebound.last_activity = Timestamp::from_second(3_000).unwrap();
    let agents = [root, clear, rebound];

    for id in ["sess-1", "sess-2"] {
        assert_eq!(
            launch_row(&agents, &agents[0].kind, &AgentSessionId::from(id))
                .unwrap()
                .agent_id,
            "sess-2",
            "asked by {id}"
        );
    }
    assert_eq!(
        launch_row(
            &agents,
            &agents[0].kind,
            &AgentSessionId::from("launch-new")
        )
        .unwrap()
        .agent_id,
        "sess-rebound"
    );
}

fn claimed_and_unclaimed_reviewers() -> (AgentState, AgentState) {
    let mut registered = agent(
        "claude",
        "76b7c2b6",
        Some("attribution-counts"),
        "terminal_65",
    );
    registered.name = Some("zesty-river".to_owned());
    registered.kind_ordinal = Some(85);
    registered.role = Some("reviewer".to_owned());
    registered.profile = Some("forge.reviewer".to_owned());
    in_lane(&mut registered, "attribution-counts");
    registered.launch_id = Some(AgentSessionId::from("launch_01a0bc87a5"));

    let mut unclaimed = agent(
        "claude",
        "launch_01a0bc81e1",
        Some("attribution-counts"),
        "terminal_0",
    );
    unclaimed.pane = None;
    unclaimed.runtime_owner = None;
    unclaimed.name = Some("expert-meter".to_owned());
    unclaimed.kind_ordinal = Some(76);
    unclaimed.role = Some("reviewer".to_owned());
    unclaimed.profile = Some("forge.reviewer".to_owned());
    in_lane(&mut unclaimed, "attribution-counts");
    unclaimed.launch_id = Some(AgentSessionId::from("launch_01a0bc81e1"));
    (registered, unclaimed)
}

#[test]
fn role_handle_survives_an_unclaimed_launch_card_in_the_lane() {
    let mut snapshot = empty_snapshot();
    let (registered, unclaimed) = claimed_and_unclaimed_reviewers();
    snapshot.agents = vec![registered, unclaimed].into();
    let peers = addressable_agents(&snapshot);

    for raw in ["@reviewer", "@reviewer#attribution-counts"] {
        let matched =
            resolve_many(&snapshot, raw, None, &context(Some("attribution-counts"))).unwrap();
        let ids: Vec<&str> = matched
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["76b7c2b6"],
            "{raw} reaches the claimed reviewer alone"
        );
    }

    let handles: Vec<String> = peers
        .iter()
        .map(|agent| agent_handle(agent, &peers, true))
        .collect();
    assert_eq!(
        handles,
        [
            "@reviewer#attribution-counts",
            "@expert-meter#attribution-counts"
        ]
    );
    for (agent, handle) in peers.iter().zip(&handles) {
        assert_eq!(
            resolve_one(&snapshot, handle, None, &context(None))
                .unwrap()
                .agent_id,
            agent.agent_id,
            "{handle} round-trips"
        );
    }

    for raw in ["@claude", "@all"] {
        assert_eq!(
            resolve_many(&snapshot, raw, None, &context(Some("attribution-counts")))
                .unwrap()
                .len(),
            2,
            "{raw} still fans out to both rows"
        );
    }
}

#[test]
fn a_role_with_no_claimed_holder_keeps_every_match() {
    let mut snapshot = empty_snapshot();
    let (_, unclaimed) = claimed_and_unclaimed_reviewers();
    snapshot.agents = vec![unclaimed.clone()].into();
    assert_eq!(
        resolve_one(
            &snapshot,
            "@reviewer",
            None,
            &context(Some("attribution-counts"))
        )
        .unwrap()
        .agent_id
        .as_str(),
        "launch_01a0bc81e1",
        "a lone starting card still answers to its role"
    );

    let mut second = unclaimed.clone();
    second.agent_id = AgentSessionId::from("launch_01a0bc81e2");
    second.launch_id = Some(AgentSessionId::from("launch_01a0bc81e2"));
    second.kind_ordinal = Some(77);
    second.name = Some("keen-lantern".to_owned());
    snapshot.agents = vec![unclaimed, second].into();
    assert_eq!(
        resolve_many(
            &snapshot,
            "@reviewer",
            None,
            &context(Some("attribution-counts"))
        )
        .unwrap()
        .len(),
        2,
        "two unclaimed cards invent no winner"
    );
}

#[test]
fn a_bound_launch_card_still_rivals_a_registered_holder_of_the_role() {
    let mut snapshot = empty_snapshot();
    let (registered, mut bound) = claimed_and_unclaimed_reviewers();
    bound.pane = Some(PaneRef::from_id(PaneId::from_parts(
        MuxName::Zellij,
        "terminal_66",
    )));
    snapshot.agents = vec![registered, bound].into();

    assert_eq!(
        resolve_many(
            &snapshot,
            "@reviewer",
            None,
            &context(Some("attribution-counts"))
        )
        .unwrap()
        .len(),
        2
    );
    assert!(matches!(
        resolve_one(
            &snapshot,
            "@reviewer",
            None,
            &context(Some("attribution-counts"))
        ),
        Err(TargetErr::Ambiguous { .. })
    ));
}

#[test]
fn role_holders_pick_the_claimed_member_whatever_the_order() {
    let (registered, unclaimed) = claimed_and_unclaimed_reviewers();
    let members = vec![unclaimed, registered];

    assert_eq!(
        role_holders(&members, "reviewer")
            .iter()
            .map(|member| member.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["76b7c2b6"]
    );
    assert!(role_holders(&members, "coder").is_empty());
}

#[test]
fn the_yield_never_crosses_lanes() {
    let mut snapshot = empty_snapshot();
    let (registered, mut elsewhere) = claimed_and_unclaimed_reviewers();
    in_lane(&mut elsewhere, "other-lane");
    elsewhere.worktree_path = Some("/repo/other-lane".to_owned());
    snapshot.agents = vec![registered, elsewhere].into();

    assert_eq!(
        resolve_many(&snapshot, "@reviewer", None, &context(None))
            .unwrap()
            .len(),
        2,
        "with no channel in scope a claimed holder in one lane does not silence another lane's card"
    );
    assert!(matches!(
        resolve_one(&snapshot, "@reviewer", None, &context(None)),
        Err(TargetErr::Ambiguous { .. })
    ));

    let peers = addressable_agents(&snapshot);
    let handles: Vec<String> = peers
        .iter()
        .map(|agent| agent_handle(agent, &peers, true))
        .collect();
    assert_eq!(
        handles,
        ["@reviewer#attribution-counts", "@reviewer#other-lane"]
    );
    for (agent, handle) in peers.iter().zip(&handles) {
        assert_eq!(
            resolve_one(&snapshot, handle, None, &context(None))
                .unwrap()
                .agent_id,
            agent.agent_id,
            "{handle} round-trips"
        );
    }

    assert_eq!(
        resolve_many(
            &snapshot,
            "@reviewer",
            None,
            &context(Some("attribution-counts"))
        )
        .unwrap()
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>(),
        ["76b7c2b6"],
        "in one lane the claimed holder still wins"
    );
}

#[test]
fn the_lane_selector_reads_only_root_as_trunk_and_the_dashed_slash_form() {
    use crate::ids::{Lane, LaneHome};
    let trunk_results: Vec<_> = [
        None,
        Some(""),
        Some("root"),
        Some("main"),
        Some("design"),
        Some("feat/x"),
        Some("auth"),
        Some("checkout"),
        Some("/repo/checkout"),
    ]
    .into_iter()
    .map(|raw| (raw, LaneSelector::parse(raw).is_trunk()))
    .collect();
    assert_eq!(
        trunk_results,
        vec![
            (None, true),
            (Some(""), true),
            (Some("root"), true),
            (Some("main"), false),
            (Some("design"), false),
            (Some("feat/x"), false),
            (Some("auth"), false),
            (Some("checkout"), false),
            (Some("/repo/checkout"), false),
        ]
    );
    let row = |lane: Lane| {
        let mut row = agent("codex", "session", Some("checkout"), "terminal_1");
        row.worktree_path = Some(lane.path().to_owned());
        row.lane = Some(lane);
        row
    };
    let trunk = Lane::own(LaneHome::Trunk, "/repo/checkout");
    let own = row(trunk.clone());
    let main_named = row(trunk.clone().named("main".parse().unwrap()));
    let design = row(trunk.clone().named("design".parse().unwrap()));
    let docs = row(trunk.clone().named("docs".parse().unwrap()));
    let checkout = row(trunk.named("checkout".parse().unwrap()));
    let feat = row(Lane::own(
        LaneHome::Worktree,
        "/repo/.rimz/worktrees/feat-x",
    ));
    let lane = |raw: &str| LaneSelector::parse(Some(raw));
    assert!(agent_in_lane(&own, &lane("root")));
    assert!(!agent_in_lane(&own, &lane("main")));
    assert!(agent_in_lane(&main_named, &lane("main")));
    assert!(!agent_in_lane(&main_named, &lane("root")));
    assert!(!agent_in_lane(&design, &lane("root")));
    assert!(!agent_in_lane(&checkout, &lane("root")));
    for raw in ["main", "checkout", "/repo/checkout"] {
        assert!(!agent_in_lane(&own, &lane(raw)), "{raw}");
    }
    assert!(agent_in_lane(&checkout, &lane("checkout")));
    assert!(agent_in_lane(&design, &lane("design")));
    assert!(!agent_in_lane(&own, &lane("design")));
    assert!(!agent_in_lane(&docs, &lane("design")));
    assert!(agent_in_lane(&feat, &lane("feat/x")));
    assert!(agent_in_lane(&feat, &lane("feat-x")));
    assert!(!agent_in_lane(&feat, &lane("/repo/.rimz/worktrees/feat-x")));
    assert!(!agent_in_lane(&feat, &lane("design")));
}

#[test]
fn reconcile_reads_both_channels_through_the_lane_selector() {
    for (inline, flag) in [("root", "root"), ("main", "main"), ("feat/x", "feat-x")] {
        let raw = format!("@x#{inline}");
        assert_eq!(
            reconcile_channel(&raw, Some(inline), Some(flag), None),
            Ok(Some(inline.to_owned())),
            "{inline} {flag}"
        );
    }
    for flag in ["main", "docs", "checkout", "/repo/checkout"] {
        assert!(
            matches!(
                reconcile_channel("@x#root", Some("root"), Some(flag), None),
                Err(TargetErr::ChannelMismatch { .. })
            ),
            "{flag}"
        );
    }
}

#[test]
fn a_record_selector_holds_every_form_a_row_selector_holds() {
    let feat = LaneName::dashed("feat-x");
    for raw in ["feat-x", "feat/x"] {
        assert!(
            LaneSelector::parse(Some(raw)).holds_record(Some(&feat)),
            "{raw}"
        );
    }
    for raw in ["design", "/repo/.rimz/worktrees/feat-x"] {
        assert!(
            !LaneSelector::parse(Some(raw)).holds_record(Some(&feat)),
            "{raw}"
        );
    }
    let root = LaneName::dashed("root");
    let main = LaneName::dashed("main");
    let trunk = LaneSelector::parse(Some("root"));
    assert!(trunk.is_trunk());
    assert!(trunk.holds_record(Some(&root)));
    assert!(!trunk.holds_record(Some(&main)));
    assert!(!trunk.holds_record(Some(&LaneName::dashed("checkout"))));
    assert!(
        !trunk.holds_record(None),
        "a record with no lane is in no lane"
    );
    let main_selector = LaneSelector::parse(Some("main"));
    assert!(!main_selector.is_trunk());
    assert!(main_selector.holds_record(Some(&main)));
    assert!(!main_selector.holds_record(Some(&root)));
}

#[test]
fn a_typed_lane_with_a_second_hash_is_refused() {
    let snapshot = empty_snapshot();
    assert_eq!(
        resolve_one(&snapshot, "@claude#lane#part", None, &context(None)).map(|_| ()),
        Err(TargetErr::InvalidChannel {
            target: "@claude#lane#part".to_owned(),
            channel: "lane#part".to_owned(),
        })
    );
    assert!(matches!(
        create_mention("@claude#lane#part", None, None),
        Err(TargetErr::InvalidChannel { .. })
    ));
}

#[test]
fn replaced_row_yields_its_name_to_its_holder_while_keeping_session_id() {
    let cases = [
        ("real_explicit", "session-prior", true),
        ("real_minted", "session-prior", false),
        ("provisional_explicit", "launch_prior", true),
        ("provisional_minted", "launch_prior", false),
    ];
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (label, prior_id, name_explicit) in cases {
        let mut prior = agent("claude", prior_id, Some("auth"), "terminal_1");
        prior.launch_id = Some(AgentSessionId::from("launch_scout"));
        prior.epoch = 0;
        prior.launch_bound = true;
        prior.name = Some("scout".to_owned());
        prior.name_explicit = name_explicit;
        prior.kind_ordinal = Some(1);
        prior.ended_at = Some(Timestamp::from_second(1_000).unwrap());

        let mut holder = agent("claude", "session-holder", Some("auth"), "terminal_2");
        holder.launch_id = Some(AgentSessionId::from("launch_scout"));
        holder.epoch = 1;
        holder.launch_bound = true;
        holder.name = Some("scout".to_owned());
        holder.name_explicit = name_explicit;
        holder.kind_ordinal = Some(2);
        holder.ended_at = Some(Timestamp::from_second(2_000).unwrap());

        let (prior_replaced, holder_replaced) = {
            let holders = crate::agents::state::LaunchHolders::new([&prior, &holder]);
            (holders.replaced(&prior), holders.replaced(&holder))
        };
        prior.replaced = prior_replaced;
        holder.replaced = holder_replaced;
        assert!(prior.replaced, "{label}: prior must be marked replaced");
        assert!(!holder.replaced, "{label}: holder must not be replaced");

        let mut snapshot = empty_snapshot();
        snapshot.agents = vec![prior, holder].into();

        let by_name = resolve_one(&snapshot, "@scout", None, &context(Some("auth")))
            .map(|row| row.agent_id.to_string())
            .map_err(|err| err.to_string());
        let by_channel_name = resolve_one(&snapshot, "@scout#auth", None, &context(None))
            .map(|row| row.agent_id.to_string())
            .map_err(|err| err.to_string());
        let by_prior_id = resolve_one(&snapshot, &format!("@{prior_id}"), None, &context(None))
            .map(|row| row.agent_id.to_string())
            .map_err(|err| matches!(err, TargetErr::NoMatch { .. }));
        let prior_prefix = format!("@{}", &prior_id[..prior_id.len() - 3]);
        let by_prior_prefix = resolve_one(&snapshot, &prior_prefix, None, &context(Some("auth")))
            .map(|row| row.agent_id.to_string())
            .map_err(|err| matches!(err, TargetErr::NoMatch { .. }));

        results.push((
            label,
            by_name,
            by_channel_name,
            by_prior_id,
            by_prior_prefix,
        ));
        expected.push((
            label,
            Ok("session-holder".to_owned()),
            Ok("session-holder".to_owned()),
            if prior_id.starts_with("launch_") {
                Err(true)
            } else {
                Ok(prior_id.to_owned())
            },
            if prior_id.starts_with("launch_") {
                Err(true)
            } else {
                Ok(prior_id.to_owned())
            },
        ));
    }
    assert_eq!(results, expected);
}

fn team_agent(
    kind: &str,
    id: &str,
    channel: Option<&str>,
    pane: &str,
    team: &str,
    role: Option<&str>,
) -> AgentState {
    let mut row = agent(kind, id, channel, pane);
    row.team = Some(team.to_owned());
    row.role = role.map(str::to_owned);
    row
}

fn role_seat(role: &str) -> crate::config::effective::TeamLeaderSeat {
    crate::config::effective::TeamLeaderSeat::Role(role.to_owned())
}

fn ordinal_seat(label: &str, index: usize) -> crate::config::effective::TeamLeaderSeat {
    crate::config::effective::TeamLeaderSeat::Ordinal {
        label: label.to_owned(),
        index,
    }
}

#[test]
fn leader_grammar_is_single_agent_non_broadcast_non_create_and_never_matches_stored_name() {
    assert!(is_leader("@leader"));
    assert!(is_leader("leader"));
    assert!(is_leader("@leader#feat-x"));
    assert!(!is_leader("@coder"));
    assert!(!is_leader("tmux:%1"));
    assert!(!is_broadcast("@leader"));
    assert!(!is_broadcast("@leader#feat-x"));
    assert_eq!(create_mention("@leader", None, None), Ok(None));
    assert_eq!(create_mention("@leader#feat-x", None, None), Ok(None));
    assert_eq!(
        parse_selector("@leader#feat-x"),
        Ok(("leader".to_owned(), Some("feat-x".to_owned())))
    );

    let mut legacy = agent("claude", "sess-legacy", Some("feat"), "terminal_1");
    legacy.name = Some("leader".to_owned());
    legacy.name_explicit = true;
    let mut snapshot = empty_snapshot();
    snapshot.agents = vec![legacy].into();
    assert!(matches!(
        resolve_many(&snapshot, "@leader", None, &context(Some("feat"))),
        Err(TargetErr::NoMatchInChannel { .. } | TargetErr::NoMatch { .. })
    ));
    let peers = addressable_agents(&snapshot);
    assert_ne!(agent_handle(peers[0], &peers, false), "@leader");
}

#[test]
fn resolve_leader_finds_roled_roleless_and_molted_leaders() {
    let planner = team_agent(
        "claude",
        "sess-plan",
        Some("feat"),
        "terminal_1",
        "forge",
        Some("planner"),
    );
    let coder = team_agent(
        "codex",
        "sess-code",
        Some("feat"),
        "terminal_2",
        "forge",
        Some("coder"),
    );
    let mut snapshot = empty_snapshot();
    snapshot.agents = vec![planner, coder].into();
    let forge = role_seat("planner");

    for (raw, flag, ctx) in [
        ("@leader", None, context(Some("feat"))),
        ("@leader#feat", None, context(Some("other"))),
        ("@leader", Some("feat"), context(Some("other"))),
        ("@leader", None, context(None)),
    ] {
        let resolved = resolve_leader_with(&snapshot, raw, flag, &ctx, |_| Ok(Some(forge.clone())))
            .unwrap_or_else(|err| panic!("{raw} {flag:?} {ctx:?}: {err}"));
        assert_eq!(resolved.agent_id.as_str(), "sess-plan");
    }

    let mut old_leader = team_agent(
        "claude",
        "sess-old",
        Some("feat"),
        "terminal_1",
        "forge",
        Some("planner"),
    );
    old_leader.replaced = true;
    let mut unclaimed = team_agent(
        "claude",
        "sess-unclaimed",
        Some("feat"),
        "terminal_9",
        "forge",
        Some("planner"),
    );
    unclaimed.pane = None;
    unclaimed.agent_id = AgentSessionId::from("launch_unclaimed");
    let claimed = team_agent(
        "claude",
        "sess-new",
        Some("feat"),
        "terminal_3",
        "forge",
        Some("planner"),
    );
    snapshot.agents = vec![old_leader, unclaimed, claimed].into();
    let resolved = resolve_leader_with(&snapshot, "@leader", None, &context(Some("feat")), |_| {
        Ok(Some(forge.clone()))
    })
    .unwrap();
    assert_eq!(resolved.agent_id.as_str(), "sess-new");

    let mut peer_claude = team_agent(
        "claude",
        "sess-claude",
        Some("pair"),
        "terminal_1",
        "peer",
        None,
    );
    peer_claude.launch_ordinal = Some(0);
    let mut peer_codex = team_agent(
        "codex",
        "sess-codex",
        Some("pair"),
        "terminal_2",
        "peer",
        None,
    );
    peer_codex.launch_ordinal = Some(1);
    let mut peer_snapshot = empty_snapshot();
    peer_snapshot.agents = vec![peer_claude, peer_codex].into();
    let peer_seat = ordinal_seat("claude", 0);
    let resolved = resolve_leader_with(
        &peer_snapshot,
        "@leader",
        None,
        &context(Some("pair")),
        |_| Ok(Some(peer_seat.clone())),
    )
    .unwrap();
    assert_eq!(resolved.agent_id.as_str(), "sess-claude");

    let mut rerouted_a = team_agent(
        "codex",
        "sess-codex-0",
        Some("pair"),
        "terminal_1",
        "peer",
        None,
    );
    rerouted_a.launch_ordinal = Some(0);
    let mut rerouted_b = team_agent(
        "codex",
        "sess-codex-1",
        Some("pair"),
        "terminal_2",
        "peer",
        None,
    );
    rerouted_b.launch_ordinal = Some(1);
    let mut rerouted_codex = empty_snapshot();
    rerouted_codex.agents = vec![rerouted_a, rerouted_b].into();
    let resolved = resolve_leader_with(
        &rerouted_codex,
        "@leader",
        None,
        &context(Some("pair")),
        |_| Ok(Some(peer_seat.clone())),
    )
    .unwrap();
    assert_eq!(
        resolved.agent_id.as_str(),
        "sess-codex-0",
        "cell 0 leads even when --harness codex reroutes both cells"
    );

    let mut both_claude_a = team_agent(
        "claude",
        "sess-claude-0",
        Some("pair"),
        "terminal_1",
        "peer",
        None,
    );
    both_claude_a.launch_ordinal = Some(0);
    let mut both_claude_b = team_agent(
        "claude",
        "sess-claude-1",
        Some("pair"),
        "terminal_2",
        "peer",
        None,
    );
    both_claude_b.launch_ordinal = Some(1);
    let mut rerouted_claude = empty_snapshot();
    rerouted_claude.agents = vec![both_claude_a, both_claude_b].into();
    let resolved = resolve_leader_with(
        &rerouted_claude,
        "@leader",
        None,
        &context(Some("pair")),
        |_| Ok(Some(peer_seat.clone())),
    )
    .unwrap();
    assert_eq!(
        resolved.agent_id.as_str(),
        "sess-claude-0",
        "cell 0 leads even when --harness claude routes both cells"
    );

    let mut molted_old = team_agent(
        "claude",
        "sess-old-0",
        Some("pair"),
        "terminal_1",
        "peer",
        None,
    );
    molted_old.launch_ordinal = Some(0);
    molted_old.replaced = true;
    let mut molted_new = team_agent(
        "codex",
        "sess-molted-0",
        Some("pair"),
        "terminal_3",
        "peer",
        None,
    );
    molted_new.launch_ordinal = Some(0);
    let mut peer_member = team_agent(
        "codex",
        "sess-peer-1",
        Some("pair"),
        "terminal_2",
        "peer",
        None,
    );
    peer_member.launch_ordinal = Some(1);
    let mut molted_snapshot = empty_snapshot();
    molted_snapshot.agents = vec![molted_old, molted_new, peer_member].into();
    let resolved = resolve_leader_with(
        &molted_snapshot,
        "@leader",
        None,
        &context(Some("pair")),
        |_| Ok(Some(peer_seat.clone())),
    )
    .unwrap();
    assert_eq!(
        resolved.agent_id.as_str(),
        "sess-molted-0",
        "molt successor keeps launch_ordinal 0 and leads"
    );

    let mut bare = team_agent(
        "claude",
        "sess-bare",
        Some("pair"),
        "terminal_1",
        "duo",
        None,
    );
    bare.launch_ordinal = Some(0);
    let mut profiled = team_agent(
        "claude",
        "sess-writer",
        Some("pair"),
        "terminal_2",
        "duo",
        None,
    );
    profiled.profile = Some("writer".to_owned());
    profiled.launch_ordinal = Some(1);
    let mut duo_snapshot = empty_snapshot();
    duo_snapshot.agents = vec![bare, profiled].into();
    assert_eq!(
        resolve_leader_with(
            &duo_snapshot,
            "@leader",
            None,
            &context(Some("pair")),
            |_| Ok(Some(ordinal_seat("writer", 1)))
        )
        .unwrap()
        .agent_id
        .as_str(),
        "sess-writer"
    );
    assert_eq!(
        resolve_leader_with(
            &duo_snapshot,
            "@leader",
            None,
            &context(Some("pair")),
            |_| Ok(Some(ordinal_seat("claude", 0)))
        )
        .unwrap()
        .agent_id
        .as_str(),
        "sess-bare"
    );
}

#[test]
fn resolve_leader_returns_typed_refusals_with_fixes() {
    let forge = role_seat("planner");

    let empty = empty_snapshot();
    let err =
        resolve_leader_with(&empty, "@leader", None, &context(None), |_| Ok(None)).unwrap_err();
    assert!(matches!(err, TargetErr::NoTeamCohort { .. }), "{err:?}");
    assert!(err.is_leader_refusal());
    assert!(err.to_string().contains("rimz teams"), "{err}");

    let mut elsewhere = empty_snapshot();
    elsewhere.agents = vec![team_agent(
        "claude",
        "sess-b",
        Some("feat-b"),
        "terminal_1",
        "forge",
        Some("planner"),
    )]
    .into();
    let err = resolve_leader_with(
        &elsewhere,
        "@leader",
        None,
        &context(Some("feat-a")),
        |_| Ok(Some(forge.clone())),
    )
    .unwrap_err();
    assert!(matches!(err, TargetErr::NoTeamCohort { .. }), "{err:?}");
    assert!(err.to_string().contains("#feat-a"), "{err}");
    assert!(err.to_string().contains("@leader#feat-b"), "{err}");

    let mut shared_elsewhere = empty_snapshot();
    shared_elsewhere.agents = vec![
        team_agent(
            "claude",
            "sess-a",
            Some("other"),
            "terminal_1",
            "forge",
            Some("planner"),
        ),
        team_agent(
            "codex",
            "sess-b",
            Some("other"),
            "terminal_2",
            "recon",
            Some("scout"),
        ),
    ]
    .into();
    let err = resolve_leader_with(
        &shared_elsewhere,
        "@leader#empty",
        None,
        &context(None),
        |_| panic!("NoTeamCohort must not load team definitions"),
    )
    .unwrap_err();
    assert!(matches!(err, TargetErr::NoTeamCohort { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("@planner#other") && text.contains("@scout#other"),
        "{text}"
    );
    assert!(
        !text.contains("forge#other") && !text.contains("recon#other"),
        "elsewhere hint must list pasteable member handles, not team instances: {text}"
    );

    let mut multi_lane = empty_snapshot();
    multi_lane.agents = vec![
        team_agent(
            "claude",
            "sess-a",
            Some("feat-a"),
            "terminal_1",
            "forge",
            Some("planner"),
        ),
        team_agent(
            "claude",
            "sess-b",
            Some("feat-b"),
            "terminal_2",
            "recon",
            Some("scout"),
        ),
    ]
    .into();
    let err = resolve_leader_with(&multi_lane, "@leader", None, &context(None), |_| Ok(None))
        .unwrap_err();
    assert!(matches!(err, TargetErr::AmbiguousCohort { .. }), "{err:?}");
    assert!(err.is_leader_refusal());
    let text = err.to_string();
    assert!(
        text.contains("@leader#feat-a") && text.contains("@leader#feat-b"),
        "{text}"
    );

    let mut same_lane = empty_snapshot();
    same_lane.agents = vec![
        team_agent(
            "claude",
            "sess-a",
            Some("feat"),
            "terminal_1",
            "forge",
            Some("planner"),
        ),
        team_agent(
            "codex",
            "sess-b",
            Some("feat"),
            "terminal_2",
            "recon",
            Some("scout"),
        ),
    ]
    .into();
    let err = resolve_leader_with(&same_lane, "@leader#feat", None, &context(None), |_| {
        panic!("AmbiguousCohort must not load team definitions")
    })
    .unwrap_err();
    assert!(matches!(err, TargetErr::AmbiguousCohort { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("forge#feat")
            && text.contains("recon#feat")
            && text.contains("@planner#feat")
            && text.contains("@scout#feat"),
        "{text}"
    );

    let mut mixed_agents = same_lane.agents.as_ref().clone();
    mixed_agents.push(team_agent(
        "claude",
        "sess-c",
        Some("solo"),
        "terminal_3",
        "forge",
        Some("planner"),
    ));
    let mut mixed = empty_snapshot();
    mixed.agents = mixed_agents.into();
    let err = resolve_leader_with(&mixed, "@leader", None, &context(None), |_| {
        panic!("AmbiguousCohort must not load team definitions")
    })
    .unwrap_err();
    assert!(matches!(err, TargetErr::AmbiguousCohort { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("@planner#feat")
            && text.contains("@scout#feat")
            && text.contains("@leader#solo"),
        "unique lane suggests @leader#<lane> while shared lane names live members: {text}"
    );

    let mut one_cohort = empty_snapshot();
    one_cohort.agents = vec![team_agent(
        "codex",
        "sess-code",
        Some("feat"),
        "terminal_2",
        "forge",
        Some("coder"),
    )]
    .into();
    let err = resolve_leader_with(&one_cohort, "@leader", None, &context(Some("feat")), |_| {
        Ok(None)
    })
    .unwrap_err();
    assert!(
        matches!(err, TargetErr::TeamLeaderUnavailable { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("no longer configured"), "{err}");
    assert!(err.to_string().contains("@coder#feat"), "{err}");

    let err = resolve_leader_with(&one_cohort, "@leader", None, &context(Some("feat")), |_| {
        Err("bad yaml".to_owned())
    })
    .unwrap_err();
    assert!(
        matches!(err, TargetErr::TeamLeaderUnavailable { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("bad yaml"), "{err}");

    let err = resolve_leader_with(&one_cohort, "@leader", None, &context(Some("feat")), |_| {
        Ok(Some(forge.clone()))
    })
    .unwrap_err();
    assert!(matches!(err, TargetErr::LeaderNotLive { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("forge#feat")
            && text.contains("is not live; message a live member:")
            && text.contains("rimz message '@coder#feat' '<text>'"),
        "{text}"
    );

    let mut dup_a = team_agent(
        "claude",
        "sess-a",
        Some("feat"),
        "terminal_1",
        "forge",
        Some("planner"),
    );
    dup_a.name = Some("swift-otter".to_owned());
    let mut dup_b = team_agent(
        "claude",
        "sess-b",
        Some("feat"),
        "terminal_2",
        "forge",
        Some("planner"),
    );
    dup_b.name = Some("calm-pine".to_owned());
    let mut dup_snapshot = empty_snapshot();
    dup_snapshot.agents = vec![dup_a, dup_b].into();
    let err = resolve_leader_with(
        &dup_snapshot,
        "@leader",
        None,
        &context(Some("feat")),
        |_| Ok(Some(forge.clone())),
    )
    .unwrap_err();
    assert!(matches!(err, TargetErr::AmbiguousLeader { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("@swift-otter#feat") && text.contains("@calm-pine#feat"),
        "{text}"
    );
}

#[test]
fn replaced_only_name_does_not_fall_through_to_session_prefix() {
    for name_explicit in [true, false] {
        let mut prior = agent("claude", "prior-session", Some("auth"), "terminal_1");
        prior.name = Some("scout".to_owned());
        prior.name_explicit = name_explicit;
        prior.replaced = true;

        let mut other = agent("claude", "scout-999", Some("auth"), "terminal_2");
        other.name = Some("other".to_owned());
        other.name_explicit = false;
        other.profile = name_explicit.then(|| "scout".to_owned());

        let mut snapshot = empty_snapshot();
        snapshot.agents = vec![prior, other].into();

        let err = resolve_one(&snapshot, "@scout", None, &context(Some("auth"))).unwrap_err();
        assert!(
            matches!(err, TargetErr::NoMatch { .. }),
            "name_explicit={name_explicit}: expected NoMatch, got {err:?}"
        );
    }
}

#[test]
fn sender_label_precedence_and_redundancy() {
    let kind = AgentKind::new_unchecked("claude");
    for (handle, profile, expected) in [
        ("@writer", Some("planner"), Some("planner")),
        ("@planner#docs", Some("planner"), None),
        ("@planner", Some("recon.planner"), None),
        ("@planner#docs", Some("recon.planner"), None),
        ("@writer", Some("recon.planner"), Some("recon.planner")),
        ("@sub.planner", Some("recon.sub.planner"), None),
        (
            "@planner",
            Some("recon.sub.planner"),
            Some("recon.sub.planner"),
        ),
        ("@calm-fox", None, Some("claude")),
        ("@claude#docs", Some(""), None),
        ("@triager", Some("land~triager"), None),
        ("@calm-fox", Some("land~triager"), Some("triager")),
    ] {
        assert_eq!(sender_label(handle, profile, &kind), expected);
    }
}

#[test]
fn foreign_checkout_with_colon_in_name_round_trips_and_keeps_pane_grammar() {
    let mut snapshot = empty_snapshot();
    let mut foreign = agent("claude", "session-colon", None, "terminal_1");
    foreign.worktree_path = Some("/tmp/work:1".to_owned());
    foreign.lane = Some(Lane::own(LaneHome::Foreign, "/tmp/work:1"));
    snapshot.agents = vec![foreign].into();

    let peers = addressable_agents(&snapshot);
    let handle = agent_handle(peers[0], &peers, true);
    assert_eq!(handle, "@claude#work:1");
    assert_eq!(
        resolve_one(&snapshot, &handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-colon"
    );
    assert_eq!(
        paste_address(peers[0], &snapshot, &context(Some("other"))),
        "@claude#work:1"
    );
    assert_eq!(
        parse_selector("@claude#work:1").unwrap(),
        ("claude".to_owned(), Some("work:1".to_owned()))
    );
    assert!(is_broadcast("@all#work:1"));
    assert!(is_leader("@leader#work:1"));
    assert!(matches!(
        require_mention("claude#work:1"),
        Err(TargetErr::MissingSigil { .. })
    ));
    assert!(matches!(
        parse_target("@tmux:%1"),
        Err(TargetErr::InvalidPaneId(_))
    ));
    assert!(matches!(
        parse_target("foo:bar"),
        Err(TargetErr::InvalidPaneId(_))
    ));
    assert!(matches!(parse_target("tmux:%1"), Ok(Target::Pane(_))));
    assert!(matches!(parse_target("tmux:%1#work"), Ok(Target::Pane(_))));
}

#[test]
fn profile_handle_avoids_explicit_name_on_non_occupant_without_pane_frame() {
    let owner = |session: &str| {
        crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            session,
            42,
            Some("agent-start".to_owned()),
        )
    };
    for replaced in [false, true] {
        let mut prior = agent("codex", "prior", Some("auth"), "terminal_1");
        prior.launch_id = Some(AgentSessionId::from("launch_planner"));
        prior.name = Some("planner".to_owned());
        prior.name_explicit = true;
        prior.replaced = replaced;
        prior.status = AgentStatus::Success;
        prior.last_activity = Timestamp::from_second(1_000).unwrap();
        prior.runtime_owner = Some(owner("prior"));

        let mut occupant = agent("codex", "occupant", Some("auth"), "terminal_1");
        occupant.launch_id = Some(AgentSessionId::from("launch_planner"));
        occupant.name = Some("calm-fox".to_owned());
        occupant.profile = Some("planner".to_owned());
        occupant.status = AgentStatus::Running;
        occupant.last_activity = Timestamp::from_second(2_000).unwrap();
        occupant.runtime_owner = Some(owner("occupant"));

        let mut snapshot = empty_snapshot();
        snapshot.agents = vec![prior, occupant].into();

        let peers = addressable_agents(&snapshot);
        let handle = agent_handle(peers[1], &peers, false);
        assert_ne!(
            handle, "@planner",
            "replaced={replaced}: explicit name on non-occupant shadows profile"
        );
        assert_eq!(
            resolve_one(&snapshot, &handle, None, &context(Some("auth")))
                .unwrap()
                .agent_id
                .as_str(),
            "occupant",
            "replaced={replaced}: printed handle {handle} must round-trip to occupant"
        );
    }
}

#[test]
fn foreign_checkout_named_root_prints_resolvable_handles_while_trunk_keeps_root() {
    let mut trunk = agent("claude", "session-trunk", None, "terminal_1");
    trunk.name = Some("trunk-bot".to_owned());
    trunk.worktree_path = Some("/repo".to_owned());
    trunk.lane = Some(Lane::own(LaneHome::Trunk, "/repo"));
    trunk.root_lane = true;

    let mut foreign = agent("claude", "session-foreign", None, "terminal_2");
    foreign.name = Some("foreign-bot".to_owned());
    foreign.worktree_path = Some("/tmp/root".to_owned());
    foreign.lane = Some(Lane::own(LaneHome::Foreign, "/tmp/root"));

    let mut trunk_codex = agent("codex", "session-trunk-codex", None, "terminal_3");
    trunk_codex.name = None;
    trunk_codex.worktree_path = Some("/repo".to_owned());
    trunk_codex.lane = Some(Lane::own(LaneHome::Trunk, "/repo"));
    trunk_codex.root_lane = true;

    let mut foreign_nameless = agent("codex", "session-foreign-codex", None, "terminal_4");
    foreign_nameless.name = None;
    foreign_nameless.worktree_path = Some("/tmp/root".to_owned());
    foreign_nameless.lane = Some(Lane::own(LaneHome::Foreign, "/tmp/root"));

    let pane_for = |row: &AgentState| PaneAgent {
        pane_id: row.pane.as_ref().unwrap().pane_id.clone(),
        kind: row.kind.clone(),
        agent_id: Some(row.agent_id.clone()),
        name: row.name.clone(),
        name_explicit: row.name_explicit,
        profile: row.profile.clone(),
        role: row.role.clone(),
        kind_ordinal: row.kind_ordinal,
        pane_pid: None,
        worktree_path: row.worktree_path.clone(),
        worktree_branch: row.worktree_branch.clone(),
        checkout: row.checkout.clone(),
        channel: row.channel.clone(),
        lane: row.lane.clone(),
        root_lane: row.root_lane,
    };

    let mut snapshot = empty_snapshot();
    snapshot.agent_panes = vec![pane_for(&trunk), pane_for(&foreign)].into();
    snapshot.agents = vec![trunk, foreign, trunk_codex, foreign_nameless].into();

    let peers = addressable_agents(&snapshot);
    let trunk_handle = agent_handle(peers[0], &peers, true);
    assert_eq!(trunk_handle, "@claude#root");
    assert_eq!(
        resolve_one(&snapshot, &trunk_handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-trunk"
    );

    let foreign_handle = agent_handle(peers[1], &peers, true);
    assert!(!foreign_handle.contains("#root"), "{foreign_handle}");
    assert_eq!(foreign_handle, "@foreign-bot");
    assert_eq!(
        resolve_one(&snapshot, &foreign_handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-foreign"
    );

    let nameless_handle = agent_handle(peers[3], &peers, true);
    assert!(!nameless_handle.contains("#root"), "{nameless_handle}");
    assert_eq!(nameless_handle, "@session-foreign-codex");
    assert_eq!(
        resolve_one(&snapshot, &nameless_handle, None, &context(None))
            .unwrap()
            .agent_id
            .as_str(),
        "session-foreign-codex"
    );

    for reader in [context(None), context(Some("other")), context(Some("root"))] {
        for addr in [
            paste_address(peers[1], &snapshot, &reader),
            instance_address(peers[1], &snapshot, &reader),
            paste_address(peers[3], &snapshot, &reader),
        ] {
            assert!(!addr.contains("#root"), "{addr}");
            let expected = if addr.contains("codex") {
                "session-foreign-codex"
            } else {
                "session-foreign"
            };
            assert_eq!(
                resolve_one(&snapshot, &addr, None, &reader)
                    .unwrap()
                    .agent_id
                    .as_str(),
                expected,
                "{addr} under {reader:?}"
            );
        }
        let trunk_paste = paste_address(peers[0], &snapshot, &reader);
        assert_eq!(
            resolve_one(&snapshot, &trunk_paste, None, &reader)
                .unwrap()
                .agent_id
                .as_str(),
            "session-trunk",
            "{trunk_paste} under {reader:?}"
        );
    }

    let foreign_sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("foreign-bot".to_owned()),
        role: None,
        profile: None,
        channel: Some(LaneName::trunk()),
    };
    for target_channel in [
        Some(LaneName::dashed("other")),
        Some(LaneName::trunk()),
        None,
    ] {
        let foreign_sender_handle =
            agent_sender_handle(&foreign_sender, &peers, target_channel.as_ref()).unwrap();
        assert_eq!(foreign_sender_handle, "@session-foreign");
        for reader in [context(None), context(Some("other")), context(Some("root"))] {
            assert_eq!(
                resolve_one(&snapshot, &foreign_sender_handle, None, &reader)
                    .unwrap()
                    .agent_id
                    .as_str(),
                "session-foreign",
                "{foreign_sender_handle} under {reader:?}"
            );
        }
    }
    let trunk_sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("trunk-bot".to_owned()),
        role: None,
        profile: None,
        channel: Some(LaneName::trunk()),
    };
    let trunk_sender_handle =
        agent_sender_handle(&trunk_sender, &peers, Some(&LaneName::dashed("other"))).unwrap();
    assert_eq!(trunk_sender_handle, "@trunk-bot#root");
    assert_eq!(
        resolve_one(
            &snapshot,
            &trunk_sender_handle,
            None,
            &context(Some("other"))
        )
        .unwrap()
        .agent_id
        .as_str(),
        "session-trunk"
    );

    let mut foreign_coder = agent("claude", "session-foreign-coder", None, "terminal_7");
    foreign_coder.name = Some("foreign-coder".to_owned());
    foreign_coder.role = Some("coder".to_owned());
    foreign_coder.profile = Some("spot.coder".to_owned());
    foreign_coder.worktree_path = Some("/tmp/root".to_owned());
    foreign_coder.lane = Some(Lane::own(LaneHome::Foreign, "/tmp/root"));

    let mut other_coder = agent("claude", "session-other-coder", Some("other"), "terminal_8");
    other_coder.name = Some("other-coder".to_owned());
    other_coder.role = Some("coder".to_owned());
    other_coder.worktree_path = Some("/repo/.wt/other".to_owned());
    other_coder.lane = Some(Lane::own(LaneHome::Worktree, "/repo/.wt/other"));

    let mut trunk_coder = agent("claude", "session-trunk-coder", None, "terminal_9");
    trunk_coder.name = Some("trunk-coder".to_owned());
    trunk_coder.role = Some("coder".to_owned());
    trunk_coder.worktree_path = Some("/repo".to_owned());
    trunk_coder.lane = Some(Lane::own(LaneHome::Trunk, "/repo"));
    trunk_coder.root_lane = true;

    let mut laneless = agent("claude", "session-laneless", None, "terminal_10");
    laneless.name = Some("laneless-bot".to_owned());
    laneless.worktree_path = None;
    laneless.lane = None;

    let mut foreign_provisional = agent("claude", "launch_foreign_root", None, "terminal_11");
    foreign_provisional.name = Some("foreign-provisional".to_owned());
    foreign_provisional.role = Some("reviewer".to_owned());
    foreign_provisional.worktree_path = Some("/tmp/root".to_owned());
    foreign_provisional.lane = Some(Lane::own(LaneHome::Foreign, "/tmp/root"));

    let mut sender_snapshot = empty_snapshot();
    sender_snapshot.agents = vec![
        foreign_coder,
        other_coder,
        trunk_coder,
        laneless,
        foreign_provisional,
    ]
    .into();
    let sender_peers = addressable_agents(&sender_snapshot);

    let foreign_coder_sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("foreign-coder".to_owned()),
        role: Some("coder".to_owned()),
        profile: Some("spot.coder".to_owned()),
        channel: Some(LaneName::trunk()),
    };
    for target_channel in [
        Some(LaneName::dashed("other")),
        Some(LaneName::trunk()),
        None,
    ] {
        let handle = agent_sender_handle(
            &foreign_coder_sender,
            &sender_peers,
            target_channel.as_ref(),
        )
        .unwrap();
        assert_eq!(handle, "@session-foreign-coder");
        let rendered = message_header(
            &foreign_coder_sender,
            &sender_peers,
            target_channel.as_ref(),
        )
        .unwrap();
        let (_, parsed_from, _) = parse_message_header(&(rendered + "hi")).unwrap();
        assert_eq!(parsed_from, "@session-foreign-coder");
        for reader in [context(None), context(Some("other")), context(Some("root"))] {
            assert_eq!(
                resolve_one(&sender_snapshot, &parsed_from, None, &reader)
                    .unwrap()
                    .agent_id
                    .as_str(),
                "session-foreign-coder",
                "{parsed_from} under {reader:?}"
            );
        }
    }

    let laneless_sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("laneless-bot".to_owned()),
        role: None,
        profile: None,
        channel: None,
    };
    assert_eq!(
        agent_sender_handle(
            &laneless_sender,
            &sender_peers,
            Some(&LaneName::dashed("other"))
        )
        .as_deref(),
        Some("@laneless-bot")
    );

    let provisional_sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("foreign-provisional".to_owned()),
        role: Some("reviewer".to_owned()),
        profile: None,
        channel: Some(LaneName::trunk()),
    };
    assert_eq!(
        agent_sender_handle(
            &provisional_sender,
            &sender_peers,
            Some(&LaneName::dashed("other"))
        )
        .as_deref(),
        Some("@reviewer")
    );

    let offline_sender = MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("claude"),
        name: Some("offline-bot".to_owned()),
        role: None,
        profile: None,
        channel: Some(LaneName::trunk()),
    };
    assert_eq!(
        agent_sender_handle(
            &offline_sender,
            &sender_peers,
            Some(&LaneName::dashed("other"))
        )
        .as_deref(),
        Some("@offline-bot#root")
    );

    let mut trunk_team = agent(
        "claude",
        "session-trunk-team",
        Some("trunk-lead"),
        "terminal_5",
    );
    trunk_team.team = Some("alpha".to_owned());
    trunk_team.role = Some("lead".to_owned());
    trunk_team.worktree_path = Some("/repo".to_owned());
    trunk_team.lane = Some(Lane::own(LaneHome::Trunk, "/repo"));
    trunk_team.root_lane = true;
    let mut foreign_team = agent(
        "claude",
        "session-foreign-team",
        Some("foreign-lead"),
        "terminal_6",
    );
    foreign_team.team = Some("beta".to_owned());
    foreign_team.role = Some("lead".to_owned());
    foreign_team.worktree_path = Some("/tmp/root".to_owned());
    foreign_team.lane = Some(Lane::own(LaneHome::Foreign, "/tmp/root"));
    let cohorts = team_cohorts([&trunk_team, &foreign_team]);
    let trunk_cohort = cohorts.iter().find(|c| c.team() == "alpha").unwrap();
    let foreign_cohort = cohorts.iter().find(|c| c.team() == "beta").unwrap();
    assert_eq!(
        trunk_cohort.unique_leader_address(&cohorts).as_deref(),
        Some("@leader#root")
    );
    assert_eq!(foreign_cohort.unique_leader_address(&cohorts), None);

    let pane_peers: Vec<&PaneAgent> = snapshot.agent_panes.iter().collect();
    let trunk_pane_addr = pane_peers[0].address(&pane_peers);
    assert_eq!(trunk_pane_addr, "@claude#root");
    assert_eq!(
        resolve_targets(&snapshot, &trunk_pane_addr, None, &context(None)).unwrap()[0]
            .agent_id
            .as_deref(),
        Some("session-trunk")
    );
    let foreign_pane_addr = pane_peers[1].address(&pane_peers);
    assert!(!foreign_pane_addr.contains("#root"), "{foreign_pane_addr}");
    assert_eq!(
        resolve_targets(&snapshot, &foreign_pane_addr, None, &context(None)).unwrap()[0]
            .agent_id
            .as_deref(),
        Some("session-foreign")
    );

    let err = resolve_one(&snapshot, "@foreign-bot", None, &context(Some("other"))).unwrap_err();
    assert!(
        matches!(
            err,
            TargetErr::NoMatchInChannel {
                correction_channel: None,
                ..
            }
        ),
        "foreign root must not suggest #root: {err:?}"
    );
    let trunk_err =
        resolve_one(&snapshot, "@trunk-bot", None, &context(Some("other"))).unwrap_err();
    assert!(
        matches!(
            trunk_err,
            TargetErr::NoMatchInChannel {
                correction_channel: Some(ref ch),
                ..
            } if ch == "root"
        ),
        "trunk agent must keep #root correction: {trunk_err:?}"
    );
}
