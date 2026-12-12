pub(crate) mod fixtures;
mod snapshots;

use clap::Parser;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use rimz::address::{AddressContext, ChannelOrigin, resolve_many};
use rimz::agents::{AgentState, AgentStatus};
use rimz::config::ThemeConfig;
use rimz::ids::{MuxClientId, PaneId};
use rimz::mux::ClientView;
use rimz::pane::ClientPaneView;
use rimz::store::snapshot::{
    AgentCard, ProcessCard, RowCard, SidebarRow, SidebarSnapshot, SidebarSubAgent,
    SidebarWorktreeGroup,
};

use super::actions::*;
use super::launch::*;
use super::model::*;
use super::new_draft::{PreviewOutcome, PreviewResult};
use super::picker::FormField;
use super::score::{
    CardField, MatchClass, ProfileField, RecentField, WorktreeScopeField, description_excerpt,
    fuzzy_match, score_card, score_profile, score_recent, score_worktree_scope,
};
use super::*;
use std::path::PathBuf;

fn pane(id: u32) -> PaneId {
    PaneId::from_parts(rimz::MuxName::Tmux, format!("%{id}"))
}

fn row(id: u32, handle: Option<&str>) -> SidebarRow {
    SidebarRow {
        id: id.to_string(),
        name: "codex".to_owned(),
        pane: Some(
            serde_json::from_value(serde_json::json!({
                "pane_id": pane(id), "session_name": "room"
            }))
            .unwrap(),
        ),
        worktree_path: Some("/project/feature".to_owned()),
        checkout: None,
        worktree_branch: Some("feature/keyboard".to_owned()),
        channel: Some("feature".to_owned()),
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: jiff::Timestamp::UNIX_EPOCH,
        card: match handle {
            Some(handle) => RowCard::Agent(
                AgentCard {
                    handle: Some(handle.to_owned()),
                    description: Some("ship the popup".to_owned()),
                    status: AgentStatus::Running,
                    ..Default::default()
                }
                .into(),
            ),
            None => RowCard::Process(ProcessCard::default()),
        },
    }
}

fn group(rows: Vec<SidebarRow>) -> SidebarWorktreeGroup {
    serde_json::from_value(serde_json::json!({
        "key": "feature", "label": "feature", "kind": "worktree",
        "rows": rows, "status_counts": [], "pr_number": 42
    }))
    .unwrap()
}

fn agent(id: u32, profile: Option<&str>, lane: Option<&str>) -> AgentState {
    let mut agent =
        rimz::testkit::agent_state("codex", &id.to_string(), jiff::Timestamp::UNIX_EPOCH);
    agent.pane = row(id, None).pane;
    agent.profile = profile.map(str::to_owned);
    agent.name = Some(format!("pet-{id}"));
    match lane {
        Some(name) => rimz::testkit::set_lane(&mut agent, name),
        None => rimz::testkit::set_trunk(&mut agent),
    }
    agent
}

fn child(id: u32) -> SidebarSubAgent {
    serde_json::from_value(serde_json::json!({
        "id": id.to_string(), "kind": "codex", "pane": pane(id),
        "name": "review", "status": AgentStatus::Running,
        "last_activity": jiff::Timestamp::UNIX_EPOCH
    }))
    .unwrap()
}

fn snapshot(agents: Vec<AgentState>, rows: Vec<SidebarRow>) -> SidebarSnapshot {
    let mut snapshot = SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/project")),
        agents,
        jiff::Timestamp::UNIX_EPOCH,
    );
    snapshot.worktree_groups = vec![group(rows)].into();
    snapshot
}

/// Whatever lane the child inherits, its target must select this agent and no other.
fn assert_selects(snapshot: &SidebarSnapshot, card: &Candidate) {
    for channel in [None, Some("feature"), Some("other")] {
        let reader = AddressContext {
            channel: channel.map(|channel| channel.parse().unwrap()),
            origin: ChannelOrigin::Stamped,
        };
        let matches = resolve_many(snapshot, &card.target, None, &reader).unwrap();
        assert_eq!(
            matches
                .iter()
                .map(|a| a.agent_id.as_str())
                .collect::<Vec<_>>(),
            [card.id.as_str()],
            "{} from {channel:?}",
            card.target
        );
    }
}

fn cards() -> Vec<Candidate> {
    [(1, "coder"), (2, "reviewer")]
        .into_iter()
        .map(|(id, name)| Candidate {
            id: pane(id).to_string(),
            pane: Some(pane(id)),
            target: format!("@{name}#feature"),
            agent: true,
            compact: true,
            label: format!("@{name}#feature"),
            name: String::new(),
            role: None,
            kind: "codex".to_owned(),
            status: "running".to_owned(),
            description: "ship the popup".to_owned(),
            row_description: "ship the popup".to_owned(),
            worktree: "feature".to_owned(),
            branch: "feature/keyboard".to_owned(),
            pr: Some(42),
            group_key: "feature".to_owned(),
            checkout: None,
            place: CardPlace::Unknown,
            cohort: None,
            team: None,
            status_head: status_head_from_str(true, "running"),
            age_clock: RowAgeClock::None,
            unread: false,
            inbox_key: rest_inbox_key(id as usize),
            ask_kind: None,
            ask_detail: None,
            extra_asks: 0,
            error_or_pause_reason: None,
            unloaded: false,
            model_display: None,
            effort: None,
            fast: false,
            last_activity: None,
            registered_at: None,
            context_percent: None,
            resumable: true,
        })
        .collect()
}

fn setup() -> LaunchSetup {
    LaunchSetup {
        profiles: ["coder", "reviewer"]
            .map(|name| Profile {
                name: name.to_owned(),
                kind: "codex".to_owned(),
                brand_kind: Some("codex".to_owned()),
                model: "gpt-5".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                fast: false,
                description: format!("{name} profile"),
            })
            .into(),
        teams: Vec::new(),
        root: PathBuf::from("/project"),
        trees: Some(
            ["feature", "docs"]
                .map(|name| Tree {
                    name: name.to_owned(),
                    path: PathBuf::from(format!("/project-worktrees/{name}")),
                    branch: format!("{name}/branch"),
                })
                .into(),
        ),
        catalog: fixtures::fixture_catalog(),
        history: FoldedHistory::default(),
        resolved_efforts: std::collections::HashMap::new(),
        prompt_history_enabled: true,
        prompt_history: Vec::new(),
        prompt_history_notice: None,
        editor_name: "nvim".to_owned(),
        use_zellij_editor_chord: false,
        now: Some(fixtures::fixture_now()),
    }
}

fn launch_state(setup: LaunchSetup, checkout: Option<&str>) -> PaletteState {
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), "room").with_launch(setup);
    let mut source = cards();
    source[0].checkout = checkout.map(PathBuf::from);
    state.refresh(source, true);
    state
}

fn type_text(state: &mut PaletteState, text: &str) {
    for character in text.chars() {
        state.type_char(character);
    }
}

fn labels(state: &PaletteState) -> Vec<String> {
    state
        .entries()
        .into_iter()
        .map(|entry| entry.label)
        .collect()
}

fn parse_launch_args(args: &[String]) -> clap::ArgMatches {
    let matches = <crate::cli::Cli as clap::CommandFactory>::command()
        .try_get_matches_from(std::iter::once("rimz").chain(args.iter().map(String::as_str)))
        .unwrap_or_else(|error| panic!("{args:?}: {error}"));
    matches
        .subcommand_matches("agents")
        .and_then(|agents| agents.subcommand_matches("launch"))
        .unwrap_or_else(|| panic!("{args:?} is not an agents launch"))
        .clone()
}

#[test]
fn query_prefix_alone_controls_mode_and_erasing_it_returns_to_cards() {
    for (query, expected) in [
        ("", Mode::Cards),
        ("coder", Mode::Cards),
        (">restart", Mode::Commands),
        ("#feature", Mode::Cards),
        ("+coder", Mode::New),
        ("a>b", Mode::Cards),
    ] {
        assert_eq!(Mode::from_query(query), expected, "{query}");
    }
    let mut state = PaletteState::new(Mode::Commands, None, "room");
    assert_eq!(state.query, ">");
    state.set_query(String::new());
    assert_eq!(state.mode(), Mode::Cards);
}

#[test]
fn fuzzy_subsequence_weights_handle_before_description_and_keeps_ties() {
    assert!(fuzzy_score("cpe", "card popup engine").is_some());
    assert!(fuzzy_score("cxz", "card popup engine").is_none());
    let mut source = cards();
    source[0].description = "reviewer".to_owned();
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(source.clone(), true);
    state.set_query("rvw".to_owned());
    assert_eq!(
        state
            .entries()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        [source[1].pane.as_ref().unwrap().as_str()]
    );
    state.set_query("review".to_owned());
    assert_eq!(
        state
            .entries()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        [
            source[1].pane.as_ref().unwrap().as_str(),
            source[0].pane.as_ref().unwrap().as_str()
        ]
    );
    state.set_query("codex".to_owned());
    assert_eq!(
        state
            .entries()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        [
            source[0].pane.as_ref().unwrap().as_str(),
            source[1].pane.as_ref().unwrap().as_str()
        ]
    );
}

#[test]
fn every_card_search_field_matches() {
    let source = cards().into_iter().take(1).collect();
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(source, true);
    for query in ["cdr", "cdx", "ftr", "ftr/kyb", "42", "popup"] {
        state.set_query(query.to_owned());
        assert_eq!(state.entries().len(), 1, "{query}");
    }
    state.set_query("shppp".to_owned());
    assert!(state.entries().is_empty());
}

#[test]
fn candidates_admit_processes_and_pane_children_but_not_paneless_rows() {
    let mut parent = row(1, Some("coder"));
    let mut native = child(5);
    native.pane = None;
    parent.as_agent_mut().unwrap().sub_agents = vec![child(3), native];
    let mut closed = row(4, Some("closed"));
    closed.pane = None;
    let snapshot = snapshot(
        vec![
            agent(1, Some("coder"), Some("feature")),
            agent(3, None, Some("feature")),
        ],
        vec![parent, row(2, None), closed],
    );
    let result = candidates(&snapshot);
    assert_eq!(result.len(), 3);
    assert_eq!(
        result.iter().map(|c| c.agent).collect::<Vec<_>>(),
        [true, true, false]
    );
    assert_eq!(result[2].target, "tmux:%2");
    assert_selects(&snapshot, &result[0]);
    assert_selects(&snapshot, &result[1]);
}

#[test]
fn paneless_reopenable_child_moves_to_closed_section_with_reopen_command() {
    let mut parent = row(1, Some("coder"));
    let mut reopenable = child(3);
    reopenable.pane = None;
    reopenable.provider_native = false;
    reopenable.reopenable = true;
    reopenable.prior_turn = true;
    reopenable.status = AgentStatus::Success;
    reopenable.petname = Some("calm-fox".to_owned());

    let mut non_resumable = child(4);
    non_resumable.pane = None;
    non_resumable.provider_native = false;
    non_resumable.reopenable = false;

    let mut native = child(5);
    native.pane = None;
    native.provider_native = true;
    native.reopenable = false;

    parent.as_agent_mut().unwrap().sub_agents = vec![reopenable, non_resumable, native];

    let mut parent_state = agent(1, Some("coder"), Some("feature"));
    parent_state.name = Some("coder".to_owned());
    parent_state.worktree_path = Some("/project/feature".to_owned());

    let mut child_state = agent(3, Some("calm-fox"), Some("feature"));
    child_state.name = Some("calm-fox".to_owned());
    child_state.worktree_path = Some("/project/feature".to_owned());
    child_state.pane = None;
    child_state.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
    child_state.parent_agent_id = Some("1".into());
    child_state.parent_agent_kind = Some(rimz::ids::AgentKind::new_unchecked("codex"));
    child_state.launch_depth = Some(1);

    let parent_pane = rimz::store::snapshot::PaneAgent {
        checkout: parent_state.lane_checkout().map(ToOwned::to_owned),
        root_lane: parent_state.in_trunk(),
        lane: parent_state.lane.clone(),
        kind: parent_state.kind.clone(),
        kind_ordinal: parent_state.kind_ordinal,
        name: parent_state.name.clone(),
        name_explicit: parent_state.name_explicit,
        profile: parent_state.profile.clone(),
        role: parent_state.role.clone(),
        channel: parent_state.channel.clone(),
        agent_id: Some(parent_state.agent_id.clone()),
        pane_id: parent_state.pane.as_ref().unwrap().pane_id.clone(),
        pane_pid: None,
        worktree_path: parent_state.worktree_path.clone(),
        worktree_branch: parent_state.worktree_branch.clone(),
    };
    let mut snapshot = snapshot(vec![parent_state, child_state], vec![parent]);
    snapshot.agent_panes = vec![parent_pane].into();
    let result = candidates(&snapshot);
    assert_eq!(
        result.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        vec!["1"],
        "paneless children leave live candidates and move to CLOSED"
    );

    let reader = AddressContext {
        channel: None,
        origin: ChannelOrigin::Stamped,
    };
    let closed_agents = rimz::address::closed::filter(
        &snapshot,
        &snapshot,
        &reader,
        jiff::Timestamp::UNIX_EPOCH,
        CLOSED_WINDOW,
        |_| Some("feature".to_owned()),
        |_| true,
    );
    assert_eq!(closed_agents.len(), 1);
    assert_eq!(closed_agents[0].session.as_str(), "3");
    assert_eq!(closed_agents[0].parent.as_deref(), Some("@coder"));
    let closed_rows: Vec<ClosedRow> = closed_agents
        .into_iter()
        .map(|agent| ClosedRow::new(agent, true))
        .collect();

    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(result, true);
    state.set_closed_state(ClosedState::Ready(closed_rows));
    state.set_query("calm-fox".to_owned());
    let entries = state.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "closed:3");
    let action = entries[0].action.as_ref().expect("reopen action");
    assert_eq!(action.args, vec!["agents", "resume", "@3", "--bg"]);
    assert_eq!(state.footer(), "$ rimz agents resume @3 --bg");
    assert!(
        crate::cli::Cli::try_parse_from(
            std::iter::once("rimz").chain(action.args.iter().map(String::as_str)),
        )
        .is_ok(),
        "resume argv must parse through clap: {:?}",
        action.args
    );
}

#[test]
fn agents_sharing_a_handle_in_one_lane_get_targets_that_select_each() {
    let snapshot = snapshot(
        vec![
            agent(1, Some("coder"), Some("feature")),
            agent(2, Some("coder"), Some("feature")),
        ],
        vec![row(1, Some("coder")), row(2, Some("coder"))],
    );
    let source = candidates(&snapshot);
    assert_ne!(source[0].target, source[1].target);
    for card in &source {
        assert_selects(&snapshot, card);
    }
}

#[test]
fn a_root_lane_agent_is_named_by_lane_beside_its_namesake() {
    let mut root = row(1, Some("coder"));
    root.channel = None;
    let snapshot = snapshot(
        vec![
            agent(1, Some("coder"), None),
            agent(2, Some("coder"), Some("feature")),
        ],
        vec![root, row(2, Some("coder"))],
    );
    let source = candidates(&snapshot);
    assert_eq!(source[0].target, "@coder#root");
    assert_eq!(source[1].target, "@coder#feature");
    for card in &source {
        assert_selects(&snapshot, card);
    }
}

#[test]
fn a_wired_pane_before_its_session_is_a_pane_only_card() {
    let mut wired = row(1, Some("coder"));
    wired.id = pane(1).to_string();
    wired.as_agent_mut().unwrap().handle = None;
    let source = candidates(&snapshot(Vec::new(), vec![wired]));
    assert_eq!(source[0].target, "tmux:%1");
    assert_eq!(source[0].label, "codex");
    assert!(!source[0].agent);
    assert_eq!(command_entries(Some(&source[0]), "room").len(), 21);
}

#[test]
fn bare_kind_agents_are_searchable_by_pet_name_and_keep_agent_commands() {
    let mut bare = row(1, Some("coder"));
    bare.as_agent_mut().unwrap().handle = None;
    let snapshot = snapshot(vec![agent(1, None, Some("feature"))], vec![bare]);
    let source = candidates(&snapshot);
    assert_selects(&snapshot, &source[0]);
    assert!(source[0].agent);
    assert_eq!(source[0].name, "pet-1");
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(source, true);
    state.set_query("pet-1".to_owned());
    assert_eq!(state.entries().len(), 1);
    assert!(state.entries()[0].detail.starts_with("pet-1  "));
}

#[test]
fn a_card_with_no_description_searches_its_task_then_first_prompt() {
    for (task, prompt, expected) in [
        (
            Some("port the store"),
            Some("migrate database"),
            "port the store",
        ),
        (None, Some("migrate database"), "migrate database"),
    ] {
        let mut card = row(1, Some("coder"));
        let fields = card.as_agent_mut().unwrap();
        fields.description = None;
        fields.task = task.map(str::to_owned);
        fields.first_prompt = prompt.map(str::to_owned);
        let source = candidates(&snapshot(
            vec![agent(1, Some("coder"), Some("feature"))],
            vec![card],
        ));
        assert_eq!(source[0].description, expected);
    }
}

#[test]
fn a_child_in_another_lane_shows_its_own_checkout_not_its_parents() {
    let mut parent = row(1, Some("coder"));
    parent.as_agent_mut().unwrap().sub_agents = vec![child(3), child(4)];
    let mut away = agent(3, None, Some("review"));
    away.worktree_branch = Some("review/branch".to_owned());
    let mut home = agent(4, None, Some("feature"));
    home.worktree_branch = Some("feature/child".to_owned());
    let snapshot = snapshot(
        vec![agent(1, Some("coder"), Some("feature")), away, home],
        vec![parent],
    );
    let source = candidates(&snapshot);
    assert_selects(&snapshot, &source[1]);
    assert_eq!(
        (source[1].worktree.as_str(), source[1].branch.as_str()),
        ("review", "review/branch")
    );
    assert_eq!(source[1].pr, None);
    assert_ne!(source[1].group_key, source[0].group_key);
    assert_eq!(
        (source[2].worktree.as_str(), source[2].branch.as_str()),
        ("feature", "feature/child")
    );
    assert_eq!(source[2].pr, Some(42));
    assert_eq!(source[2].group_key, source[0].group_key);

    let mut with_home = snapshot.clone();
    let mut namesake = group(Vec::new());
    namesake.key = "/other/checkout".to_owned();
    namesake.label = "review".to_owned();
    namesake.pr_number = Some(8);
    let mut review = group(Vec::new());
    review.key = "channel:review".to_owned();
    review.label = "review".to_owned();
    review.pr_number = Some(7);
    std::sync::Arc::make_mut(&mut with_home.worktree_groups).extend([namesake, review]);
    let source = candidates(&with_home);
    assert_eq!(source[1].worktree, "review");
    assert_eq!(source[1].pr, Some(7));
    assert_eq!(source[1].group_key, "channel:review");
}

#[test]
fn a_child_at_the_root_joins_the_root_group_under_its_branch_label() {
    let mut parent = row(1, Some("coder"));
    parent.as_agent_mut().unwrap().sub_agents = vec![child(3)];
    let mut snapshot = snapshot(
        vec![
            agent(1, Some("coder"), Some("feature")),
            agent(3, None, None),
            agent(5, Some("lead"), None),
        ],
        vec![parent],
    );
    let mut root = group(vec![row(5, Some("lead"))]);
    root.key = "/project".to_owned();
    root.label = "master".to_owned();
    root.root_lane = true;
    root.pr_number = Some(7);
    std::sync::Arc::make_mut(&mut snapshot.worktree_groups).push(root);

    let source = candidates(&snapshot);
    let at_root = source.iter().find(|card| card.id == "3").unwrap();
    assert_eq!(
        (at_root.worktree.as_str(), at_root.group_key.as_str()),
        ("master", "/project")
    );
    assert_eq!(at_root.pr, Some(7));

    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh_room(room_roster_with_root(&snapshot, None), true);
    state.set_query("#".to_owned());
    let group_keys: std::collections::BTreeSet<String> = state
        .entries()
        .iter()
        .filter_map(|entry| {
            state
                .card_by_id(&entry.id)
                .map(|card| card.group_key.clone())
        })
        .collect();
    assert_eq!(group_keys.len(), 2, "feature and master, no second root");
}

#[test]
fn root_worktree_scope_matches_by_label_branch_or_pr() {
    let mut lead_row = row(1, Some("lead"));
    lead_row.channel = None;
    lead_row.worktree_path = Some("/project".to_owned());
    lead_row.worktree_branch = Some("main".to_owned());
    let mut root = group(vec![lead_row]);
    root.key = "/project".to_owned();
    root.label = rimz::ids::LaneName::TRUNK.to_owned();
    root.root_lane = true;
    root.pr_number = None;

    let mut snap = snapshot(vec![agent(1, Some("lead"), None)], Vec::new());
    snap.worktree_groups = std::sync::Arc::new(vec![root]);

    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh_room(room_roster_with_root(&snap, None), true);

    state.set_query("#rt".to_owned());
    assert_eq!(state.entries().len(), 1);
    assert_eq!(
        score_worktree_scope("rt", "root", "main", None)
            .expect("label match")
            .field,
        WorktreeScopeField::Label
    );
    state.set_query("#main".to_owned());
    assert_eq!(state.entries().len(), 1);
    assert_eq!(
        score_worktree_scope("main", "root", "main", None)
            .expect("branch match")
            .field,
        WorktreeScopeField::Branch
    );

    std::sync::Arc::make_mut(&mut snap.worktree_groups)[0].pr_number = Some(7);
    let mut with_pr = PaletteState::new(Mode::Cards, None, "room");
    with_pr.refresh_room(room_roster_with_root(&snap, None), true);
    with_pr.set_query("#7".to_owned());
    assert_eq!(with_pr.entries().len(), 1);
    assert_eq!(
        score_worktree_scope("7", "root", "main", Some(7))
            .expect("pr match")
            .field,
        WorktreeScopeField::Pr
    );
}

#[test]
fn compact_is_offered_only_to_kinds_it_can_compact() {
    let mut source = cards();
    source[0].compact = false;
    assert!(
        !command_entries(Some(&source[0]), "room")
            .iter()
            .any(|entry| entry.label.contains("compact"))
    );
    let result = candidates(&snapshot(
        vec![agent(1, Some("coder"), Some("feature"))],
        vec![row(1, Some("coder"))],
    ));
    let codex = rimz::ids::AgentKind::new_unchecked("codex");
    assert_eq!(
        result[0].compact,
        rimz::agents::plan_compact(&codex, rimz::agents::CompactRequest::Plain).is_available()
    );
}

#[test]
fn commands_parse_through_real_clap_and_respect_target_class() {
    let source = cards();
    assert!(!source.is_empty(), "pane-backed agents must be candidates");
    let agent = command_entries(Some(&source[0]), "room");
    let mut process_card = source[0].clone();
    process_card.agent = false;
    process_card.target = process_card.pane.as_ref().unwrap().to_string();
    let process = command_entries(Some(&process_card), "room");
    let room = command_entries(None, "room");
    assert_eq!((agent.len(), process.len(), room.len()), (26, 21, 19));
    for entry in agent.iter().chain(&process).chain(&room) {
        let action = entry.action.as_ref().unwrap();
        let parsed = crate::cli::Cli::try_parse_from(
            std::iter::once("rimz").chain(action.args.iter().map(String::as_str)),
        );
        assert!(parsed.is_ok(), "{}: {parsed:?}", action.command_line());
    }
    assert!(!process.iter().any(|e| e.label.contains("restart")));
    assert!(
        !room
            .iter()
            .any(|e| e.label.contains("capture") || e.label.contains("focus"))
    );
    assert_eq!(
        agent
            .iter()
            .filter(|e| e.action.as_ref().unwrap().effect == Effect::Act)
            .count(),
        17
    );
    assert_eq!(
        process
            .iter()
            .filter(|e| e.action.as_ref().unwrap().effect == Effect::Act)
            .count(),
        14
    );
}

#[test]
fn sidebar_navigation_is_a_room_action_independent_of_the_palette_target() {
    let source = cards();
    let mut process = source[0].clone();
    process.agent = false;
    let mut expected = vec![
        (
            "sidebar walk next".to_owned(),
            "rimz sidebar walk next --session-name room".to_owned(),
        ),
        (
            "sidebar walk prev".to_owned(),
            "rimz sidebar walk prev --session-name room".to_owned(),
        ),
    ];
    expected.extend((1..=9).map(|n| {
        (
            format!("sidebar slot {n}"),
            format!("rimz sidebar slot {n} --session-name room"),
        )
    }));
    expected.push((
        "sidebar last".to_owned(),
        "rimz sidebar last --session-name room".to_owned(),
    ));
    let expected = expected
        .into_iter()
        .map(|(label, cmd)| (label, cmd, Effect::Act))
        .collect::<Vec<_>>();
    let actual = [Some(&source[0]), Some(&process), None].map(|target| {
        command_entries(target, "room")
            .into_iter()
            .filter_map(|entry| {
                let action = entry.action.unwrap();
                (action.args[0] == "sidebar" && action.args[1] != "repair").then_some((
                    entry.label,
                    action.command_line(),
                    action.effect,
                ))
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(actual, [expected.clone(), expected.clone(), expected]);
}

#[test]
fn sidebar_navigation_runs_the_displayed_command_in_the_palettes_room() {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "other room");
    state.refresh(cards(), true);
    state.move_selection(1);
    let mut actual = Vec::new();
    for query in ["walk next", "walk prev", "slot 9", "last"] {
        state.set_query(format!(">sidebar {query}"));
        let footer = state.footer();
        state.activate(|action| {
            assert_eq!(
                shlex::split(footer.trim_start_matches("$ ")).unwrap()[1..],
                action.args
            );
            assert_eq!(action.effect, Effect::Act);
            ChildOutcome::Success
        });
        actual.push((footer, state.closed));
    }
    assert_eq!(
        actual,
        ["walk next", "walk prev", "slot 9", "last"].map(|query| (
            format!("$ rimz sidebar {query} --session-name 'other room'"),
            true
        ))
    );
}

#[test]
fn command_target_is_moved_card_then_opener_else_none() {
    let source = cards();
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "room");
    state.refresh(source, true);
    state.set_query(">".to_owned());
    assert_eq!(
        state.target().map(|c| c.target.as_str()),
        Some("@coder#feature")
    );
    state.set_query(String::new());
    state.move_selection(1);
    state.set_query(">".to_owned());
    assert_eq!(
        state.target().map(|c| c.target.as_str()),
        Some("@reviewer#feature")
    );
    let mut departed = PaletteState::new(Mode::Cards, None, "room");
    departed.refresh(cards(), true);
    departed.move_selection(1);
    let moved = departed.target().unwrap().id.clone();
    let mut remaining = cards();
    remaining.retain(|card| card.id != moved);
    departed.refresh(remaining, true);
    assert!(
        departed.target().is_none(),
        "a departed target never passes to another card"
    );
    let mut absent = PaletteState::new(Mode::Commands, Some(pane(99)), "room");
    absent.refresh(cards(), true);
    assert!(absent.target().is_none());
    assert_eq!(absent.entries().len(), 19);
    assert!(
        PaletteState::new(Mode::Commands, None, "room")
            .target()
            .is_none()
    );
}

#[test]
fn opening_on_commands_selects_the_first_row_of_the_opener_card() {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    state.refresh(cards(), true);
    assert_eq!(state.selected, 0);
    assert_eq!(state.footer(), "$ rimz pane focus @coder#feature");
}

#[test]
fn commands_opened_before_any_card_arrives_land_on_the_opener_card() {
    for published in [false, true] {
        let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
        state.refresh(Vec::new(), published);
        state.refresh(cards(), true);
        assert_eq!(
            state.footer(),
            "$ rimz pane focus @coder#feature",
            "first read published: {published}"
        );
    }
}

#[test]
fn command_lines_quote_only_what_a_shell_would_change() {
    let line = |args: &[&str]| {
        Action {
            args: args.iter().map(|word| (*word).to_owned()).collect(),
            effect: Effect::Act,
        }
        .command_line()
    };
    assert_eq!(
        line(&["pane", "focus", "tmux:%1"]),
        "rimz pane focus tmux:%1"
    );
    assert_eq!(
        line(&["agents", "list", "#auth"]),
        "rimz agents list '#auth'"
    );
    assert_eq!(line(&["message", "two words"]), "rimz message 'two words'");
}

#[test]
fn selection_survives_refresh_by_identity_or_pane_and_falls_to_top() {
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    let mut source = cards();
    state.refresh(source.clone(), true);
    assert_eq!(state.entries().len(), 2);
    state.move_selection(1);
    let selected = state.entries()[state.selected].id.clone();
    source.reverse();
    state.refresh(source.clone(), true);
    assert_eq!(state.entries()[state.selected].id, selected);
    source.remove(0);
    state.refresh(source, true);
    assert_eq!(state.selected, 0);
    state.refresh(cards(), true);
    state.move_selection(1);
    let mut replacement = cards();
    replacement[1].id = "new-session".to_owned();
    state.refresh(replacement.clone(), true);
    assert_eq!(state.entries()[state.selected].id, "new-session");
    assert_eq!(state.target().unwrap().id, "new-session");
    replacement[1].pane = Some(pane(9));
    replacement[1].id = "elsewhere".to_owned();
    state.refresh(replacement, true);
    assert_eq!(state.selected, 0, "a card on another pane is another card");
    assert!(state.target().is_none());
}

#[test]
fn footer_is_exactly_the_action_passed_to_runner_in_each_mode() {
    for (mode, seed) in [
        (Mode::Cards, None),
        (Mode::Cards, Some("#")),
        (Mode::Commands, None),
    ] {
        let mut state = PaletteState::new(mode, Some(pane(1)), "room");
        state.refresh(cards(), true);
        if let Some(query) = seed {
            state.set_query(query.to_owned());
        }
        let footer = state.footer();
        assert!(footer.starts_with("$ rimz "), "{mode:?}: {footer}");
        let mut ran = false;
        state.activate(|action| {
            assert_eq!(footer, format!("$ {}", action.command_line()));
            assert_eq!(
                shlex::split(footer.trim_start_matches("$ ")).unwrap()[1..],
                action.args
            );
            ran = true;
            ChildOutcome::Success
        });
        assert!(ran);
    }
    for (checkout, new_worktree) in [
        (Some("/project"), false),
        (Some("/project-worktrees/feature"), false),
        (Some("/elsewhere"), false),
        (None, true),
    ] {
        let mut state = launch_state(setup(), checkout);
        if new_worktree {
            state.seed_new_worktree();
        }
        let footer = state.footer();
        assert!(footer.starts_with("$ rimz agents launch coder"), "{footer}");
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
            KeyOutcome::Activate
        );
        let mut ran = false;
        state.activate(|action| {
            assert_eq!(footer, format!("$ {}", action.command_line()));
            assert_eq!(
                shlex::split(footer.trim_start_matches("$ ")).unwrap()[1..],
                action.args
            );
            assert_eq!(action.effect, Effect::Launch);
            ran = true;
            ChildOutcome::Success
        });
        assert!(ran && state.closed, "{footer}");
    }
}

#[test]
fn launch_commands_parse_for_combinations_and_places() {
    use rimz::agents::definition::PermissionMode;
    use rimz::config::tiers::ModelTier;
    use rimz::config::{CombinationFields, CombinationKey};

    let combo_model = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("xhigh".to_owned()),
        fast: Some(true),
        mode: Some(PermissionMode::Yolo),
        ..CombinationFields::default()
    })
    .unwrap();
    let args = launch_args_for_combination(&combo_model, &Place::Tree("feature".to_owned()));
    assert_eq!(
        args,
        [
            "agents", "launch", "coder", "--model", "neon", "--effort", "xhigh", "--fast",
            "--yolo", "-w", "feature",
        ]
    );
    let parsed = parse_launch_args(&args);
    assert_eq!(
        parsed.get_one::<String>("spec").map(String::as_str),
        Some("coder")
    );
    assert_eq!(
        parsed.get_one::<String>("model").map(String::as_str),
        Some("neon")
    );
    assert_eq!(
        parsed.get_one::<String>("effort").map(String::as_str),
        Some("xhigh")
    );
    assert!(parsed.get_flag("fast"));
    assert!(parsed.get_flag("yolo"));
    assert_eq!(
        parsed.get_one::<String>("worktree").map(String::as_str),
        Some("feature")
    );

    let combo_tier = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        tier: Some(ModelTier::Senior),
        harness: Some("claude".to_owned()),
        fast: Some(false),
        mode: Some(PermissionMode::Ask),
        ..CombinationFields::default()
    })
    .unwrap();
    let tier_args =
        launch_args_for_combination(&combo_tier, &Place::Cwd(PathBuf::from("/elsewhere")));
    let parsed_tier = parse_launch_args(&tier_args);
    assert_eq!(
        parsed_tier.get_one::<PathBuf>("cwd"),
        Some(&PathBuf::from("/elsewhere"))
    );
    assert!(parsed_tier.get_flag("no_fast"));
    assert!(parsed_tier.get_flag("ask"));
}

fn where_picker_labels(state: &mut PaletteState) -> Vec<String> {
    for _ in 0..3 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    let entries = state.entries();
    let (_, picker) = state.resolve_new_draft_and_picker(&entries);
    picker
        .expect("where picker open")
        .rows
        .into_iter()
        .filter_map(|row| match row {
            super::picker::PickerDisplayRow::Where { label, .. } => Some(label),
            _ => None,
        })
        .collect()
}

#[test]
fn where_picker_lists_opener_then_new_then_root_then_trees() {
    let new = "+ new worktree";
    for (checkout, new_worktree, expected_opener, expected_picker) in [
        (
            Some("/project-worktrees/feature"),
            false,
            Place::Tree("feature".to_owned()),
            vec!["feature", new, "project", "docs"],
        ),
        (
            Some("/project"),
            false,
            Place::Root,
            vec!["project", new, "feature", "docs"],
        ),
        (
            None,
            false,
            Place::Root,
            vec!["project", new, "feature", "docs"],
        ),
        (
            None,
            true,
            Place::Root,
            vec!["project", new, "feature", "docs"],
        ),
        (
            Some("/elsewhere"),
            false,
            Place::Cwd(PathBuf::from("/elsewhere")),
            vec!["/elsewhere", new, "project", "feature", "docs"],
        ),
    ] {
        let mut state = launch_state(setup(), checkout);
        if new_worktree {
            state.seed_new_worktree();
        }
        assert_eq!(
            state.opener_place_option().unwrap().place,
            expected_opener,
            "{checkout:?}"
        );
        if new_worktree {
            assert_eq!(state.query, "+ -w --from-trunk");
            assert_eq!(state.cursor, 1);
            assert_eq!(state.footer(), "$ rimz agents launch coder -w --from-trunk");
        }
        assert_eq!(
            where_picker_labels(&mut state),
            expected_picker,
            "{checkout:?}"
        );
    }
    let mut no_repo = setup();
    no_repo.trees = None;
    let mut state = launch_state(no_repo, None);
    assert_eq!(state.footer(), "$ rimz agents launch coder");
    assert_eq!(where_picker_labels(&mut state), ["project"]);
}

/// A tree's marker keeps the configured `dir` unresolved (`<root>/../<root>-worktrees/NAME`)
/// while a card names its checkout normalized, as a live room records them.
#[test]
fn opener_place_matches_marker_and_card_spellings_of_one_checkout() {
    let new = "+ new worktree";
    let mut marker_spelling = setup();
    for tree in marker_spelling.trees.as_mut().unwrap() {
        tree.path = PathBuf::from(format!("/project/../project-worktrees/{}", tree.name));
    }
    for (checkout, expected_opener, expected_picker, footer) in [
        (
            "/project-worktrees/feature",
            Place::Tree("feature".to_owned()),
            vec!["feature", new, "project", "docs"],
            "$ rimz agents launch coder -w feature",
        ),
        (
            "/project-worktrees/../project",
            Place::Root,
            vec!["project", new, "feature", "docs"],
            "$ rimz agents launch coder",
        ),
    ] {
        let mut state = launch_state(marker_spelling.clone(), Some(checkout));
        assert_eq!(state.footer(), footer, "{checkout}");
        assert_eq!(
            state.opener_place_option().unwrap().place,
            expected_opener,
            "{checkout}"
        );
        assert_eq!(
            where_picker_labels(&mut state),
            expected_picker,
            "{checkout}"
        );
    }
}

#[test]
fn launches_are_offered_only_in_a_live_room() {
    let refusal =
        "no live RimZ room `room`; run `rimz start` first or enter one with `rimz attach`";
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), "room")
        .with_launch_state(LaunchDataState::NoLiveRoom(refusal.to_owned()));
    state.refresh(cards(), true);
    assert!(state.entries().is_empty());
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Warn,
            text: refusal.to_owned(),
        })
    );
    assert!(state.active_notice().is_none());
    assert_eq!(state.footer(), "nothing to run");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
}

#[test]
fn launch_command_pins_workspace_marks_palette_origin_and_strips_pane_vars() {
    let workspace = ResolvedWorkspace {
        workspace_id: rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/project")),
        project_root: PathBuf::from("/project"),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Repo,
        worktree_root: PathBuf::from("/project"),
        worktree_branch: None,
        session_name: "room".to_owned(),
        mux_hint: None,
    };
    let args = ["agents".to_owned(), "launch".to_owned(), "coder".to_owned()];
    let command = launch_command(std::path::Path::new("/bin/rimz"), &workspace, &args);
    let envs = command
        .get_envs()
        .collect::<std::collections::BTreeMap<_, _>>();
    for key in ["TMUX_PANE", "ZELLIJ_PANE_ID"] {
        assert_eq!(envs.get(std::ffi::OsStr::new(key)), Some(&None), "{key}");
    }
    assert_eq!(
        envs.get(std::ffi::OsStr::new(
            rimz::launch_history::PALETTE_LAUNCH_ENV
        )),
        Some(&Some(std::ffi::OsStr::new("1"))),
        "{}",
        rimz::launch_history::PALETTE_LAUNCH_ENV
    );
    for (key, value) in rimz::workspace::pin_env(&workspace.workspace_id, &workspace.project_root) {
        assert_eq!(
            envs.get(std::ffi::OsStr::new(&key)),
            Some(&Some(std::ffi::OsStr::new(&value))),
            "{key}"
        );
    }
    assert_eq!(
        command.get_current_dir(),
        Some(std::path::Path::new("/project"))
    );
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        args.each_ref().map(std::ffi::OsStr::new)
    );
}

#[test]
fn printed_profiles_and_trees_resolve_to_the_entries_shown() {
    const CASE_ENV: &str = "RIMZ_PALETTE_PRINTED_PROFILES_CASE";
    let test_name =
        std::any::type_name_of_val(&printed_profiles_and_trees_resolve_to_the_entries_shown)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.email=rimz@example.test",
                "-c",
                "user.name=RimZ Test",
            ])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(status.status.success(), "{args:?}: {status:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    let mut machine = rimz::config::MachineConfig::default();
    machine.agents.worktree.dir = home.path().join("trees").display().to_string();
    rimz::worktree::create(
        &repo,
        &machine.agents.worktree,
        Some("docs"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .unwrap();
    machine.agents.profiles.0.insert(
        "coder".to_owned(),
        toml::from_str("agent = 'codex'\ndescription = 'writes code'").unwrap(),
    );
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(&repo);
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), home.path()).unwrap();
    let state = rimz::StatePaths::under(workspace_id, home.path()).unwrap();
    let setup = launch_setup(
        &machine,
        &rimz::config::AgentSpecSources::default(),
        &repo,
        &runtime,
        &state,
        MuxName::Tmux,
        Some(fixtures::fixture_now()),
    );
    assert_eq!(
        setup
            .profiles
            .iter()
            .map(|profile| (
                profile.name.as_str(),
                profile.kind.as_str(),
                profile.brand_key(),
            ))
            .collect::<Vec<_>>(),
        [("coder", "codex", Some("codex"))]
    );
    assert_eq!(opener_place(&setup, None).place, Place::Root);
    let tree_name = setup.trees.as_ref().unwrap()[0].name.clone();
    assert_eq!(tree_name, "docs");
    let key = rimz::config::CombinationKey::for_profile("coder").unwrap();
    let args = launch_args_for_combination(&key, &Place::Tree(tree_name));
    let layout = rimz::harness::spec::parse_layout_spec(
        &args[2],
        &machine.agents.profiles,
        &machine.agents.commands,
    )
    .unwrap();
    assert_eq!(layout.agent_kinds().collect::<Vec<_>>(), ["codex"]);
    let owned = rimz::worktree::discover_owned(&repo).unwrap();
    assert_eq!(args[3..], ["-w", "docs"]);
    assert_eq!(
        owned
            .iter()
            .map(|tree| tree.marker.name.as_str())
            .collect::<Vec<_>>(),
        [args[4].as_str()]
    );
}

#[test]
fn action_failure_keeps_palette_open_and_success_closes_it() {
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(cards(), true);
    state.activate(|_| ChildOutcome::Failure("exit 3: pane is gone\nmore detail".to_owned()));
    assert!(!state.closed);
    assert_eq!(
        state.notice,
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: "exit 3: pane is gone".to_owned(),
        })
    );
    state.activate(|_| ChildOutcome::Success);
    assert!(state.closed);
}

#[test]
fn missing_publication_has_no_candidates_and_names_repair() {
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(Vec::new(), false);
    assert!(state.entries().is_empty());
    assert!(state.active_notice().is_none());
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Warn,
            text: "no sidebar has published this room yet; run `rimz sidebar repair`".to_owned(),
        })
    );
}

#[test]
fn terminal_refusal_names_the_popup_escape() {
    assert_eq!(
        require_terminal(false, false).unwrap_err().to_string(),
        "rimz palette needs a terminal; run `rimz palette --popup`"
    );
    assert!(require_terminal(false, true).is_ok());
    assert!(require_terminal(true, false).is_ok());
}

fn clients(names: &[&str]) -> ClientView {
    ClientView {
        clients: names
            .iter()
            .map(|name| ClientPaneView {
                client_id: MuxClientId::Tmux((*name).to_owned()),
                pane_id: pane(1),
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn tmux_client_refusals_describe_zero_and_multiple_attached_clients() {
    assert_eq!(
        popup_client("room", None, &clients(&[]))
            .unwrap_err()
            .to_string(),
        "no client is attached to session room; attach with `rimz attach`"
    );
    assert_eq!(
        popup_client("room", None, &clients(&["a", "b"]))
            .unwrap_err()
            .to_string(),
        "several clients are attached to session room; pass --client <name>"
    );
    assert_eq!(popup_client("room", None, &clients(&["a"])).unwrap(), "a");
    assert_eq!(popup_client("room", Some("b"), &clients(&[])).unwrap(), "b");
}

#[test]
fn launcher_preserves_mode_room_mux_and_opener_without_popup_flag() {
    let mut args = PaletteArgs {
        mode: SeedMode::Commands,
        session_name: Some("room".to_owned()),
        from_pane: Some(pane(1)),
        popup: true,
        client: Some("a".to_owned()),
        new_worktree: false,
        repeat: false,
    };
    assert_eq!(
        popup_args(&args, "room", rimz::MuxName::Tmux, Some(&pane(1))),
        [
            "palette",
            "--mode",
            "commands",
            "--session-name",
            "room",
            "--mux",
            "tmux",
            "--from-pane",
            "tmux:%1",
        ]
    );
    args.mode = SeedMode::Worktrees;
    assert_eq!(
        popup_args(&args, "room", rimz::MuxName::Tmux, Some(&pane(1))),
        [
            "palette",
            "--mode",
            "worktrees",
            "--session-name",
            "room",
            "--mux",
            "tmux",
            "--from-pane",
            "tmux:%1",
        ]
    );
    args.mode = SeedMode::New;
    args.new_worktree = true;
    assert_eq!(
        popup_args(&args, "room", rimz::MuxName::Tmux, None),
        [
            "palette",
            "--mode",
            "new",
            "--new-worktree",
            "--session-name",
            "room",
            "--mux",
            "tmux"
        ]
    );
    args.mode = SeedMode::Cards;
    args.new_worktree = false;
    args.repeat = true;
    assert_eq!(
        popup_args(&args, "room", rimz::MuxName::Zellij, None),
        [
            "palette",
            "--repeat",
            "--session-name",
            "room",
            "--mux",
            "zellij"
        ]
    );
}

#[derive(Parser)]
struct PaletteCli {
    #[command(flatten)]
    args: PaletteArgs,
}

#[test]
fn repeat_and_new_worktree_refuse_the_modes_they_cannot_run_with() {
    let parse = |args: &[&str]| {
        PaletteCli::try_parse_from(std::iter::once("palette").chain(args.iter().copied()))
            .map(|cli| cli.args)
    };
    for refused in [
        &["--repeat", "--mode", "new"][..],
        &["--repeat", "--new-worktree"],
    ] {
        let error = parse(refused).err().unwrap();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{refused:?}"
        );
    }
    assert!(parse(&["--repeat", "--popup"]).unwrap().repeat);
    let args = parse(&["--mode", "new", "--new-worktree"]).unwrap();
    assert!(check_new_worktree(args.mode, args.new_worktree).is_ok());
    assert!(check_new_worktree(SeedMode::Cards, false).is_ok());
    for mode in [SeedMode::Cards, SeedMode::Commands, SeedMode::Worktrees] {
        let error = check_new_worktree(mode, true).unwrap_err();
        assert_eq!(error.to_string(), "--new-worktree needs --mode new");
        assert!(
            error
                .downcast_ref::<crate::cli::usage::UsageError>()
                .is_some()
        );
    }
}

#[test]
fn last_launch_is_recorded_only_after_a_launch_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("last-launch.json");
    assert_eq!(read_last_launch(&path), None);
    std::fs::write(&path, "{\"args\": [\"agents\"").unwrap();
    assert_eq!(read_last_launch(&path), None);
    let first = [
        "agents",
        "launch",
        "coder",
        "-w",
        "--from-trunk",
        "two words",
    ]
    .map(str::to_owned);
    record_last_launch_if_succeeded(&path, &first, &LaunchChildOutcome::Success);
    assert_eq!(read_last_launch(&path).as_deref(), Some(first.as_slice()));
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(record["launched_at"].as_u64().unwrap() > 0, "{record}");
    let second = ["agents", "launch", "reviewer"].map(str::to_owned);
    record_last_launch_if_succeeded(
        &path,
        &second,
        &LaunchChildOutcome::from_exit(Some(1), "error: boom\n".to_owned()),
    );
    assert_eq!(read_last_launch(&path).as_deref(), Some(first.as_slice()));
    record_last_launch_if_succeeded(
        &path,
        &second,
        &LaunchChildOutcome::from_exit(
            Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
            "error: worktree `old-spike` is not RimZ-managed; rerun in a terminal to confirm entering it\n".to_owned(),
        ),
    );
    assert_eq!(read_last_launch(&path).as_deref(), Some(first.as_slice()));
    record_last_launch_if_succeeded(
        &path,
        &second,
        &LaunchChildOutcome::SpawnError("enoent".to_owned()),
    );
    assert_eq!(read_last_launch(&path).as_deref(), Some(first.as_slice()));
}

#[test]
fn renders_complete_cards_selection_and_command_at_normal_and_minimum_size() {
    for (width, height) in [(80, 24), (32, 8)] {
        for no_color in [false, true] {
            let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, no_color);
            let mut state = PaletteState::new(Mode::Cards, None, "room");
            let mut source = cards();
            if width == 32 {
                source[0].target = "@coder-with-a-long-handle#feature".to_owned();
            }
            state.refresh(source, true);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    render(frame, &mut state, &theme);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let lines = (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            let screen = lines.join("\n");
            assert!(screen.contains("[Agents]"), "{screen}");
            assert!(screen.contains('▶'), "{screen}");
            assert!(lines.last().unwrap().contains("rimz"), "{screen}");
            if width == 32 {
                assert!(state.footer().len() > usize::from(width));
                assert!(lines.last().unwrap().contains('…'), "{screen}");
            }
            if width == 80 {
                assert!(screen.contains("@coder"), "{screen}");
                assert!(screen.contains("⢿ working"), "{screen}");
                assert!(screen.contains("#42"), "{screen}");
                assert!(screen.contains("#feature"), "{screen}");
                assert!(screen.contains("ship the popup"), "{screen}");
                assert!(screen.contains('│'), "{screen}");
            }
            if no_color {
                assert!(
                    buffer
                        .content
                        .iter()
                        .all(|cell| cell.fg == ratatui::style::Color::Reset
                            && cell.bg == ratatui::style::Color::Reset)
                );
            } else {
                assert!(
                    buffer
                        .content
                        .iter()
                        .any(|cell| cell.fg != ratatui::style::Color::Reset)
                );
            }
        }
    }
}

#[test]
fn command_target_renders_without_inventing_an_action() {
    let mut state = PaletteState::new(Mode::Commands, None, "room");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), false, true);
    terminal
        .draw(|frame| {
            render(frame, &mut state, &theme);
        })
        .unwrap();
    let text = fixtures::buffer_text(terminal.backend().buffer());
    assert!(!text.contains("FOR "), "{text}");
    assert!(text.contains("ROOM"), "{text}");
    assert!(text.contains("$ rimz agents list"), "{text}");
}

#[test]
fn palette_compact_entry_pins_every_builtin_and_unknown_kind() {
    let builtins: Vec<_> = rimz::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut without_compact = Vec::new();
    for definition in builtins {
        let kind = definition.spec().kind;
        let mut state = agent(1, Some("coder"), None);
        state.kind = rimz::ids::AgentKind::new_unchecked(kind);
        let mut card_row = row(1, Some("coder"));
        card_row.id = state.agent_id.to_string();
        card_row.name = kind.to_owned();
        let snap = snapshot(vec![state], vec![card_row]);
        let found = candidates(&snap);
        assert_eq!(found.len(), 1, "{kind}");
        if !found[0].compact {
            without_compact.push(kind);
        }
    }
    without_compact.sort_unstable();
    assert_eq!(without_compact, ["amp"]);

    let mut unknown = agent(2, Some("unknown"), None);
    unknown.kind = rimz::ids::AgentKind::new_unchecked("unregistered-plugin");
    let mut unknown_row = row(2, Some("unknown"));
    unknown_row.id = unknown.agent_id.to_string();
    unknown_row.name = "unregistered-plugin".to_owned();
    let snap = snapshot(vec![unknown], vec![unknown_row]);
    let found = candidates(&snap);
    assert_eq!(found.len(), 1);
    assert!(!found[0].compact);

    let _plugins = rimz::agents::registry::overlay_test_plugins(&[
        ("testbot", rimz::agents::registry::TEST_FULL_PLUGIN_MANIFEST),
        (
            "minimalbot",
            rimz::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
        ),
        (
            "noturnstartbot",
            r#"protocol = 1
kind = "noturnstartbot"
display-name = "No Turn Start Bot"
process-names = ["noturnstartbot"]
emits = ["session_start"]
setup-doc = "README.md"
[launch]
bin = "noturnstartbot"
compact-command = "/compact"
"#,
        ),
    ]);
    for (id, kind, expected) in [
        (3, "testbot", true),
        (4, "minimalbot", false),
        (5, "noturnstartbot", false),
    ] {
        let mut state = agent(id, Some(kind), None);
        state.kind = rimz::ids::AgentKind::new_unchecked(kind);
        let mut card_row = row(id, Some(kind));
        card_row.id = state.agent_id.to_string();
        card_row.name = kind.to_owned();
        let snap = snapshot(vec![state], vec![card_row]);
        let found = candidates(&snap);
        assert_eq!(found.len(), 1, "plugin {kind}");
        assert_eq!(found[0].compact, expected, "plugin {kind}");
    }
}

#[test]
fn fuzzy_match_returns_matched_char_indices_and_handles_case() {
    let empty = fuzzy_match("", "anything").expect("empty query matches");
    assert_eq!(empty.score, 0);
    assert!(empty.indices.is_empty());

    let matched = fuzzy_match("cpe", "Card Popup Engine").expect("subsequence matches");
    assert_eq!(matched.indices, vec![0, 5, 11]);
    assert!(fuzzy_match("cxz", "Card Popup Engine").is_none());

    let contiguous = fuzzy_match("pal", "palette").expect("prefix matches");
    let scattered = fuzzy_match("pal", "p_a_l").expect("scattered matches");
    assert_eq!(contiguous.indices, vec![0, 1, 2]);
    assert_eq!(scattered.indices, vec![0, 2, 4]);
    assert!(contiguous.score > scattered.score);
}

#[test]
fn score_card_reports_winning_field_in_priority_order_with_spans() {
    let mut card = cards().remove(0);
    card.label = "@tidy-valley".to_owned();
    card.name = "pet-fox".to_owned();
    card.kind = "claude".to_owned();
    card.worktree = "engine-dedup".to_owned();
    card.branch = "fix/engine-branch".to_owned();
    card.pr = Some(2149);
    card.description = "cli engine debt".to_owned();

    let by_label = score_card("tidy", &card).expect("label match");
    assert_eq!(by_label.field, CardField::Label);
    assert_eq!(by_label.matched.indices, vec![1, 2, 3, 4]);

    let by_name = score_card("fox", &card).expect("pet name match");
    assert_eq!(by_name.field, CardField::Name);
    assert_eq!(by_name.matched.indices, vec![4, 5, 6]);

    let by_kind = score_card("clau", &card).expect("kind match");
    assert_eq!(by_kind.field, CardField::Kind);
    assert_eq!(by_kind.matched.indices, vec![0, 1, 2, 3]);

    let by_worktree = score_card("engine", &card).expect("worktree wins before branch/desc");
    assert_eq!(by_worktree.field, CardField::Worktree);
    assert_eq!(by_worktree.matched.indices, vec![0, 1, 2, 3, 4, 5]);

    let by_branch = score_card("fix/", &card).expect("branch match");
    assert_eq!(by_branch.field, CardField::Branch);
    assert_eq!(by_branch.matched.indices, vec![0, 1, 2, 3]);

    let by_pr_digits = score_card("2149", &card).expect("pr digits match");
    assert_eq!(by_pr_digits.field, CardField::Pr);
    assert_eq!(by_pr_digits.matched.indices, vec![1, 2, 3, 4]);

    let by_pr_hash = score_card("#2149", &card).expect("pr hash match");
    assert_eq!(by_pr_hash.field, CardField::Pr);
    assert_eq!(by_pr_hash.matched.indices, vec![0, 1, 2, 3, 4]);

    let by_desc = score_card("debt", &card).expect("description match");
    assert_eq!(by_desc.field, CardField::Description);
    assert_eq!(by_desc.matched.indices, vec![11, 12, 13, 14]);
}

#[test]
fn score_profile_reports_winning_field_and_description_excerpt_frames_match() {
    let catalog = fixtures::fixture_catalog();
    let profile = Profile {
        name: "conductor".to_owned(),
        kind: "antigravity".to_owned(),
        brand_kind: Some("antigravity".to_owned()),
        model: "neon".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Designs, writes, or fixes RimZ schedules (cron or condition loop tasks) and workflows (workflow.js, step prompts, checks, and replay tests).".to_owned(),
    };
    let by_name = score_profile("cond", &profile, &catalog).expect("name match");
    assert_eq!(by_name.field, ProfileField::Name);
    assert_eq!(by_name.matched.indices, vec![0, 1, 2, 3]);

    let by_model = score_profile("neon", &profile, &catalog).expect("model match");
    assert_eq!(by_model.field, ProfileField::Model);
    assert_eq!(by_model.matched.indices, vec![0, 1, 2, 3]);

    let by_alias = score_profile("gemini-4-neon", &profile, &catalog).expect("model alias match");
    assert_eq!(by_alias.field, ProfileField::ModelAlias);

    let by_desc = score_profile("cron", &profile, &catalog).expect("description match");
    assert_eq!(by_desc.field, ProfileField::Description);

    let (excerpt, indices) =
        description_excerpt(&profile.description, &by_desc.matched.indices, 39);
    assert_eq!(excerpt, "…RimZ schedules (cron or condition loo…");
    let chars: Vec<char> = excerpt.chars().collect();
    let highlighted: String = indices.iter().map(|&idx| chars[idx]).collect();
    assert_eq!(highlighted, "cron");

    let (head, head_indices) = description_excerpt(&profile.description, &[0, 1, 2], 20);
    assert!(
        head.starts_with("Des"),
        "start match needs no leading ellipsis: {head}"
    );
    assert_eq!(head_indices, vec![0, 1, 2]);
}

#[test]
fn commands_match_displayed_text_without_rimz_room_pin_or_target() {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "rimz-7552");
    state.refresh(cards(), true);

    for hidden in [">session", ">rimz", ">@coder", ">7552"] {
        state.set_query(hidden.to_owned());
        assert!(
            state.entries().is_empty(),
            "{hidden} must not match hidden argv segments: {:?}",
            labels(&state)
        );
    }

    state.set_query(">sidebar walk next".to_owned());
    let entries = state.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].label, "sidebar walk next");
    assert_eq!(
        state.footer(),
        "$ rimz sidebar walk next --session-name rimz-7552"
    );

    state.set_query(">restart".to_owned());
    let entries = state.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].label, "agents restart");
    assert_eq!(state.footer(), "$ rimz agents restart @coder#feature");
}

#[test]
fn key_state_machine_filters_in_typing_and_navigates_with_jk_slash_ctrl_u_and_paging() {
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    let mut many = cards();
    for idx in 3..=10 {
        let mut extra = many[0].clone();
        extra.id = format!("card-{idx}");
        extra.label = format!("@agent-{idx}");
        many.push(extra);
    }
    state.refresh(many, true);

    // Typing always filters: plain j/k insert text, never move selection.
    assert_eq!(
        state.handle_key(KeyCode::Char('j'), KeyModifiers::NONE, 4),
        KeyOutcome::Continue
    );
    assert_eq!(state.query, "j");
    assert_eq!(state.selected, 0);

    // Ctrl-u clears the query and keeps Typing mode.
    assert_eq!(
        state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 4),
        KeyOutcome::Continue
    );
    assert_eq!(state.query, "");
    assert_eq!(state.input_mode, InputMode::Typing);

    // Arrows, Ctrl-n/p, Ctrl-j/k, PgDn/PgUp move selection while typing; Tab and Shift-Tab do
    // nothing.
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 4);
    assert_eq!(state.selected, 1);
    state.handle_key(KeyCode::Char('n'), KeyModifiers::CONTROL, 4);
    assert_eq!(state.selected, 2);
    state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 4);
    assert_eq!(state.selected, 3);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert_eq!(state.query, "");
    state.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL, 4);
    assert_eq!(state.selected, 2);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert_eq!(state.query, "");
    state.handle_key(KeyCode::Char('p'), KeyModifiers::CONTROL, 4);
    assert_eq!(state.selected, 1);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 4);
    assert_eq!(state.selected, 0);
    state.handle_key(KeyCode::PageDown, KeyModifiers::NONE, 4);
    assert_eq!(state.selected, 4);
    state.handle_key(KeyCode::PageUp, KeyModifiers::NONE, 4);
    assert_eq!(state.selected, 0);
    assert_eq!(
        state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 4),
        KeyOutcome::Continue
    );
    assert_eq!(state.selected, 0);
    assert_eq!(state.query, "");
    assert_eq!(
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 4),
        KeyOutcome::Continue
    );
    assert!(state.card_actions().is_some());
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 4),
        KeyOutcome::Continue
    );
    assert!(state.card_actions().is_none());
    assert_eq!(state.selected, 0);
    assert_eq!(state.query, "");

    // Esc enters Navigating; plain j/k and Ctrl-j/k move, `/` returns to Typing without inserting,
    // other printables return to Typing and insert, Backspace returns to Typing and erases.
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 4),
        KeyOutcome::Continue
    );
    assert_eq!(state.input_mode, InputMode::Navigating);
    state.handle_key(KeyCode::Char('j'), KeyModifiers::NONE, 4);
    assert_eq!(state.selected, 1);
    assert_eq!(
        state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 4),
        KeyOutcome::Continue
    );
    assert_eq!(state.selected, 2);
    assert_eq!(state.input_mode, InputMode::Navigating);
    assert_eq!(
        state.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL, 4),
        KeyOutcome::Continue
    );
    assert_eq!(state.selected, 1);
    assert_eq!(state.input_mode, InputMode::Navigating);
    state.handle_key(KeyCode::Char('k'), KeyModifiers::NONE, 4);
    assert_eq!(state.selected, 0);
    state.handle_key(KeyCode::Char('/'), KeyModifiers::NONE, 4);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert_eq!(state.query, "");

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 4);
    assert_eq!(state.input_mode, InputMode::Navigating);
    state.handle_key(KeyCode::Char('r'), KeyModifiers::NONE, 4);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert_eq!(state.query, "r");

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 4);
    state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 4);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert_eq!(state.query, "");

    // Ctrl-u in Navigating clears and returns to Typing, preserving mode prefix in Commands.
    state.set_query(">st".to_owned());
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 4);
    assert_eq!(state.input_mode, InputMode::Navigating);
    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 4);
    assert_eq!(state.input_mode, InputMode::Typing);
    assert_eq!(state.query, ">");

    // Ctrl-c always closes immediately.
    assert_eq!(
        state.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL, 4),
        KeyOutcome::Close
    );
}

#[test]
fn esc_ladder_steps_through_navigation_and_direct_close_states() {
    // Top-level list: Esc -> Navigating -> Close.
    let mut cards_state = PaletteState::new(Mode::Cards, None, "room");
    cards_state.refresh(cards(), true);
    assert_eq!(
        cards_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(cards_state.input_mode, InputMode::Navigating);
    assert_eq!(
        cards_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Close
    );

    // Empty/error/loading states: first Esc closes directly (matches footer `esc close`).
    let mut unpub = PaletteState::new(Mode::Cards, None, "room");
    unpub.refresh(Vec::new(), false);
    assert_eq!(
        unpub.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Close
    );
    let mut loading = PaletteState::new(Mode::New, None, "room");
    assert_eq!(
        loading.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Close
    );

    let mut new_state = launch_state(setup(), None);
    assert_eq!(
        new_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(new_state.input_mode, InputMode::Navigating);
    assert_eq!(
        new_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Close
    );
    new_state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    assert_eq!(new_state.mode(), Mode::Cards);
}

#[test]
fn loading_state_keeps_typed_filter_blocks_enter_and_selects_first_match_on_arrival() {
    let mut state = PaletteState::new(Mode::New, None, "room");
    assert_eq!(
        state.launch_state(),
        &LaunchDataState::Loading { slow: false }
    );
    assert!(state.list_message().is_none());
    assert_eq!(state.footer_command(), ("nothing to run".to_owned(), false));

    // Typing while loading is kept; Enter and movement do nothing.
    for ch in "rev".chars() {
        assert_eq!(
            state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10),
            KeyOutcome::Continue
        );
    }
    assert_eq!(state.query, "+rev");
    assert_eq!(
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );

    // After 150 ms, slow flag flips and list message shows `loading profiles…`.
    assert!(state.mark_launch_loading_slow());
    assert!(!state.mark_launch_loading_slow());
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Muted,
            text: "loading profiles…".to_owned(),
        })
    );

    state.set_launch_state(LaunchDataState::Ready(Box::new(setup())));
    assert_eq!(state.query, "+rev");
    assert_eq!(labels(&state), ["reviewer"]);
    assert_eq!(state.selected, 0);
    assert_eq!(
        state.footer_command(),
        ("$ rimz agents launch reviewer".to_owned(), true)
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
}

#[test]
fn empty_and_error_states_live_in_list_area_and_notices_clear_on_change() {
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.set_read_error("reading the room: boom".to_owned());
    assert!(state.active_notice().is_none());
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Alarm,
            text: "reading the room: boom".to_owned(),
        })
    );

    state.refresh(Vec::new(), true);
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Muted,
            text: "no cards yet".to_owned(),
        })
    );

    state.refresh(cards(), true);
    state.activate(|_| ChildOutcome::Failure("exit status: 1: gone".to_owned()));
    assert!(state.active_notice().is_some());
    // Entering Navigating via Esc preserves the notice.
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(state.active_notice().is_some());
    // Moving selection clears the notice.
    state.handle_key(KeyCode::Char('j'), KeyModifiers::NONE, 10);
    assert!(state.active_notice().is_none());

    let mut bad_cfg = PaletteState::new(Mode::New, None, "room").with_launch_state(
        LaunchDataState::ConfigError("loading machine config: bad".to_owned()),
    );
    assert!(bad_cfg.active_notice().is_none());
    assert_eq!(
        bad_cfg.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Alarm,
            text: "loading machine config: bad".to_owned(),
        })
    );
    assert_eq!(
        bad_cfg.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Close
    );
}

#[test]
fn scroll_and_input_scroll_retain_position_and_reclamp_on_resize() {
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    // 31 rows, selected at row 10, scrolled to 7 (distance 3 from top).
    state.scroll = 7;
    state.clamp_scroll(31, Some(10), 25);
    assert_eq!(
        state.scroll, 6,
        "max scroll for 31 rows in 25 viewport is 6"
    );

    // Shrink viewport to 12: distance from top (10 - 6 = 4) still fits in 12, so scroll stays 6.
    state.clamp_scroll(31, Some(10), 12);
    assert_eq!(state.scroll, 6);

    // Shrink viewport to 4: row 10 no longer fits at scroll 6 (6..10), so reclamps to 7.
    state.clamp_scroll(31, Some(10), 4);
    assert_eq!(state.scroll, 7);

    // Grow viewport to 40 (>= 31): scroll resets to 0.
    state.clamp_scroll(31, Some(10), 40);
    assert_eq!(state.scroll, 0);

    // Input scroll keeps cursor visible when narrowing and relaxes when widening.
    let long = "make the palette footer show the exact launch command";
    state.clamp_input_scroll(long, 20);
    assert!(state.input_scroll > 0);
    let narrowed = state.input_scroll;
    state.clamp_input_scroll(long, 40);
    assert!(state.input_scroll < narrowed);
    state.clamp_input_scroll(long, 80);
    assert_eq!(state.input_scroll, 0);
}

#[test]
fn launch_loader_keeps_typed_text_blocks_enter_flips_slow_at_150ms_and_selects_first_match() {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let worker_barrier = std::sync::Arc::clone(&barrier);
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), "room");
    let mut loader = LaunchLoader::new();
    let started = Instant::now();
    loader.start_with_env(started, &mut state, move || {
        worker_barrier.wait();
        (LaunchDataState::Ready(Box::new(setup())), None)
    });

    assert_eq!(loader.poll_timeout(EVENT_POLL), LAUNCH_POLL_INTERVAL);
    assert_eq!(state.list_message(), None);

    // Typed text is kept while loading; Enter and movement stay inert.
    type_text(&mut state, "rev");
    assert_eq!(state.query, "+rev");
    assert_eq!(
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );

    // Below 150 ms no loading line flashes; at 150 ms it appears once.
    assert!(!loader.poll(
        started + LAUNCH_LOADING_SLOW_AFTER - Duration::from_millis(1),
        &mut state,
        None,
    ));
    assert_eq!(state.list_message(), None);
    assert!(loader.poll(started + LAUNCH_LOADING_SLOW_AFTER, &mut state, None));
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Muted,
            text: "loading profiles…".to_owned(),
        })
    );
    assert!(!loader.poll(
        started + LAUNCH_LOADING_SLOW_AFTER + Duration::from_millis(50),
        &mut state,
        None,
    ));

    // Release the worker and wait for arrival.
    barrier.wait();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !loader.poll(Instant::now(), &mut state, None) {
        assert!(Instant::now() < deadline, "launch worker did not deliver");
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(loader.poll_timeout(EVENT_POLL), EVENT_POLL);
    assert_eq!(state.query, "+rev");
    assert_eq!(labels(&state), ["reviewer"]);
    assert_eq!(state.selected, 0);
    assert_eq!(
        state.footer_command(),
        ("$ rimz agents launch reviewer".to_owned(), true)
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
}

#[test]
fn launch_loader_handles_fast_arrival_no_live_room_and_worker_panic() {
    // Fast arrival lands without ever flashing the slow loading message.
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), "room");
    let mut loader = LaunchLoader::new();
    let started = Instant::now();
    loader.start_with_env(started, &mut state, || {
        (LaunchDataState::Ready(Box::new(setup())), None)
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !loader.poll(started + Duration::from_millis(10), &mut state, None) {
        assert!(Instant::now() < deadline, "fast launch worker did not land");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(labels(&state), ["coder", "reviewer"]);
    assert!(!loader.poll(started + Duration::from_secs(1), &mut state, None));

    // NoLiveRoom lands in the list area with warn tone.
    let mut no_room = PaletteState::new(Mode::New, None, "room");
    let mut no_room_loader = LaunchLoader::new();
    no_room_loader.start_with_env(Instant::now(), &mut no_room, || {
        (LaunchDataState::NoLiveRoom("no live room".to_owned()), None)
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while matches!(no_room.launch_state(), LaunchDataState::Loading { .. }) {
        assert!(Instant::now() < deadline, "no-room worker did not land");
        no_room_loader.poll(Instant::now(), &mut no_room, None);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        no_room.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Warn,
            text: "no live room".to_owned(),
        })
    );
    assert_eq!(no_room.footer(), "nothing to run");

    // A worker panic becomes a ConfigError instead of stalling or crashing the palette.
    let mut panicked = PaletteState::new(Mode::New, None, "room");
    let mut panic_loader = LaunchLoader::new();
    panic_loader.start_with_env(Instant::now(), &mut panicked, || {
        panic!("simulated worker failure")
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while matches!(panicked.launch_state(), LaunchDataState::Loading { .. }) {
        assert!(Instant::now() < deadline, "panicking worker did not settle");
        panic_loader.poll(Instant::now(), &mut panicked, None);
        std::thread::sleep(Duration::from_millis(2));
    }
    let msg = panicked.list_message().expect("config error message");
    assert_eq!(msg.tone, ListMessageTone::Alarm);
    assert!(msg.text.starts_with("loading machine config:"), "{msg:?}");
}

#[test]
fn match_classes_rank_word_hit_before_contiguous_before_scattered_and_keep_ties() {
    // Within a single card, a description word hit beats a higher-priority scattered label hit.
    let mut mixed = cards().remove(0);
    mixed.label = "@carbon-bot".to_owned();
    mixed.worktree = "root".to_owned();
    mixed.branch = "main".to_owned();
    mixed.pr = None;
    mixed.description = "runs cron jobs".to_owned();
    let matched = score_card("cron", &mixed).expect("cron matches");
    assert_eq!(matched.field, CardField::Description);
    assert_eq!(matched.matched.class, MatchClass::WordHit);
    assert_eq!(matched.matched.indices, vec![5, 6, 7, 8]);

    // Within a single string, a later word hit beats an earlier mid-word contiguous hit.
    let word_over_mid = fuzzy_match("st", "restart stop").expect("st matches");
    assert_eq!(word_over_mid.class, MatchClass::WordHit);
    assert_eq!(word_over_mid.indices, vec![8, 9]);
    let mid_word = fuzzy_match("st", "restart").expect("mid-word st matches");
    assert_eq!(mid_word.class, MatchClass::Contiguous);
    assert_eq!(mid_word.indices, vec![2, 3]);
    let scattered = fuzzy_match("st", "sidebar slot 1").expect("scattered st matches");
    assert_eq!(scattered.class, MatchClass::Scattered);

    // Across rows: WordHit(label) > WordHit(desc) > Contiguous(label) > Scattered(label).
    let make_card = |id: &str, label: &str, desc: &str| {
        let mut card = cards().remove(0);
        card.id = id.to_owned();
        card.label = label.to_owned();
        card.worktree = "root".to_owned();
        card.branch = "main".to_owned();
        card.pr = None;
        card.description = desc.to_owned();
        card
    };
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(
        vec![
            make_card("scattered", "@carbon-bot", "other"),
            make_card("contiguous", "@acron-bot", "other"),
            make_card("word-desc-1", "@alpha", "runs cron jobs"),
            make_card("word-desc-2", "@beta", "runs cron tasks"),
            make_card("word-label", "@cron-runner", "other"),
        ],
        true,
    );
    state.set_query("cron".to_owned());
    let ordered: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(
        ordered,
        [
            "word-label",
            "word-desc-1",
            "word-desc-2",
            "contiguous",
            "scattered"
        ]
    );

    // Every word-boundary separator (start, space, -, _, /, ., @, #) outranks mid-word contiguous.
    for (boundary, text) in [
        ("start", "cronjob"),
        ("space", "run cron"),
        ("hyphen", "run-cron"),
        ("underscore", "run_cron"),
        ("slash", "run/cron"),
        ("dot", "run.cron"),
        ("at", "@cron"),
        ("hash", "#cron"),
    ] {
        let mut st = PaletteState::new(Mode::Cards, None, "room");
        st.refresh(
            vec![
                make_card("mid", "@acron", "other"),
                make_card("hit", text, "other"),
            ],
            true,
        );
        st.set_query("cron".to_owned());
        let ids: Vec<String> = st.entries().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["hit", "mid"], "boundary {boundary}: {text}");
    }
}

#[test]
fn scattered_matches_are_excluded_in_prose_and_allowed_in_identity_fields() {
    // Card description is prose: contiguous matches, scattered is excluded.
    let mut card = cards().remove(0);
    card.label = "@alpha".to_owned();
    card.name = "pet-fox".to_owned();
    card.kind = "codex".to_owned();
    card.worktree = "feature".to_owned();
    card.branch = "feature/keyboard".to_owned();
    card.pr = Some(42);
    card.description = "ship the popup".to_owned();
    assert!(score_card("shppp", &card).is_none());
    let desc_hit = score_card("popup", &card).expect("contiguous prose matches");
    assert_eq!(desc_hit.field, CardField::Description);
    for identity_query in ["alp", "pfx", "cdx", "ftr", "ftr/kyb", "42"] {
        assert!(
            score_card(identity_query, &card).is_some(),
            "identity query {identity_query} must still match"
        );
    }

    let catalog = fixtures::fixture_catalog();
    let prof = Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "gemini-4-carbon".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Investigates crashes, regressions, and flakes.".to_owned(),
    };
    assert!(score_profile("invcr", &prof, &catalog).is_none());
    assert_eq!(
        score_profile("crash", &prof, &catalog)
            .expect("contiguous desc")
            .field,
        ProfileField::Description
    );
    assert_eq!(
        score_profile("bstm", &prof, &catalog)
            .expect("scattered name")
            .field,
        ProfileField::Name
    );
    assert_eq!(
        score_profile("g4c", &prof, &catalog)
            .expect("scattered model alias")
            .field,
        ProfileField::ModelAlias
    );

    assert!(score_worktree_scope("2146", "stage-file", "stage-file", Some(2146)).is_some());
    assert!(score_worktree_scope("rt", "root", "main", None).is_some());
    let key = rimz::config::CombinationKey::new(rimz::config::CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        fast: Some(true),
        ..rimz::config::CombinationFields::default()
    })
    .unwrap();
    let row = RecentRow {
        key: key.clone(),
        member_keys: vec![key],
        pinned: false,
        stats: None,
    };
    let display = recent_display(&row.key, &prof, &catalog, None);
    assert_eq!(
        score_recent("nn", &row, &prof, &display, &catalog)
            .expect("scattered recent model")
            .field,
        RecentField::Model
    );
    assert_eq!(
        score_recent("fst", &row, &prof, &display, &catalog)
            .expect("scattered recent extra")
            .field,
        RecentField::Extra(0)
    );
}

#[test]
fn commands_keep_group_order_and_rank_by_class_then_score_inside_each_group() {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    state.refresh(cards(), true);
    state.set_query(">st".to_owned());
    let got = labels(&state);
    assert_eq!(
        got,
        vec![
            // FOR group: WordHit (`agents stop`), Contiguous (`agents restart`), Scattered
            // (`agents compact`)
            "agents stop",
            "agents restart",
            "agents compact",
            // ROOM group: WordHit (`stats`), Contiguous (`teams list`, `agents list`, `worktree
            // list`)
            "stats",
            "teams list",
            "agents list",
            "worktree list",
            // SIDEBAR group: Contiguous (`sidebar last`), Scattered (`sidebar slot 1..9`, `sidebar
            // walk next`)
            "sidebar last",
            "sidebar slot 1",
            "sidebar slot 2",
            "sidebar slot 3",
            "sidebar slot 4",
            "sidebar slot 5",
            "sidebar slot 6",
            "sidebar slot 7",
            "sidebar slot 8",
            "sidebar slot 9",
            "sidebar walk next",
        ]
    );
}

fn footer_row(state: &mut PaletteState, width: u16, height: u16) -> String {
    let buf = fixtures::render_state_buffer(state, width, height, true);
    (0..width).map(|x| buf[(x, height - 1)].symbol()).collect()
}

#[test]
fn navigating_footer_puts_esc_consequence_first_across_populated_and_empty_states() {
    let mut cards_state = PaletteState::new(Mode::Cards, None, "room");
    cards_state.refresh(cards(), true);
    cards_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(cards_state.input_mode, InputMode::Navigating);
    assert!(
        footer_row(&mut cards_state, 100, 30)
            .ends_with("  esc close  ⏎ go to pane  ⇥ actions  / type  j k move "),
        "populated Agents navigating must put esc close first: {:?}",
        footer_row(&mut cards_state, 100, 30)
    );

    // Empty / no-match navigating on top-level puts esc close first.
    cards_state.set_query("zzzz-no-match".to_owned());
    cards_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(
        footer_row(&mut cards_state, 100, 30).ends_with("  esc close  ⌫ erase  / type "),
        "empty Agents navigating must put esc close first: {:?}",
        footer_row(&mut cards_state, 100, 30)
    );

    let mut new_state = launch_state(setup(), None);
    new_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(
        footer_row(&mut new_state, 100, 30)
            .ends_with("  esc close  ⏎ launch  ⇥ options  / type  j k move "),
        "populated New navigating must put esc close first: {:?}",
        footer_row(&mut new_state, 100, 30)
    );
    new_state.set_query("+zzzz".to_owned());
    new_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(
        footer_row(&mut new_state, 100, 30).ends_with("  esc close  ⌫ erase  / type "),
        "empty New navigating must put esc close first: {:?}",
        footer_row(&mut new_state, 100, 30)
    );

    // Narrow Commands navigating drops hints from the right while keeping `esc close` first.
    let mut cmd_state = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    cmd_state.refresh(cards(), true);
    cmd_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    let mid_cmd = footer_row(&mut cmd_state, 60, 16);
    assert!(
        mid_cmd.ends_with("  esc close  ⏎ run  / type "),
        "60-col Commands navigating drops rightmost `j k move` first: {mid_cmd:?}"
    );
    let narrow_cmd = footer_row(&mut cmd_state, 48, 16);
    assert!(
        narrow_cmd.ends_with("  esc close "),
        "48-col Commands navigating keeps `esc close`: {narrow_cmd:?}"
    );
}

#[test]
fn footer_fitting_cuts_prompt_then_drops_right_hints_then_middle_cuts_protecting_first_hint() {
    let long_prompt =
        "make the palette footer show the exact launch command, then check it against the CLI";
    let action = Action {
        args: vec![
            "agents".into(),
            "launch".into(),
            "brainstormer".into(),
            "-w".into(),
            "engine-dedup".into(),
            "--prompt".into(),
            long_prompt.into(),
        ],
        effect: Effect::Launch,
    };
    let cmd = format!("$ {}", action.command_line());
    let prompt = action.split_trailing_prompt().unwrap();

    let (fitted, hints, pad) = ui::fit_footer(
        &cmd,
        Some((&prompt.0, &prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        100,
    );
    assert_eq!(
        fitted,
        "$ rimz agents launch brainstormer -w engine-dedup --prompt 'make the palette…'"
    );
    assert_eq!(hints, vec![("⏎", "launch"), ("esc", "back")]);
    assert_eq!(pad, 1);

    let (fitted60, hints60, pad60) = ui::fit_footer(
        &cmd,
        Some((&prompt.0, &prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        60,
    );
    assert_eq!(
        fitted60,
        "$ rimz agents launch bra…ngine-dedup --prompt '…'"
    );
    assert_eq!(hints60, vec![("⏎", "launch")]);
    assert_eq!(pad60, 0);

    let (exact_cmd, exact_hints, exact_pad) = ui::fit_footer(
        "$ rimz agents launch brainstormer -w engine-dedup",
        None,
        vec![("esc", "back"), ("⏎", "launch")],
        60,
    );
    assert_eq!(
        exact_cmd,
        "$ rimz agents launch brainstormer -w engine-dedup"
    );
    assert_eq!(exact_hints, vec![("esc", "back")]);
    assert_eq!(exact_pad, 0);

    // 24-column floor: below 24 cols (32x8 with 12-col `⏎ go to pane` -> 17 cols) drops the
    // first hint; at exactly 24 cols (32x8 with 5-col `⏎ run` -> 24 cols) keeps it.
    let mut narrow_cards = PaletteState::new(Mode::Cards, None, "room");
    narrow_cards.refresh(cards(), true);
    let narrow_cards_footer = footer_row(&mut narrow_cards, 32, 8);
    assert!(
        !narrow_cards_footer.contains("go to pane"),
        "below 24-col floor the first hint must drop: {narrow_cards_footer:?}"
    );

    let mut narrow_cmd = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    narrow_cmd.refresh(cards(), true);
    narrow_cmd.set_query(">restart".to_owned());
    let narrow_cmd_footer = footer_row(&mut narrow_cmd, 32, 8);
    assert!(
        narrow_cmd_footer.ends_with("  ⏎ run"),
        "at the 24-col floor `⏎ run` must survive: {narrow_cmd_footer:?}"
    );
}

#[test]
fn footer_prompt_cut_works_for_apostrophe_and_single_token_prompts() {
    let build_action = |profile: &str, tree: &str, text: &str| Action {
        args: vec![
            "agents".into(),
            "launch".into(),
            profile.into(),
            "-w".into(),
            tree.into(),
            "--prompt".into(),
            text.into(),
        ],
        effect: Effect::Launch,
    };

    let apostrophe =
        "don't drop the launch hint when shortening a prompt with an apostrophe for the footer";
    let single_token = "https://example.com/very/long/single-token/prompt/without/spaces/that/exceeds/footer/width";

    let apo = build_action("brainstormer", "engine-dedup", apostrophe);
    let apo_cmd = format!("$ {}", apo.command_line());
    let apo_prompt = apo.split_trailing_prompt().unwrap();
    assert_eq!(
        apo_cmd,
        "$ rimz agents launch brainstormer -w engine-dedup --prompt 'don'\\''t drop the launch hint when shortening a prompt with an apostrophe for the footer'"
    );
    let tok = build_action("brainstormer", "engine-dedup", single_token);
    let tok_cmd = format!("$ {}", tok.command_line());
    let tok_prompt = tok.split_trailing_prompt().unwrap();
    assert_eq!(
        tok_cmd,
        format!("$ rimz agents launch brainstormer -w engine-dedup --prompt {single_token}")
    );

    let (apo100, hints100, pad100) = ui::fit_footer(
        &apo_cmd,
        Some((&apo_prompt.0, &apo_prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        100,
    );
    assert_eq!(
        apo100,
        "$ rimz agents launch brainstormer -w engine-dedup --prompt 'don'\\''t drop th…'"
    );
    assert_eq!(hints100, vec![("⏎", "launch"), ("esc", "back")]);
    assert_eq!(pad100, 1);

    let (tok100, _, _) = ui::fit_footer(
        &tok_cmd,
        Some((&tok_prompt.0, &tok_prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        100,
    );
    assert_eq!(
        tok100,
        "$ rimz agents launch brainstormer -w engine-dedup --prompt 'https://example.…'"
    );

    let (apo60, hints60, _) = ui::fit_footer(
        &apo_cmd,
        Some((&apo_prompt.0, &apo_prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        60,
    );
    assert_eq!(apo60, "$ rimz agents launch bra…ngine-dedup --prompt '…'");
    assert_eq!(hints60, vec![("⏎", "launch")]);

    let (tok60, _, _) = ui::fit_footer(
        &tok_cmd,
        Some((&tok_prompt.0, &tok_prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        60,
    );
    assert_eq!(tok60, "$ rimz agents launch bra…ngine-dedup --prompt '…'");

    let short_apo = build_action("dev", "api", "it's a very long prompt with quotes");
    let short_apo_cmd = format!("$ {}", short_apo.command_line());
    let short_apo_prompt = short_apo.split_trailing_prompt().unwrap();
    let (sa60, sa_hints, sa_pad) = ui::fit_footer(
        &short_apo_cmd,
        Some((&short_apo_prompt.0, &short_apo_prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        60,
    );
    assert_eq!(sa60, "$ rimz agents launch dev -w api --prompt 'it…'");
    assert_eq!(sa_hints, vec![("⏎", "launch")]);
    assert_eq!(sa_pad, 1);

    let short_tok = build_action("dev", "api", single_token);
    let short_tok_cmd = format!("$ {}", short_tok.command_line());
    let short_tok_prompt = short_tok.split_trailing_prompt().unwrap();
    let (st60, _, _) = ui::fit_footer(
        &short_tok_cmd,
        Some((&short_tok_prompt.0, &short_tok_prompt.1)),
        vec![("⏎", "launch"), ("esc", "back")],
        60,
    );
    assert_eq!(st60, "$ rimz agents launch dev -w api --prompt 'http…'");

    let eq_action = Action {
        args: vec![
            "agents".into(),
            "launch".into(),
            "brainstormer".into(),
            "-w".into(),
            "engine-dedup".into(),
            format!("--prompt={apostrophe}"),
        ],
        effect: Effect::Launch,
    };
    assert_eq!(
        eq_action.split_trailing_prompt(),
        Some((
            "$ rimz agents launch brainstormer -w engine-dedup --prompt=".to_owned(),
            apostrophe.to_owned(),
        ))
    );
}

#[test]
fn wrap_lines_keeps_backticked_span_on_one_line_when_it_fits() {
    let mut unpub = PaletteState::new(Mode::Cards, None, "room");
    unpub.refresh(Vec::new(), false);

    // At both 100x30 (list content 55) and 60x16 (list content 57), wrap before the backticked
    // command so `` `rimz sidebar repair` `` stays unbroken on one line.
    for (width, height, first_body_y) in [(100u16, 30u16, 3u16), (60u16, 16u16, 2u16)] {
        let buf = fixtures::render_state_buffer(&mut unpub, width, height, true);
        let row = |y: u16| -> String { (0..width).map(|x| buf[(x, y)].symbol()).collect() };
        let line1 = row(first_body_y);
        let line2 = row(first_body_y + 1);
        assert!(
            line1.contains("no sidebar has published this room yet; run")
                && !line1.contains("`rimz"),
            "{width}x{height} line 1 should wrap before backticked span: {line1:?}"
        );
        assert!(
            line2.contains("`rimz sidebar repair`"),
            "{width}x{height} line 2 should hold whole backticked span: {line2:?}"
        );
    }

    // When a backticked span is wider than the column, fall back to word wrapping instead of
    // splitting words mid-token, and handle unmatched backticks normally.
    let mut narrow = PaletteState::new(Mode::Cards, None, "room");
    narrow.set_read_error(
        "run `rimz agents launch brainstormer --from-trunk` or check `unmatched".to_owned(),
    );
    let buf = fixtures::render_state_buffer(&mut narrow, 32, 8, true);
    let text = fixtures::buffer_text(&buf);
    assert!(
        text.contains("brainstormer"),
        "oversized backticked span should still wrap on word boundaries: {text:?}"
    );
}

#[test]
fn right_aligned_columns_leave_a_blank_column_before_scroll_gutter() {
    let now = fixtures::fixture_now();
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    let mut many = Vec::new();
    for id in 1..=16u32 {
        let mut card = cards().remove(0);
        card.id = id.to_string();
        card.label = format!("@agent-{id:02}");
        card.status = "idle".to_owned();
        card.status_head = status_head_from_str(true, "idle");
        card.age_clock = RowAgeClock::Activity(inbox_sub_hours(now, 2));
        many.push(card);
    }
    state.refresh(many, true);
    state.tick_ages(now);
    let buf = fixtures::render_state_buffer(&mut state, 60, 16, true);
    assert_eq!(buf[(59, 13)].symbol(), "↓", "gutter col 59 holds ↓");
    assert_eq!(
        buf[(58, 13)].symbol(),
        " ",
        "col 58 between age and scroll gutter must stay blank"
    );
    let row_line: String = (0..60).map(|x| buf[(x, 13)].symbol()).collect();
    assert!(
        row_line.ends_with("2h ↓"),
        "age must sit one column left of scroll gutter: {row_line:?}"
    );
}

#[test]
fn header_counts_appear_only_when_list_has_two_or_more_groups() {
    // Single-group PROFILES omits header count (input line already carries `2`).
    let mut profiles = launch_state(setup(), None);
    let buf = fixtures::render_state_buffer(&mut profiles, 100, 30, true);
    let header_line: String = (0..58).map(|x| buf[(x, 3)].symbol()).collect();
    assert_eq!(
        header_line.trim(),
        "PROFILES",
        "single-group PROFILES must not repeat count: {header_line:?}"
    );

    let mut with_recent = setup();
    let key = rimz::config::CombinationKey::for_profile("coder").unwrap();
    with_recent.history.pins.push(RecentRow {
        key: key.clone(),
        member_keys: vec![key],
        pinned: true,
        stats: None,
    });
    let mut two_groups = launch_state(with_recent, None);
    let buf = fixtures::render_state_buffer(&mut two_groups, 100, 30, true);
    let recent_header: String = (0..58).map(|x| buf[(x, 3)].symbol()).collect();
    let profiles_header: String = (0..58).map(|x| buf[(x, 5)].symbol()).collect();
    assert!(
        recent_header.contains("RECENT") && recent_header.trim_end().ends_with('1'),
        "two-group RECENT must show count: {recent_header:?}"
    );
    assert!(
        profiles_header.contains("PROFILES") && profiles_header.trim_end().ends_with('2'),
        "two-group PROFILES must show count: {profiles_header:?}"
    );
}

#[test]
fn commands_read_error_keeps_sidebar_selection_and_shows_alarm_notice() {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    state.refresh(cards(), true);
    let slot_idx = state
        .entries()
        .iter()
        .position(|entry| entry.label == "sidebar slot 4")
        .expect("sidebar slot 4 should be present");
    state.selected = slot_idx;
    let expected_args = state.selected_action().expect("action").args;

    let err = "reading the room: unexpected EOF".to_owned();
    state.set_read_error(err.clone());

    assert_eq!(
        state
            .selected_action()
            .expect("action after read error")
            .args,
        expected_args,
        "SIDEBAR command must stay selected after FOR rows drop on read error"
    );
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: err.clone(),
        })
    );
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let notice_row: String = (0..100).map(|x| buf[(x, 28)].symbol()).collect();
    assert!(
        notice_row.contains("✗ reading the room: unexpected EOF"),
        "Commands notice line should show the read error: {notice_row:?}"
    );

    // Recovering on a later refresh clears the read-error notice and keeps the same command.
    state.refresh(cards(), true);
    assert_eq!(state.active_notice(), None);
    assert_eq!(
        state.selected_action().expect("action after recovery").args,
        expected_args
    );
}

#[test]
fn commands_read_error_keeps_the_chosen_target_for_the_next_refresh() {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "room");
    state.refresh(cards(), true);
    state.move_selection(1);
    state.set_query(">".to_owned());
    let chosen = state.target().expect("chosen target").id.clone();
    let mut opener = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    opener.refresh(cards(), true);
    assert_ne!(
        opener.target().map(|card| card.id.clone()),
        Some(chosen.clone()),
        "the chosen target must differ from the opener's card"
    );

    state.set_read_error("reading the room: unexpected EOF".to_owned());
    state.refresh(cards(), true);

    assert_eq!(
        state.target().map(|card| card.id.clone()),
        Some(chosen),
        "a read error must not hand the commands to the opener's card"
    );
}

#[test]
fn commands_read_error_resets_lost_for_selection_and_yields_to_action_notice() {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(1)), "room");
    state.refresh(cards(), true);
    let restart_idx = state
        .entries()
        .iter()
        .position(|entry| entry.label == "agents restart")
        .expect("FOR target command should be present");
    state.selected = restart_idx;

    let read_err = "reading the room: corrupt snapshot".to_owned();
    state.set_read_error(read_err.clone());

    assert_eq!(state.selected, 0, "lost FOR selection should fall to row 0");
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: read_err.clone(),
        })
    );

    // An action failure notice takes precedence over the read error, and moving selection clears
    // the action notice back to the active read-error notice.
    state.activate(|_| ChildOutcome::Failure("exit status: 1: action failed".to_owned()));
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: "exit status: 1: action failed".to_owned(),
        })
    );
    state.move_selection(1);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: read_err,
        })
    );
}

#[test]
fn navigating_returns_to_typing_when_room_update_enters_direct_close() {
    let mut err_state = PaletteState::new(Mode::Cards, Some(pane(1)), "room");
    err_state.refresh(cards(), true);
    err_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(err_state.input_mode, InputMode::Navigating);

    err_state.set_read_error("reading the room: permission denied".to_owned());
    assert!(err_state.is_direct_esc_close());
    assert_eq!(
        err_state.input_mode,
        InputMode::Typing,
        "read error turning Agents into direct-close must exit Navigating"
    );
    let buf = fixtures::render_state_buffer(&mut err_state, 100, 30, true);
    let input_row: String = (0..100).map(|x| buf[(x, 1)].symbol()).collect();
    assert!(
        !input_row.contains("j/k"),
        "direct-close read error must not show j/k badge: {input_row:?}"
    );
    assert_eq!(
        err_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Close
    );

    let mut empty_state = PaletteState::new(Mode::Cards, Some(pane(1)), "room");
    empty_state.refresh(cards(), true);
    empty_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(empty_state.input_mode, InputMode::Navigating);
    empty_state.refresh(Vec::new(), true);
    assert!(empty_state.is_direct_esc_close());
    assert_eq!(
        empty_state.input_mode,
        InputMode::Typing,
        "emptying the room in Agents must exit Navigating"
    );
}

#[test]
fn put_styled_segments_attaches_combining_marks_to_previous_cell() {
    let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 2));
    let style = ratatui::style::Style::default();
    let end = super::ui::put_styled_segments(
        &mut buf,
        0,
        0,
        10,
        &[super::ui::StyledSeg::plain("cafe\u{0301}", style)],
        style,
    );
    assert_eq!(end, 4, "combining mark must not advance column width");
    assert_eq!(buf[(0, 0)].symbol(), "c");
    assert_eq!(buf[(1, 0)].symbol(), "a");
    assert_eq!(buf[(2, 0)].symbol(), "f");
    assert_eq!(
        buf[(3, 0)].symbol(),
        "e\u{0301}",
        "combining acute must join the previous cell's symbol"
    );

    // Truncating right after a base+combining cluster keeps the combining mark before `…`.
    let end_trunc = super::ui::put_styled_segments(
        &mut buf,
        0,
        1,
        5,
        &[super::ui::StyledSeg::plain("cafe\u{0301} latte", style)],
        style,
    );
    assert_eq!(end_trunc, 5);
    assert_eq!(buf[(3, 1)].symbol(), "e\u{0301}");
    assert_eq!(buf[(4, 1)].symbol(), "…");
}

#[test]
fn recents_fold_alias_spellings_skip_shared_aliases_and_ctrl_x_forgets_all_member_keys() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_FOLD_CASE";
    let test_name = concat!(
        module_path!(),
        "::recents_fold_alias_spellings_skip_shared_aliases_and_ctrl_x_forgets_all_member_keys"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use rimz::config::{CombinationFields, CombinationKey, MachineConfig};
    use rimz::launch_history::{self, LaunchOrigin};

    let now = fixtures::fixture_now();
    let earlier = now
        .checked_sub(jiff::SignedDuration::from_hours(4))
        .unwrap();
    let later = now
        .checked_sub(jiff::SignedDuration::from_hours(2))
        .unwrap();
    let catalog = fixtures::fixture_catalog();

    let neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let alias = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("gemini-4-neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    for _ in 0..6 {
        launch_history::record(&neon, LaunchOrigin::Palette, earlier).unwrap();
    }
    for _ in 0..3 {
        launch_history::record(&alias, LaunchOrigin::Shell, later).unwrap();
    }

    let view = launch_history::view(now, |name| name == "brainstormer").unwrap();
    assert_eq!(view.recents.len(), 2, "raw history keeps both spellings");
    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let folded = FoldedHistory::from_view(view, &s.profiles, &catalog);
    assert_eq!(folded.recents.len(), 1, "aliases fold into one row");
    let merged = &folded.recents[0];
    assert_eq!(merged.key, neon);
    assert_eq!(merged.member_keys.len(), 2);
    let stats = merged.stats.as_ref().expect("merged stats");
    assert_eq!(stats.count, 9);
    assert_eq!((stats.by_origin.palette, stats.by_origin.shell), (6, 3));
    assert_eq!(stats.last_used, later);

    s.history = folded;
    let mut state = launch_state(s, None);
    assert_eq!(
        state.footer(),
        "$ rimz agents launch brainstormer --model neon"
    );
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    assert!(
        state.launch_setup().unwrap().history.recents.is_empty(),
        "Ctrl-x must remove the folded row from memory"
    );
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "forgot brainstormer · neon · high".to_owned(),
        })
    );
    let after = launch_history::view(now, |name| name == "brainstormer").unwrap();
    assert!(
        after.recents.is_empty(),
        "Ctrl-x must forget both raw member keys from disk: {:?}",
        after.recents
    );

    let dir = tempfile::tempdir().unwrap();
    let paths = rimz::RuntimePaths::under(
        rimz::ids::WorkspaceId::from_project_root(dir.path()),
        dir.path(),
    )
    .unwrap();
    let mut shared_cfg = MachineConfig::default();
    shared_cfg.models.insert(
        rimz::ids::AgentKind::new_unchecked("claude"),
        std::collections::BTreeMap::from([("alpha-pin".to_owned(), "shared-target".to_owned())]),
    );
    shared_cfg.models.insert(
        rimz::ids::AgentKind::new_unchecked("codex"),
        std::collections::BTreeMap::from([("beta-pin".to_owned(), "shared-target".to_owned())]),
    );
    let shared_catalog = rimz::agents::ModelCatalog::build(&shared_cfg, &paths, |_| None);
    assert_eq!(
        fold_model_name(&shared_catalog, "shared-target"),
        "shared-target",
        "shared alias across two catalog entries must not fold"
    );
}

#[test]
fn ctrl_s_pins_folded_key_dropping_default_equal_fields_and_toggles_unpin() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_PIN_CASE";
    let test_name = concat!(
        module_path!(),
        "::ctrl_s_pins_folded_key_dropping_default_equal_fields_and_toggles_unpin"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use rimz::config::{CombinationFields, CombinationKey};
    use rimz::launch_history::{self, LaunchOrigin};

    let now = fixtures::fixture_now();
    let catalog = fixtures::fixture_catalog();
    let neon_profile = Profile {
        name: "neon".to_owned(),
        kind: "antigravity".to_owned(),
        brand_kind: Some("antigravity".to_owned()),
        model: "gemini-4-neon".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Neon profile".to_owned(),
    };
    let brain_profile = Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    };

    let redundant = CombinationKey::new(CombinationFields {
        profile: "neon".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("high".to_owned()),
        fast: Some(false),
        ..CombinationFields::default()
    })
    .unwrap();
    assert_eq!(
        canonicalize_pin_key(&redundant, &neon_profile, &catalog),
        CombinationKey::for_profile("neon").unwrap()
    );

    let brain_alias = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("gemini-4-neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let brain_neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    assert_eq!(
        canonicalize_pin_key(&brain_alias, &brain_profile, &catalog),
        brain_neon
    );

    launch_history::record(&brain_alias, LaunchOrigin::Palette, now).unwrap();
    let view = launch_history::view(now, |name| name == "brainstormer" || name == "neon").unwrap();
    let mut s = setup();
    s.profiles = vec![brain_profile, neon_profile];
    s.history = FoldedHistory::from_view(view, &s.profiles, &catalog);
    let mut state = launch_state(s, None);

    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "pinned brainstormer · neon · high".to_owned(),
        })
    );
    let pinned_view =
        launch_history::view(now, |name| name == "brainstormer" || name == "neon").unwrap();
    assert_eq!(pinned_view.pins.len(), 1);
    assert_eq!(pinned_view.pins[0].key, brain_neon);

    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "unpinned brainstormer · neon · high".to_owned(),
        })
    );
    assert!(state.launch_setup().unwrap().history.pins.is_empty());
    assert_eq!(state.launch_setup().unwrap().history.recents.len(), 1);
    let unpinned_view =
        launch_history::view(now, |name| name == "brainstormer" || name == "neon").unwrap();
    assert!(unpinned_view.pins.is_empty());
}

#[test]
fn new_query_filters_only_first_bare_word_ranks_exact_profile_and_selects_first_row() {
    use rimz::config::{CombinationFields, CombinationKey};

    assert_eq!(
        split_new_query("brain --model neon"),
        ("brain", "--model neon")
    );
    assert_eq!(split_new_query("  --model neon"), ("", "--model neon"));
    assert_eq!(split_new_query("brain"), ("brain", ""));
    assert_eq!(split_new_query("   "), ("", ""));

    let mut s = setup();
    let prof = |name: &str, model: &str| Profile {
        name: name.to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: model.to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: format!("{name} desc"),
    };
    s.profiles = vec![
        prof("alpha", "opus"),
        prof("brainstormer", "opus"),
        prof("coder", "fable"),
        prof("coder-slim", "neon"),
        prof("delta", "opus"),
        prof("echo", "opus"),
        prof("foxtrot", "opus"),
        prof("golf", "opus"),
    ];
    let make_row = |profile: &str, model: Option<&str>, pinned: bool| {
        let key = CombinationKey::new(CombinationFields {
            profile: profile.to_owned(),
            model: model.map(str::to_owned),
            ..CombinationFields::default()
        })
        .unwrap();
        RecentRow {
            key: key.clone(),
            member_keys: vec![key],
            pinned,
            stats: None,
        }
    };
    s.history.pins = vec![make_row("alpha", None, true)];
    s.history.recents = vec![
        make_row("coder-slim", None, false),
        make_row("coder", None, false),
        make_row("brainstormer", Some("neon"), false),
        make_row("delta", None, false),
        make_row("echo", None, false),
        make_row("foxtrot", None, false),
    ];

    let mut state = launch_state(s, None);
    assert_eq!(state.entries().len(), 14);
    assert!(
        !state
            .entries()
            .iter()
            .any(|e| matches!(e.new_row, Some(NewRowRef::Recent(5)))),
        "6th unpinned recent must be capped at empty query"
    );

    state.set_query("+foxtrot".to_owned());
    assert!(
        state
            .entries()
            .iter()
            .any(|e| matches!(e.new_row, Some(NewRowRef::Recent(5)))),
        "filtering must include matches beyond the top 5"
    );

    state.set_query("+coder".to_owned());
    let entries = state.entries();
    assert_eq!(entries[0].label, "coder · fable · high");
    assert_eq!(entries[1].label, "coder");
    assert_eq!(entries[2].label, "coder-slim · neon · high");
    assert_eq!(entries[3].label, "coder-slim");

    state.set_query("+".to_owned());
    state.selected = 4;
    type_text(&mut state, "brain --model opus");
    assert_eq!(
        state.selected, 0,
        "typing must select the first matching row"
    );
    assert_eq!(
        state.footer(),
        "$ rimz agents launch brainstormer --model opus"
    );

    state.set_query("+--model neon".to_owned());
    assert_eq!(state.entries().len(), 14);
}

#[test]
fn unreadable_history_keeps_pins_only_and_load_notice_clears_on_move() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_UNREADABLE_CASE";
    let test_name = concat!(
        module_path!(),
        "::unreadable_history_keeps_pins_only_and_load_notice_clears_on_move"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let coder = rimz::config::CombinationKey::for_profile("coder").unwrap();
    rimz::launch_history::pin(&coder).unwrap();
    let history_dir = rimz::disk::paths::rimz_home().join("launch-history");
    std::fs::create_dir_all(&history_dir).unwrap();
    std::fs::write(history_dir.join("combinations.json"), "{corrupt").unwrap();

    let catalog = fixtures::fixture_catalog();
    let palette = rimz::config::MachineConfig::load().unwrap().palette;
    assert!(rimz::launch_history::view(fixtures::fixture_now(), |_| true).is_err());

    let mut s = setup();
    s.history = FoldedHistory::from_unreadable_history(&palette, &s.profiles, &catalog);
    let mut state = launch_state(s, None);
    assert_eq!(state.launch_setup().unwrap().history.pins.len(), 1);
    assert!(state.launch_setup().unwrap().history.recents.is_empty());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "launch history could not be read; recents are hidden".to_owned(),
        })
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(state.active_notice().is_some());
    state.handle_key(KeyCode::Char('j'), KeyModifiers::NONE, 10);
    assert!(state.active_notice().is_none());
}

#[test]
fn recent_row_fits_narrow_widths_dropping_age_then_count_and_keeping_provider() {
    use rimz::config::{CombinationFields, CombinationKey};
    use rimz::launch_history::{CombinationStats, OriginCounts};

    let now = fixtures::fixture_now();
    let last_used = now
        .checked_sub(jiff::SignedDuration::from_hours(2))
        .unwrap();
    let key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    s.history.recents = vec![RecentRow {
        key: key.clone(),
        member_keys: vec![key],
        pinned: false,
        stats: Some(CombinationStats {
            count: 9,
            by_origin: OriginCounts {
                palette: 6,
                shell: 3,
            },
            first_used: last_used,
            last_used,
            current_score: 8.9,
        }),
    }];
    let mut state = launch_state(s, None);

    let buf60 = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let line60: String = (0..60).map(|x| buf60[(x, 3)].symbol()).collect();
    assert!(
        line60.contains("antigravity") && line60.contains("×9") && line60.contains("2h"),
        "60-col recent row must show provider, count, and age: {line60:?}"
    );

    let buf38 = fixtures::render_state_buffer(&mut state, 38, 10, true);
    let line38: String = (0..38).map(|x| buf38[(x, 3)].symbol()).collect();
    assert!(
        line38.contains("antigravity") && line38.contains("×9") && !line38.contains("2h"),
        "38-col recent row must drop age first while keeping count and provider: {line38:?}"
    );

    let buf32 = fixtures::render_state_buffer(&mut state, 32, 8, true);
    let line32: String = (0..32).map(|x| buf32[(x, 3)].symbol()).collect();
    assert!(
        line32.contains("antigravity") && !line32.contains("×9") && line32.contains('…'),
        "32-col recent row must keep provider and cut combo with …: {line32:?}"
    );
}

#[test]
fn empty_new_rest_never_calls_draft_parser_and_non_empty_rest_does() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::cli::agents_cmd::draft::LaunchDraft;

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let parser: super::new_draft::DraftParser = Arc::new(move |query: &str| {
        counter.fetch_add(1, Ordering::SeqCst);
        LaunchDraft::parse(query)
    });

    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let mut state = launch_state(s, None).with_draft_parser(parser);

    for query in ["+", "+brain", "+rimz agents launch brainstormer"] {
        state.set_query(query.to_owned());
        let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
        let _ = state.footer_display();
        let _ = state.active_notice();
        let _ = state.selected_action();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "empty rest for {query:?} must call no parser"
        );
    }

    state.set_query("+brain --model neon".to_owned());
    let _ = fixtures::render_state_buffer(&mut state, 100, 30, true);
    assert!(
        calls.load(Ordering::SeqCst) > 0,
        "non-empty rest must invoke the launch draft parser"
    );
}

#[test]
fn new_draft_merges_recent_row_with_typed_flags_and_launches_draft_argv() {
    use rimz::config::{CombinationFields, CombinationKey};

    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let recent_key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    s.history.recents = vec![RecentRow {
        key: recent_key.clone(),
        member_keys: vec![recent_key],
        pinned: false,
        stats: None,
    }];

    let mut state = launch_state(s, Some("/project-worktrees/feature"));

    state.set_query("+brain --effort xhigh".to_owned());
    let action = state.selected_action().expect("merged launch action");
    assert_eq!(
        action.args,
        [
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "neon",
            "--effort",
            "xhigh",
            "-w",
            "feature",
        ]
    );
    assert_eq!(
        state.footer(),
        "$ rimz agents launch brainstormer --model neon --effort xhigh -w feature"
    );

    state.set_query("+brain --tier junior".to_owned());
    let tier_action = state.selected_action().expect("tier action");
    assert_eq!(
        tier_action.args,
        [
            "agents",
            "launch",
            "brainstormer",
            "--tier",
            "junior",
            "-w",
            "feature",
        ]
    );
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let text = fixtures::buffer_text(&buf);
    assert!(
        text.contains("tier junior") && text.contains("← opus"),
        "tier override must show `tier junior` with `← opus`: {text}"
    );

    state.set_query("+brain -w docs --budget 5 'fix the footer' -- --raw".to_owned());
    let full_action = state.selected_action().expect("full merged action");
    assert_eq!(
        full_action.args,
        [
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "neon",
            "-w",
            "docs",
            "--budget",
            "5",
            "--prompt",
            "fix the footer",
            "--",
            "--raw",
        ]
    );
    assert_eq!(
        state.footer(),
        "$ rimz agents launch brainstormer --model neon -w docs --budget 5 --prompt 'fix the footer' -- --raw"
    );

    state.set_query("+rimz agents launch brainstormer --model opus".to_owned());
    let pasted = state.selected_action().expect("pasted action");
    assert_eq!(
        pasted.args,
        [
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "opus",
            "-w",
            "feature",
        ]
    );
}

#[test]
fn new_draft_pending_and_errors_block_enter_with_muted_footer_and_hints() {
    let make_state = |opener: Option<PaneId>| {
        let mut s = setup();
        s.profiles = vec![Profile {
            name: "brainstormer".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: None,
            effort: "high".to_owned(),
            fast: false,
            description: "Brainstormer".to_owned(),
        }];
        let mut state = PaletteState::new(Mode::New, opener, "room").with_launch(s);
        state.refresh(cards(), true);
        state
    };

    let mut state = make_state(Some(pane(1)));
    state.set_query("+brain --model".to_owned());
    assert_eq!(state.active_notice(), None);
    assert!(state.selected_action().is_none());
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    let (cmd, enabled) = state.footer_command();
    assert!(!enabled);
    assert_eq!(cmd, "$ rimz agents launch brainstormer --model");
    let footer100 = footer_row(&mut state, 100, 30);
    assert!(
        footer100.contains("finish --model") && footer100.contains("esc for j/k"),
        "pending value footer: {footer100:?}"
    );

    state.set_query("+brain 'open".to_owned());
    assert_eq!(state.active_notice(), None);
    assert!(state.selected_action().is_none());
    let quote_footer = footer_row(&mut state, 100, 30);
    assert!(
        quote_footer.contains("close the quote"),
        "pending quote footer: {quote_footer:?}"
    );

    state.set_query("+brain --mod".to_owned());
    assert_eq!(state.active_notice(), None);
    assert!(state.selected_action().is_none());
    assert!(!state.footer_command().1);
    let flag_footer = footer_row(&mut state, 100, 30);
    assert!(
        flag_footer.contains("finish the flag"),
        "pending flag footer: {flag_footer:?}"
    );

    for (query, expected_substr) in [
        ("+brain --modle neon", "--modle is not a launch flag"),
        ("+brain --model neon --tier senior", "conflict: keep one"),
        ("+brain -p 'summarize'", "-p starts a supervised run"),
    ] {
        state.set_query(query.to_owned());
        let notice = state.active_notice().expect(query);
        assert_eq!(notice.tone, NoticeTone::Alarm, "{query}");
        assert!(
            notice.text.contains(expected_substr),
            "{query}: got {:?}",
            notice.text
        );
        assert!(state.selected_action().is_none(), "{query}");
        assert!(!state.footer_command().1, "{query}");
        let f = footer_row(&mut state, 100, 30);
        assert!(f.contains("fix the flag to launch"), "{query}: {f:?}");
    }

    state.set_query("+brain -n 'brainstorm neon'".to_owned());
    let name_notice = state.active_notice().expect("invalid -n notice");
    assert_eq!(name_notice.tone, NoticeTone::Alarm);
    assert!(
        name_notice.text.contains("invalid agent name"),
        "{name_notice:?}"
    );
    assert!(state.selected_action().is_none());
    assert!(!state.footer_command().1);
    assert!(footer_row(&mut state, 100, 30).contains("fix the name"));

    let trunk_refusal = rimz::worktree::admit_fresh_name(rimz::ids::LaneName::TRUNK)
        .unwrap_err()
        .to_string();
    for query in [
        "+brain -w root",
        "+brain -w root --from-trunk",
        "+brain -w 'bad name'",
    ] {
        state.set_query(query.to_owned());
        let wt_notice = state.active_notice().expect(query);
        assert_eq!(wt_notice.tone, NoticeTone::Alarm, "{query}");
        if query.contains("-w root") {
            assert_eq!(wt_notice.text, trunk_refusal, "{query}");
        }
        assert!(state.selected_action().is_none(), "{query}");
        assert!(!state.footer_command().1, "{query}");
        assert!(
            footer_row(&mut state, 100, 30).contains("fix the name"),
            "{query}"
        );
    }

    for query in ["+brain -w main", "+brain -w main --from-trunk"] {
        state.set_query(query.to_owned());
        assert!(
            state.active_notice().is_none(),
            "{query}: {:?}",
            state.active_notice()
        );
        assert!(state.selected_action().is_some(), "{query}");
        assert!(state.footer_command().1, "{query}");
    }

    for opener in [Some(pane(2)), None] {
        let mut pane_state = make_state(opener.clone());
        pane_state.set_query("+brain --new-pane".to_owned());
        let pane_notice = pane_state.active_notice().expect("new-pane notice");
        assert_eq!(pane_notice.tone, NoticeTone::Alarm, "{opener:?}");
        assert_eq!(
            pane_notice.text,
            "the palette cannot split a pane; run it in a shell or drop it for a new tab",
            "{opener:?}"
        );
        assert!(pane_state.selected_action().is_none(), "{opener:?}");
        assert!(!pane_state.footer_command().1, "{opener:?}");
        assert!(
            footer_row(&mut pane_state, 100, 30).contains("fix the flag to launch"),
            "{opener:?}"
        );
    }
}

#[test]
fn new_draft_blocks_bare_harness_without_model_or_tier() {
    use rimz::agents::definition::PermissionMode;
    use rimz::config::tiers::ModelTier;
    use rimz::config::{CombinationFields, CombinationKey};

    let mut s = setup();
    s.history = FoldedHistory::default();
    s.profiles = vec![
        Profile {
            name: "brainstormer".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: None,
            effort: "high".to_owned(),
            fast: false,
            description: "Brainstormer".to_owned(),
        },
        Profile {
            name: "tiered".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: Some(ModelTier::Senior),
            effort: String::new(),
            fast: false,
            description: "Tiered".to_owned(),
        },
        Profile {
            name: "pi-worker".to_owned(),
            kind: "pi".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: None,
            effort: String::new(),
            fast: false,
            description: "Pi worker".to_owned(),
        },
        Profile {
            name: "claude".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: String::new(),
            tier: None,
            effort: String::new(),
            fast: false,
            description: "Claude base".to_owned(),
        },
        Profile {
            name: "logs".to_owned(),
            kind: "command".to_owned(),
            brand_kind: None,
            model: String::new(),
            tier: None,
            effort: String::new(),
            fast: false,
            description: "Logs".to_owned(),
        },
    ];
    let mut state = launch_state(s.clone(), None);

    for (query, expected) in [
        (
            "+brainstormer --harness codex",
            "Agent profile `brainstormer` runs `opus`, a Claude model; `--harness` alone does not \
             change the model. Pass the `--model` or `--tier` you want; it moves `brainstormer` \
             to that model's provider. Add `--harness` only to run that model through another \
             provider's plan.",
        ),
        (
            "+tiered --harness codex",
            "Agent profile `tiered` runs the senior tier; `--harness` alone does not change the \
             model. Pass the `--model` or `--tier` you want; it moves `tiered` to that model's \
             provider. Add `--harness` only to run that model through another provider's plan.",
        ),
        (
            "+pi-worker --harness codex",
            "Agent profile `pi-worker` runs `opus` on Pi, which keeps its own harness under any \
             model; `--harness` alone does not change the model. Pass both `--harness` and the \
             `--model` or `--tier` you want.",
        ),
        (
            "+claude --harness codex",
            "`claude` runs Claude's default model; `--harness` alone does not change the model. \
             Pass the `--model` or `--tier` you want; it moves `claude` to that model's provider. \
             Add `--harness` only to run that model through another provider's plan.",
        ),
        (
            "+logs --harness codex",
            "Harness `codex` alone does not change the model; pass the `--model` or `--tier` you \
             want with it, or drop `--harness`.",
        ),
        (
            "+brainstormer --harness droid",
            "Harness `droid` takes no model, so `--harness` cannot pin it; launch `droid` by name \
             instead.",
        ),
        (
            "+brainstormer --harness droid --model opus",
            "Harness `droid` takes no model, so `--harness` cannot pin it; launch `droid` by name \
             instead.",
        ),
    ] {
        state.set_query(query.to_owned());
        let notice = state.active_notice().expect(query);
        assert_eq!(notice.tone, NoticeTone::Alarm, "{query}");
        assert_eq!(notice.text, expected, "{query}");
        assert!(state.selected_action().is_none(), "{query}");
        assert!(!state.footer_command().1, "{query}");
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
            KeyOutcome::Continue,
            "{query}"
        );
        assert!(
            footer_row(&mut state, 100, 30).contains("fix the flag to launch"),
            "{query}"
        );
    }

    for query in [
        "+brainstormer --harness codex --model astra",
        "+brainstormer --harness codex --tier senior",
    ] {
        state.set_query(query.to_owned());
        assert_eq!(state.active_notice(), None, "{query}");
        assert!(state.selected_action().is_some(), "{query}");
        assert!(state.footer_command().1, "{query}");
    }

    let mut with_recent_model = s.clone();
    with_recent_model.history.recents.push(RecentRow {
        key: CombinationKey::new(CombinationFields {
            profile: "brainstormer".to_owned(),
            model: Some("astra".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap(),
        member_keys: Vec::new(),
        pinned: false,
        stats: None,
    });
    let mut recent_model_state = launch_state(with_recent_model, None);
    recent_model_state.set_query("+brainstormer --harness codex".to_owned());
    assert_eq!(
        recent_model_state.active_notice(),
        None,
        "recent row with explicit model supplies --model for --harness"
    );
    assert!(recent_model_state.selected_action().is_some());

    let mut with_recent_mode = s;
    with_recent_mode.history.recents.push(RecentRow {
        key: CombinationKey::new(CombinationFields {
            profile: "brainstormer".to_owned(),
            mode: Some(PermissionMode::Yolo),
            ..CombinationFields::default()
        })
        .unwrap(),
        member_keys: Vec::new(),
        pinned: false,
        stats: None,
    });
    let mut recent_mode_state = launch_state(with_recent_mode, None);
    recent_mode_state.set_query("+brainstormer --harness codex".to_owned());
    assert!(
        recent_mode_state.selected_action().is_none(),
        "recent row without model or tier must still block bare --harness"
    );
}

#[test]
fn new_draft_warnings_never_block_enter_and_render_expected_text() {
    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let mut state = launch_state(s, None);

    state.set_query("+brain --model neom".to_owned());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "neom is not a model RimZ knows: did you mean neon? Enter launches it as written"
                .to_owned(),
        })
    );
    assert!(state.selected_action().is_some());
    assert!(state.footer_command().1);

    state.set_query("+brain --model zzzzz-custom-99".to_owned());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "zzzzz-custom-99 is not a model RimZ knows; Enter launches it as written"
                .to_owned(),
        })
    );
    assert!(state.selected_action().is_some());

    state.set_query("+brain --model carbon --effort xhigh".to_owned());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon takes low, medium, high; xhigh may be refused".to_owned(),
        })
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );

    state.set_query("+brain --model neon --effort max".to_owned());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "max runs as xhigh on neon".to_owned(),
        })
    );
    assert!(state.selected_action().is_some());

    state.set_query("+brain --model gemini-pro-orchestrator --effort high".to_owned());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "gemini-pro-orchestrator takes no effort; the launch skips --effort".to_owned(),
        })
    );
    assert!(state.selected_action().is_some());

    state.set_query("+brain --effort ultra".to_owned());
    assert_eq!(state.active_notice(), None);
    assert!(state.selected_action().is_some());

    state.set_query("+brain --model neon --fast".to_owned());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "antigravity has no fast mode; --fast does nothing".to_owned(),
        })
    );
    assert!(state.selected_action().is_some());
}

#[test]
fn ctrl_s_pins_typed_combination_on_profile_row_and_ignores_blocked_draft() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_TYPED_PIN_CASE";
    let test_name = concat!(
        module_path!(),
        "::ctrl_s_pins_typed_combination_on_profile_row_and_ignores_blocked_draft"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use rimz::config::{CombinationFields, CombinationKey};
    use rimz::launch_history::{self, LaunchOrigin};

    let now = fixtures::fixture_now();
    let catalog = fixtures::fixture_catalog();
    let brain_profile = Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    };
    let brain_neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    launch_history::record(&brain_neon, LaunchOrigin::Palette, now).unwrap();
    let view = launch_history::view(now, |name| name == "brainstormer").unwrap();

    let mut s = setup();
    s.profiles = vec![brain_profile];
    s.history = FoldedHistory::from_view(view, &s.profiles, &catalog);
    let mut state = launch_state(s, None);

    type_text(&mut state, "brain --model neon");
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let entries = state.entries();
    assert!(matches!(
        entries[state.selected].new_row,
        Some(NewRowRef::Profile(_))
    ));
    assert!(!state.is_selected_pinned(&entries));

    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "pinned brainstormer · neon · high".to_owned(),
        })
    );
    let after_entries = state.entries();
    assert!(
        matches!(
            after_entries[state.selected].new_row,
            Some(NewRowRef::Profile(_))
        ),
        "Ctrl-s on profile row with typed flags must keep selection on the profile row"
    );
    assert!(
        state.is_selected_pinned(&after_entries),
        "profile row with pinned typed combination must show as pinned"
    );
    assert_eq!(state.launch_setup().unwrap().history.pins.len(), 1);
    assert_eq!(
        state.launch_setup().unwrap().history.pins[0].key,
        brain_neon
    );

    state.set_query("+brain --model".to_owned());
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert_eq!(state.launch_setup().unwrap().history.pins.len(), 1);
}

#[test]
fn ctrl_s_settles_pinned_effort_when_pending_preview_arrives() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_PENDING_PIN_EFFORT_CASE";
    let test_name =
        std::any::type_name_of_val(&ctrl_s_settles_pinned_effort_when_pending_preview_arrives)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use rimz::config::{CombinationFields, CombinationKey};

    let hydrogen = Profile {
        name: "hydrogen".to_owned(),
        kind: "antigravity".to_owned(),
        brand_kind: Some("antigravity".to_owned()),
        model: "gemini-4-hydrogen".to_owned(),
        tier: None,
        effort: "xhigh".to_owned(),
        fast: false,
        description: "Hydrogen".to_owned(),
    };
    let mut s = setup();
    s.profiles = vec![hydrogen];
    s.history = FoldedHistory::default();
    let mut state = launch_state(s, None);

    type_text(&mut state, "hydrogen --model neon");
    let req_neon = state
        .preview_request_needed()
        .expect("switched model must request effort preview");
    let key_neon = CombinationKey::new(CombinationFields {
        profile: "hydrogen".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();

    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(
        state
            .launch_setup()
            .unwrap()
            .history
            .pins
            .iter()
            .any(|row| row.key == key_neon)
    );

    assert!(state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_neon.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("xhigh"),
        )),
        resolved_at: std::time::Instant::now(),
    }));
    assert_eq!(
        state
            .launch_setup()
            .unwrap()
            .resolved_efforts
            .get(&key_neon)
            .map(String::as_str),
        Some("xhigh"),
        "settling a pending preview must populate resolved_efforts for the pinned key"
    );
    let pin_entry = state
        .entries()
        .into_iter()
        .find(|entry| matches!(entry.new_row, Some(NewRowRef::Pin(_))))
        .expect("pinned row");
    assert_eq!(
        pin_entry
            .recent_display
            .as_ref()
            .map(|display| display.effort.as_str()),
        Some("xhigh")
    );

    state.set_query("+hydrogen --model carbon".to_owned());
    let req_carbon = state
        .preview_request_needed()
        .expect("carbon preview request");
    let key_carbon = CombinationKey::new(CombinationFields {
        profile: "hydrogen".to_owned(),
        model: Some("carbon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_carbon.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("carbon"),
            None,
        )),
        resolved_at: std::time::Instant::now(),
    }));
    assert_eq!(
        state
            .launch_setup()
            .unwrap()
            .resolved_efforts
            .get(&key_carbon)
            .map(String::as_str),
        Some(""),
        "Resolved(None) must record empty settled effort so catalog default is not shown"
    );

    state.set_query("+hydrogen --model opus".to_owned());
    let req_opus = state
        .preview_request_needed()
        .expect("opus preview request");
    let key_opus = CombinationKey::new(CombinationFields {
        profile: "hydrogen".to_owned(),
        model: Some("opus".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_opus.key,
        seat: None,
        outcome: PreviewOutcome::Failed {
            reason: "preview failed".to_owned(),
            detail: None,
        },
        resolved_at: std::time::Instant::now(),
    }));
    assert!(
        !state
            .launch_setup()
            .unwrap()
            .resolved_efforts
            .contains_key(&key_opus),
        "Failed preview must not poison resolved_efforts"
    );

    state.set_query("+hydrogen --model sonnet".to_owned());
    let req_sonnet = state
        .preview_request_needed()
        .expect("sonnet preview request");
    let key_sonnet = CombinationKey::new(CombinationFields {
        profile: "hydrogen".to_owned(),
        model: Some("sonnet".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    let _ = state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_sonnet.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("sonnet"),
            Some("medium"),
        )),
        resolved_at: std::time::Instant::now(),
    });
    assert!(
        !state
            .launch_setup()
            .unwrap()
            .resolved_efforts
            .contains_key(&key_sonnet),
        "unpinning before preview settles must drop pending effort tracking"
    );
}

#[test]
fn seed_new_worktree_places_cursor_before_flags_so_typing_filters_in_front() {
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), "room");
    state.seed_new_worktree();
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup())));
    let mut source = cards();
    source[0].checkout = None;
    state.refresh(source, true);

    let buf_before = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let input_before: String = (0..60).map(|x| buf_before[(x, 1)].symbol()).collect();
    assert!(
        input_before.contains("+ █ -w --from-trunk"),
        "seeded input must place cursor before flags: {input_before:?}"
    );
    assert_eq!(state.footer(), "$ rimz agents launch coder -w --from-trunk");

    state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    assert_eq!(
        state.mode(),
        Mode::New,
        "backspace right after '+' must keep New mode while flags follow"
    );
    assert_eq!(state.query, "+ -w --from-trunk");
    assert_eq!(state.cursor, 1);

    type_text(&mut state, "rev");
    let buf_after = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let input_after: String = (0..60).map(|x| buf_after[(x, 1)].symbol()).collect();
    assert!(
        input_after.contains("+ rev█ -w --from-trunk"),
        "typing must insert ahead of seeded flags: {input_after:?}"
    );
    assert_eq!(
        state.footer(),
        "$ rimz agents launch reviewer -w --from-trunk"
    );
}

#[test]
fn effort_preview_runs_off_draw_path_at_most_one_in_flight_and_latest_wins() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use rimz::config::ThemeConfig;
    use rimz::theme::Palette;

    use crate::cli::render::tui_color;

    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let mut state = launch_state(s, None);
    state.set_query("+brain --model neon".to_owned());

    let buf_pending = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let cfg = ThemeConfig::default();
    let pal = Palette::resolve(&cfg, cfg.effective_theme_mode().depth(true));
    let muted = tui_color(pal.muted);
    let body = tui_color(pal.body);
    let effort_row = (0..buf_pending.area.height)
        .find(|&y| {
            let line: String = (59..100).map(|x| buf_pending[(x, y)].symbol()).collect();
            line.contains("effort") && line.contains("high")
        })
        .expect("effort row showing catalog default");
    let high_x = (59..100)
        .find(|&x| buf_pending[(x, effort_row)].symbol() == "h" && x > 66)
        .expect("high value column");
    assert_eq!(
        buf_pending[(high_x, effort_row)].fg,
        muted,
        "unpreviewed effort must render muted until preview lands"
    );

    let first_req = state
        .preview_request_needed()
        .expect("model override without explicit --effort needs preview");

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let seen_keys = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));

    let in_flight_w = Arc::clone(&in_flight);
    let max_w = Arc::clone(&max_in_flight);
    let seen_w = Arc::clone(&seen_keys);
    let release_w = Arc::clone(&release_rx);
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
        let now = in_flight_w.fetch_add(1, Ordering::SeqCst) + 1;
        max_w.fetch_max(now, Ordering::SeqCst);
        let call_num = {
            let mut seen = seen_w.lock().unwrap();
            seen.push(req.query.clone());
            seen.len()
        };
        if call_num == 1 {
            let _ = entered_tx.send(());
            let _ = release_w
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
        }
        in_flight_w.fetch_sub(1, Ordering::SeqCst);
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("fable"),
            Some("medium"),
        ))
    });

    worker.request(first_req);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker enters first preview call");

    for (model, query) in [
        ("carbon", "rimz agents launch brainstormer --model carbon"),
        ("astra", "rimz agents launch brainstormer --model astra"),
        ("fable", "rimz agents launch brainstormer --model fable"),
    ] {
        worker.request(super::new_draft::PreviewRequest {
            key: super::new_draft::PreviewKey {
                row_id: "profile:brainstormer".to_owned(),
                argv: vec![
                    "agents".to_owned(),
                    "launch".to_owned(),
                    "brainstormer".to_owned(),
                    "--model".to_owned(),
                    model.to_owned(),
                ],
            },
            seat: None,
            query: query.to_owned(),
        });
    }
    release_tx.send(()).unwrap();

    state.set_query("+brain --model fable".to_owned());
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.preview_request_needed().is_some() {
        worker.poll(&mut state);
        if Instant::now() >= deadline {
            panic!("preview worker timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(
        max_in_flight.load(Ordering::SeqCst),
        1,
        "at most one preview call may be in flight"
    );
    let executed = seen_keys.lock().unwrap().clone();
    assert_eq!(
        executed.len(),
        2,
        "intermediate drafts must coalesce so latest wins: {executed:?}"
    );
    assert_eq!(executed[1], "rimz agents launch brainstormer --model fable");

    let buf_ready = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let ready_row = (0..buf_ready.area.height)
        .find(|&y| {
            let line: String = (59..100).map(|x| buf_ready[(x, y)].symbol()).collect();
            line.contains("effort") && line.contains("medium")
        })
        .expect("effort row showing previewed value");
    let med_x = (59..100)
        .find(|&x| buf_ready[(x, ready_row)].symbol() == "m" && x > 66)
        .expect("medium value column");
    assert_eq!(buf_ready[(med_x, ready_row)].fg, body);
}

#[test]
fn pinned_effort_preview_survives_newer_query_while_earlier_request_is_in_flight() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_PIN_SURVIVES_LATEST_WINS_CASE";
    let test_name = std::any::type_name_of_val(
        &pinned_effort_preview_survives_newer_query_while_earlier_request_is_in_flight,
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();

    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use rimz::config::{CombinationFields, CombinationKey};

    let mut s = setup();
    s.profiles = vec![Profile {
        name: "hydrogen".to_owned(),
        kind: "antigravity".to_owned(),
        brand_kind: Some("antigravity".to_owned()),
        model: "gemini-4-hydrogen".to_owned(),
        tier: None,
        effort: "xhigh".to_owned(),
        fast: false,
        description: "Hydrogen".to_owned(),
    }];
    s.history = FoldedHistory::default();
    let mut state = launch_state(s, None);

    let (a_entered_tx, a_entered_rx) = mpsc::channel();
    let (release_a_tx, release_a_rx) = mpsc::channel();
    let release_a_rx = Arc::new(Mutex::new(release_a_rx));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));

    let seen_w = Arc::clone(&seen);
    let release_w = Arc::clone(&release_a_rx);
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
        let is_first = {
            let mut log = seen_w.lock().unwrap();
            log.push(req.query.clone());
            log.len() == 1
        };
        if is_first {
            let _ = a_entered_tx.send(());
            let _ = release_w
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
        }
        if req.query.contains("carbon") {
            PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "antigravity",
                Some("carbon"),
                Some("high"),
            ))
        } else {
            PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "antigravity",
                Some("neon"),
                Some("medium"),
            ))
        }
    });

    state.set_query("+hydrogen --model neon".to_owned());
    let req_a = state
        .preview_request_needed()
        .expect("query A must need preview");
    worker.request(req_a);
    a_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker enters request A");

    state.set_query("+hydrogen --model carbon".to_owned());
    let req_b = state
        .preview_request_needed()
        .expect("query B must need preview");
    worker.request(req_b);
    let key_b = CombinationKey::new(CombinationFields {
        profile: "hydrogen".to_owned(),
        model: Some("carbon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(
        state
            .launch_setup()
            .unwrap()
            .history
            .pins
            .iter()
            .any(|row| row.key == key_b),
        "Ctrl-s must pin query B"
    );

    state.set_query("+hydrogen --model fable".to_owned());
    let req_c = state
        .preview_request_needed()
        .expect("query C must need preview");
    worker.request(req_c);

    release_a_tx.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.preview_request_needed().is_some() {
        worker.poll(&mut state);
        if Instant::now() >= deadline {
            panic!("preview worker timed out");
        }
        std::thread::yield_now();
    }

    let executed = seen.lock().unwrap().clone();
    assert_eq!(
        state
            .launch_setup()
            .unwrap()
            .resolved_efforts
            .get(&key_b)
            .map(String::as_str),
        Some("high"),
        "pinned query B must settle its resolved effort even after query C superseded pending; executed={executed:?}"
    );
}

#[test]
fn pending_pin_queue_dedupes_reports_busy_and_drops_on_forget() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_PIN_QUEUE_DEDUPE_FORGET_CASE";
    let test_name =
        std::any::type_name_of_val(&pending_pin_queue_dedupes_reports_busy_and_drops_on_forget)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();

    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use rimz::config::{CombinationFields, CombinationKey};

    let make_state = || {
        let mut s = setup();
        s.profiles = vec![Profile {
            name: "hydrogen".to_owned(),
            kind: "antigravity".to_owned(),
            brand_kind: Some("antigravity".to_owned()),
            model: "gemini-4-hydrogen".to_owned(),
            tier: None,
            effort: "xhigh".to_owned(),
            fast: false,
            description: "Hydrogen".to_owned(),
        }];
        s.history = FoldedHistory::default();
        launch_state(s, None)
    };

    let t0 = Instant::now();

    {
        let mut state = make_state();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_w = Arc::clone(&seen);
        let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
            seen_w.lock().unwrap().push(req.query.clone());
            PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "antigravity",
                Some("carbon"),
                Some("high"),
            ))
        });

        state.set_query("+hydrogen --model carbon".to_owned());
        let req_carbon = state
            .preview_request_needed()
            .expect("carbon preview needed");
        let key_carbon = CombinationKey::new(CombinationFields {
            profile: "hydrogen".to_owned(),
            model: Some("carbon".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        worker.schedule(req_carbon, super::new_draft::PreviewTrigger::QueryIdle, t0);
        state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
        worker.poll(&mut state);
        assert!(
            worker.is_busy(),
            "worker must report busy while a queued pin request is pending or undelivered"
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() {
            worker.poll(&mut state);
            assert!(Instant::now() < deadline, "debounced pin preview timed out");
            std::thread::yield_now();
        }
        assert!(
            !worker.flush_due(t0 + Duration::from_secs(1)),
            "scheduled debounce slot must not re-dispatch a pin that already ran"
        );
        let executed = seen.lock().unwrap().clone();
        assert_eq!(
            executed.len(),
            1,
            "debounced pinned request must run once: {executed:?}"
        );
        assert_eq!(
            state
                .launch_setup()
                .unwrap()
                .resolved_efforts
                .get(&key_carbon)
                .map(String::as_str),
            Some("high")
        );
    }

    {
        let mut state = make_state();
        let (a_entered_tx, a_entered_rx) = mpsc::channel();
        let (release_a_tx, release_a_rx) = mpsc::channel();
        let release_a_rx = Arc::new(Mutex::new(release_a_rx));
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));

        let seen_w = Arc::clone(&seen);
        let release_w = Arc::clone(&release_a_rx);
        let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
            let is_first = {
                let mut log = seen_w.lock().unwrap();
                log.push(req.query.clone());
                log.len() == 1
            };
            if is_first {
                let _ = a_entered_tx.send(());
                let _ = release_w
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
            PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "claude",
                Some("opus"),
                Some("medium"),
            ))
        });

        state.set_query("+hydrogen --model neon".to_owned());
        let req_a = state.preview_request_needed().expect("req A");
        worker.request(req_a);
        a_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker enters A");

        state.set_query("+hydrogen --model opus".to_owned());
        let req_opus = state.preview_request_needed().expect("req opus");
        let key_opus = CombinationKey::new(CombinationFields {
            profile: "hydrogen".to_owned(),
            model: Some("opus".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);

        state.set_query("+hydrogen --model fable".to_owned());
        let req_fable = state.preview_request_needed().expect("req fable");
        worker.request(req_fable);
        worker.poll(&mut state);
        worker.poll(&mut state);
        assert!(worker.is_busy());

        state.set_query("+hydrogen --model opus".to_owned());
        worker.request(req_opus);

        state.set_query("+hydrogen --model sonnet".to_owned());
        let key_sonnet = CombinationKey::new(CombinationFields {
            profile: "hydrogen".to_owned(),
            model: Some("sonnet".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
        worker.poll(&mut state);
        assert_eq!(state.pending_pin_requests().count(), 2);

        state.set_query("+".to_owned());
        let sonnet_idx = state
            .entries()
            .iter()
            .position(|entry| {
                matches!(entry.new_row, Some(NewRowRef::Pin(idx)) if state.launch_setup().unwrap().history.pins[idx].key == key_sonnet)
            })
            .expect("sonnet pin row");
        state.selected = sonnet_idx;
        state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
        assert_eq!(
            state.pending_pin_requests().count(),
            1,
            "forgetting a pinned recent must drop its pending pin entry"
        );
        worker.poll(&mut state);

        release_a_tx.send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() {
            worker.poll(&mut state);
            assert!(Instant::now() < deadline, "pin worker timed out");
            std::thread::yield_now();
        }

        let executed = seen.lock().unwrap().clone();
        assert_eq!(
            executed.iter().filter(|q| q.contains("opus")).count(),
            1,
            "re-requested queued pin must run once: {executed:?}"
        );
        assert!(
            !executed.iter().any(|q| q.contains("sonnet")),
            "forgotten pin must be removed from pin queue before running: {executed:?}"
        );
        assert_eq!(
            state
                .launch_setup()
                .unwrap()
                .resolved_efforts
                .get(&key_opus)
                .map(String::as_str),
            Some("medium")
        );
        assert!(
            !state
                .launch_setup()
                .unwrap()
                .resolved_efforts
                .contains_key(&key_sonnet)
        );
    }
}

#[test]
fn form_values_drop_mark_first_and_wrap_at_most_three_lines_with_ellipsis() {
    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Short.".to_owned(),
    }];
    let mut state = launch_state(s, None);
    state.set_query(
        "+brain --prompt 'one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty'"
            .to_owned(),
    );

    let buf = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let details_lines: Vec<String> = (0..buf.area.height)
        .map(|y| {
            (59..100)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let prompt_idx = details_lines
        .iter()
        .position(|line| line.contains("prompt"))
        .expect("prompt row in details");
    assert!(
        details_lines[prompt_idx + 2].ends_with('…'),
        "3rd wrapped line must end with ellipsis: {:?}",
        &details_lines[prompt_idx..prompt_idx + 4]
    );
    assert!(
        details_lines[prompt_idx + 3].is_empty(),
        "prompt must not exceed 3 lines: {:?}",
        &details_lines[prompt_idx..prompt_idx + 4]
    );

    state.set_query("+brain --cwd /home/example/workspace/very-long-checkout-path".to_owned());
    let buf_where = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let where_text = fixtures::buffer_text(&buf_where);
    assert!(
        !where_text.contains("← project"),
        "mark must drop when value does not fit on one line with it: {where_text}"
    );
    assert!(
        where_text.contains("/home/example/workspace/")
            && where_text.contains("long-checkout-path"),
        "wrapped where value must remain visible across lines: {where_text}"
    );

    state.set_query("+brain --model gemini-pro-orchestrator".to_owned());
    let buf_model = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let model_lines: Vec<String> = (0..buf_model.area.height)
        .map(|y| {
            (59..100)
                .map(|x| buf_model[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let model_idx = model_lines
        .iter()
        .position(|line| line.contains("model"))
        .expect("model row in details");
    assert!(
        !model_lines[model_idx].ends_with('→'),
        "provider arrow must not orphan at the end of line 1: {:?}",
        &model_lines[model_idx..model_idx + 2]
    );
    assert!(
        model_lines[model_idx + 1].contains("→ antigravity"),
        "wrapped provider switch must keep arrow and provider together: {:?}",
        &model_lines[model_idx..model_idx + 2]
    );
}

#[test]
fn footer_narrow_cut_keeps_command_verb_and_cuts_end_of_target() {
    let (cmd, hints, pad) = ui::fit_footer(
        "$ rimz agents restart @level-kernel#root",
        None,
        vec![("⏎", "run")],
        32,
    );
    assert_eq!(cmd, "$ rimz agents restart @…");
    assert_eq!(hints, vec![("⏎", "run")]);
    assert_eq!(pad, 0);

    let (focus_cmd, focus_hints, _) = ui::fit_footer(
        "$ rimz pane focus @level-kernel#root",
        None,
        vec![("⏎", "go to pane")],
        32,
    );
    assert_eq!(focus_cmd, "$ rimz pane focus @level-kerne…");
    assert!(focus_hints.is_empty());

    let (launch_cmd, _, _) = ui::fit_footer(
        "$ rimz agents launch brainstormer",
        None,
        vec![("⏎", "launch")],
        32,
    );
    assert_eq!(launch_cmd, "$ rimz agents launch brainstor…");

    let (flags_cmd, flags_hints, _) = ui::fit_footer(
        "$ rimz agents launch brainstormer --modle neon",
        None,
        vec![("", "fix the flag to launch")],
        60,
    );
    assert!(
        flags_cmd.ends_with("--modle neon"),
        "multi-flag middle cut must preserve trailing flags: {flags_cmd:?}"
    );
    assert_eq!(flags_hints, vec![("", "fix the flag to launch")]);
}

#[test]
fn launching_state_ignores_every_key_except_ctrl_c_and_renders_spinner_and_elapsed() {
    use std::time::Duration;

    let mut s = setup();
    s.profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let mut state = launch_state(s, Some("/project"));
    type_text(&mut state, "brain --model neon -w palette-m --from-trunk");
    let query_before = state.query.clone();
    let selected_before = state.selected;

    let summary = state
        .current_launch_summary()
        .expect("ready draft yields launching summary");
    assert_eq!(summary.profile, "brainstormer");
    assert_eq!(summary.model.as_deref(), Some("neon"));
    assert_eq!(summary.place, "new worktree palette-m");
    assert_eq!(summary.short_place, "palette-m");

    state.begin_launch(summary);
    assert!(state.is_launching());

    for (code, mods) in [
        (KeyCode::Enter, KeyModifiers::NONE),
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Down, KeyModifiers::NONE),
        (KeyCode::Up, KeyModifiers::NONE),
        (KeyCode::Tab, KeyModifiers::NONE),
        (KeyCode::BackTab, KeyModifiers::SHIFT),
        (KeyCode::Backspace, KeyModifiers::NONE),
        (KeyCode::Char('x'), KeyModifiers::NONE),
        (KeyCode::Char('u'), KeyModifiers::CONTROL),
        (KeyCode::Char('s'), KeyModifiers::CONTROL),
        (KeyCode::Char('x'), KeyModifiers::CONTROL),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        assert_eq!(
            state.handle_key(code, mods, 10),
            KeyOutcome::Continue,
            "key {code:?} {mods:?} must be ignored while launching"
        );
    }
    assert_eq!(state.query, query_before);
    assert_eq!(state.selected, selected_before);

    state.tick_launch(Duration::from_millis(1900), 1);
    let buf_early = fixtures::render_state_buffer(&mut state, 100, 30, true);
    let input_line: String = (0..100).map(|x| buf_early[(x, 1)].symbol()).collect();
    assert!(
        !input_line.contains('█'),
        "input cursor must hide while launching: {input_line:?}"
    );
    let footer_early = footer_row(&mut state, 100, 30);
    assert!(
        footer_early.contains(crate::cli::spinner::SPINNER_FRAMES[1])
            && footer_early.contains("launching brainstormer on neon in new worktree palette-m…"),
        "launching footer below 2s: {footer_early:?}"
    );
    assert!(
        !footer_early.trim_end().ends_with("1s"),
        "elapsed must not show before 2s: {footer_early:?}"
    );

    state.tick_launch(Duration::from_secs(4), 0);
    let footer_100 = footer_row(&mut state, 100, 30);
    assert!(
        footer_100.contains("launching brainstormer on neon in new worktree palette-m…")
            && footer_100.trim_end().ends_with("4s"),
        "100-col launching footer at 4s: {footer_100:?}"
    );
    let footer_60 = footer_row(&mut state, 60, 16);
    assert!(
        footer_60.contains("launching brainstormer on neon in palette-m…")
            && footer_60.trim_end().ends_with("4s"),
        "60-col launching footer at 4s: {footer_60:?}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Close
    );
}

#[test]
fn failure_stderr_parser_and_failed_state_persistence_follow_ruling_4() {
    let stderr_with_warnings = "\
rimz: warning: the room root and current Git root differ
  room root: /workspace/main
  error: indented line inside warning is ignored
warning: folder trust not yet granted
  run `rimz doctor` to inspect
error: first error line
error: worktree `stage-file` has work in progress; launch fresh with `rimz agents brainstormer -w stage-file --existing`
  worktree `stage-file`: created 2h ago
    last agent activity: 15m ago
";
    assert_eq!(
        extract_failure_notice(Some(1), stderr_with_warnings),
        "worktree `stage-file` has work in progress; launch fresh with `rimz agents brainstormer -w stage-file --existing`"
    );

    let stderr_no_error_prefix = "\
rimz: warning: something minor
  continuation line
fatal: git worktree add failed
";
    assert_eq!(
        extract_failure_notice(Some(1), stderr_no_error_prefix),
        "fatal: git worktree add failed"
    );

    assert_eq!(
        extract_failure_notice(Some(1), "warning: only a warning\n  with detail\n"),
        "exit 1"
    );
    assert_eq!(extract_failure_notice(Some(2), "   \n\n"), "exit 2");

    let mut state = launch_state(setup(), Some("/project"));
    let summary = state.current_launch_summary().unwrap();
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        stderr_with_warnings.to_owned(),
    ));
    assert!(!state.closed);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: "launch failed: worktree `stage-file` has work in progress; launch fresh with `rimz agents brainstormer -w stage-file --existing`".to_owned(),
        })
    );
    let failed_footer = footer_row(&mut state, 100, 30);
    assert!(
        failed_footer.contains("⏎ retry")
            && failed_footer.contains("⇥ options")
            && failed_footer.contains("esc for j/k"),
        "failed footer hints: {failed_footer:?}"
    );

    type_text(&mut state, " --modle neon");
    let err_notice = state.active_notice().expect("parse error takes notice");
    assert!(err_notice.text.contains("--modle"), "{err_notice:?}");
    assert!(state.launch_failure().is_some());
    state.set_query("+ --existing".to_owned());
    let returned = state
        .active_notice()
        .expect("failure notice returns after parse error clears");
    assert!(
        returned.text.starts_with("launch failed: worktree"),
        "{returned:?}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );

    state.move_selection(1);
    assert!(state.launch_failure().is_none());
    assert_eq!(state.active_notice(), None);

    let summary2 = state.current_launch_summary().unwrap();
    state.begin_launch(summary2);
    state.finish_launch(LaunchChildOutcome::SpawnError(
        "permission denied".to_owned(),
    ));
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: "launch failed: permission denied".to_owned(),
        })
    );
    assert!(state.launch_failure().is_some());
}

#[test]
fn repeat_drops_agent_name_and_named_from_trunk_while_preserving_other_flags() {
    for recorded in [
        vec![
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "neon",
            "-n",
            "lead",
            "-w",
            "stage-file",
        ],
        vec![
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "neon",
            "--name",
            "lead",
            "-w",
            "stage-file",
        ],
        vec![
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "neon",
            "--name=lead",
            "-w",
            "stage-file",
        ],
        vec![
            "agents",
            "launch",
            "brainstormer",
            "--model",
            "neon",
            "-nlead",
            "-w",
            "stage-file",
        ],
    ] {
        let owned: Vec<String> = recorded.into_iter().map(str::to_owned).collect();
        let replay =
            prepare_repeat(&owned, Path::new("/workspace/main"), None).expect("valid repeat");
        assert_eq!(
            replay.args,
            [
                "agents",
                "launch",
                "brainstormer",
                "--model",
                "neon",
                "-w",
                "stage-file",
            ]
        );
        assert_eq!(replay.query, "+brainstormer --model neon -w stage-file");
    }

    let named_wt: Vec<String> = [
        "agents",
        "launch",
        "brainstormer",
        "-w",
        "palette-m",
        "--from-trunk",
        "-n",
        "lead",
        "--prompt",
        "-n keep-me",
        "--",
        "-n",
        "pass-through",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let replay_named =
        prepare_repeat(&named_wt, Path::new("/workspace/main"), None).expect("named wt repeat");
    assert_eq!(
        replay_named.args,
        [
            "agents",
            "launch",
            "brainstormer",
            "-w",
            "palette-m",
            "--prompt=-n keep-me",
            "--",
            "-n",
            "pass-through",
        ]
    );

    let unnamed_wt: Vec<String> = [
        "agents",
        "launch",
        "coder",
        "-w",
        "--from-trunk",
        "-n",
        "lead",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let replay_unnamed =
        prepare_repeat(&unnamed_wt, Path::new("/workspace/main"), None).expect("unnamed wt repeat");
    assert_eq!(
        replay_unnamed.args,
        ["agents", "launch", "coder", "-w", "--from-trunk"]
    );
}

#[test]
fn launch_command_strips_pane_vars_even_for_new_pane() {
    let workspace = ResolvedWorkspace {
        workspace_id: rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/project")),
        project_root: PathBuf::from("/project"),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Repo,
        worktree_root: PathBuf::from("/project"),
        worktree_branch: None,
        session_name: "room".to_owned(),
        mux_hint: None,
    };
    let envs_of = |args: &[&str]| {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let cmd = launch_command(std::path::Path::new("/bin/rimz"), &workspace, &owned);
        cmd.get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(std::ffi::OsStr::to_os_string)))
            .collect::<std::collections::BTreeMap<_, _>>()
    };

    for args in [
        &["agents", "launch", "coder"][..],
        &["agents", "launch", "coder", "--new-tab"],
        &["agents", "launch", "coder", "--new-pane"],
        &["agents", "launch", "coder", "--prompt=--new-pane"],
        &["agents", "launch", "coder", "--", "--new-pane"],
    ] {
        let envs = envs_of(args);
        assert_eq!(
            envs.get(std::ffi::OsStr::new("TMUX_PANE")),
            Some(&None),
            "{args:?}"
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("ZELLIJ_PANE_ID")),
            Some(&None),
            "{args:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn detached_launch_child_captures_stderr_isolates_pgid_and_survives_drop_under_large_output() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, Instant};

    let mut capture = create_capture_file("launch.stderr").expect("create stderr capture file");
    assert_eq!(
        capture.metadata().expect("capture metadata").nlink(),
        0,
        "stderr capture file must be unlinked immediately on Unix"
    );
    capture.write_all(b"boom").expect("write capture");
    capture.seek(SeekFrom::Start(0)).expect("seek capture");
    let mut roundtrip = String::new();
    capture
        .read_to_string(&mut roundtrip)
        .expect("read capture");
    assert_eq!(roundtrip, "boom");

    let mut fail_cmd = std::process::Command::new("/bin/sh");
    fail_cmd.args([
        "-c",
        "if [ -t 0 ]; then echo 'error: stdin was tty' >&2; exit 2; fi; \
         echo 'stdout noise'; \
         echo 'rimz: warning: head' >&2; \
         echo 'error: boom detail' >&2; \
         exit 1",
    ]);
    let mut running = RunningLaunch::spawn_command(fail_cmd, vec![]).expect("spawn fail child");
    let deadline = Instant::now() + Duration::from_secs(5);
    let outcome = loop {
        if let Some(LaunchPollEvent::Exited(out)) = running.poll() {
            break out;
        }
        assert!(Instant::now() < deadline, "fail child timed out");
        std::thread::sleep(Duration::from_millis(10));
    };
    match outcome {
        LaunchChildOutcome::Failed { exit_code, stderr } => {
            assert_eq!(exit_code, Some(1));
            assert!(stderr.contains("error: boom detail"), "stderr={stderr:?}");
            assert!(!stderr.contains("stdout noise"), "stderr={stderr:?}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }

    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("done");
    let parent_pgid = nix::unistd::getpgrp().as_raw();
    let mut detach_cmd = std::process::Command::new("/bin/sh");
    detach_cmd
        .env("MARKER", &marker)
        .env("PARENT_PGID", parent_pgid.to_string())
        .args([
            "-c",
            "sleep 0.15; \
             PGID=$(ps -o pgid= -p $$ | tr -d ' '); \
             if [ \"$PGID\" = \"$PARENT_PGID\" ]; then echo same-pgid > \"$MARKER\"; exit 0; fi; \
             dd if=/dev/zero bs=1024 count=192 2>/dev/null | tr '\\0' 'o'; \
             dd if=/dev/zero bs=1024 count=192 2>/dev/null | tr '\\0' 'e' >&2; \
             echo ok > \"$MARKER\"",
        ]);
    let detached = RunningLaunch::spawn_command(detach_cmd, vec![]).expect("spawn detached child");
    drop(detached);

    let detach_deadline = Instant::now() + Duration::from_secs(5);
    let result = loop {
        if let Ok(content) = std::fs::read_to_string(&marker)
            && !content.trim().is_empty()
        {
            break content.trim().to_owned();
        }
        assert!(
            Instant::now() < detach_deadline,
            "detached child did not complete after RunningLaunch drop"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        result, "ok",
        "child must have its own pgid and finish writes"
    );
}

fn picker_test_state(opener: Option<PaneId>, history: FoldedHistory) -> PaletteState {
    let mut setup = LaunchSetup {
        profiles: vec![
            Profile {
                name: "antigravity".to_owned(),
                kind: "antigravity".to_owned(),
                brand_kind: Some("antigravity".to_owned()),
                model: String::new(),
                tier: None,
                effort: String::new(),
                fast: false,
                description: "Antigravity default session.".to_owned(),
            },
            Profile {
                name: "brainstormer".to_owned(),
                kind: "claude".to_owned(),
                brand_kind: Some("claude".to_owned()),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                fast: false,
                description: "Brainstormer profile.".to_owned(),
            },
            Profile {
                name: "conductor".to_owned(),
                kind: "antigravity".to_owned(),
                brand_kind: Some("antigravity".to_owned()),
                model: "neon".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                fast: false,
                description: "Conductor profile.".to_owned(),
            },
            Profile {
                name: "opus".to_owned(),
                kind: "claude".to_owned(),
                brand_kind: Some("claude".to_owned()),
                model: "opus[1m]".to_owned(),
                tier: None,
                effort: "medium".to_owned(),
                fast: false,
                description: "Opus 1M profile.".to_owned(),
            },
        ],
        teams: Vec::new(),
        root: PathBuf::from("/workspace/main"),
        trees: Some(vec![
            Tree {
                name: "engine-dedup".to_owned(),
                path: PathBuf::from("/workspace/worktrees/engine-dedup"),
                branch: "engine-dedup".to_owned(),
            },
            Tree {
                name: "account-facts".to_owned(),
                path: PathBuf::from("/workspace/worktrees/account-facts"),
                branch: "account-facts".to_owned(),
            },
            Tree {
                name: "zeta-clean".to_owned(),
                path: PathBuf::from("/workspace/worktrees/zeta-clean"),
                branch: "feature/zeta".to_owned(),
            },
            Tree {
                name: "alpha-clean".to_owned(),
                path: PathBuf::from("/workspace/worktrees/alpha-clean"),
                branch: "feature/alpha".to_owned(),
            },
        ]),
        catalog: fixtures::fixture_catalog(),
        history,
        resolved_efforts: std::collections::HashMap::new(),
        prompt_history_enabled: true,
        prompt_history: Vec::new(),
        prompt_history_notice: None,
        editor_name: "nvim".to_owned(),
        use_zellij_editor_chord: false,
        now: Some(fixtures::fixture_now()),
    };
    setup.profiles.sort_by(|a, b| a.name.cmp(&b.name));
    let mut state = PaletteState::new(Mode::New, opener.clone(), "room").with_launch(setup);
    let make_card = |id: &str, pane_num: u32, handle: &str, agent: bool, wt: &str, root: bool| {
        let checkout = if root {
            PathBuf::from("/workspace/main")
        } else {
            PathBuf::from(format!("/workspace/worktrees/{wt}"))
        };
        Candidate {
            id: id.to_owned(),
            pane: Some(PaneId::from_parts(
                rimz::MuxName::Tmux,
                format!("%{pane_num}"),
            )),
            target: format!("{handle}#{wt}"),
            agent,
            compact: agent,
            label: handle.to_owned(),
            name: String::new(),
            role: None,
            kind: if agent {
                "claude".to_owned()
            } else {
                String::new()
            },
            status: "running".to_owned(),
            description: String::new(),
            row_description: String::new(),
            worktree: wt.to_owned(),
            branch: if root {
                "main".to_owned()
            } else {
                wt.to_owned()
            },
            pr: None,
            group_key: if root {
                "root".to_owned()
            } else {
                format!("channel:{wt}")
            },
            checkout: Some(checkout.clone()),
            place: if root {
                CardPlace::RoomCheckout {
                    name: "main".to_owned(),
                    path: checkout,
                }
            } else {
                CardPlace::Worktree {
                    name: wt.to_owned(),
                    path: checkout,
                }
            },
            cohort: None,
            team: None,
            status_head: status_head_from_str(agent, "running"),
            age_clock: RowAgeClock::None,
            unread: false,
            inbox_key: rest_inbox_key(pane_num as usize),
            ask_kind: None,
            ask_detail: None,
            extra_asks: 0,
            error_or_pause_reason: None,
            unloaded: false,
            model_display: None,
            effort: None,
            fast: false,
            last_activity: None,
            registered_at: None,
            context_percent: None,
            resumable: agent,
        }
    };
    state.refresh(
        vec![
            make_card("c2", 2, "@level-kernel", true, "root", true),
            make_card("c3", 3, "@a-one", true, "engine-dedup", false),
            make_card("c4", 4, "@a-two", true, "engine-dedup", false),
            make_card("c5", 5, "@b-one", true, "account-facts", false),
            make_card("p6", 6, "sh", false, "alpha-clean", false),
        ],
        true,
    );
    state
}

fn press_text(state: &mut PaletteState, text: &str) {
    for ch in text.chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
}

fn input_row(state: &mut PaletteState, width: u16, height: u16) -> String {
    let buf = fixtures::render_state_buffer(state, width, height, true);
    (0..width).map(|x| buf[(x, 1)].symbol()).collect()
}

#[test]
fn tab_and_shift_tab_cycle_all_fields_wrap_and_skip_unavailable() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut state, "brain");

    let expected = [
        "› model:",
        "› effort:",
        "› where:",
        "› open:",
        "› mode:",
        "› fast:",
        "› name:",
        "› prompt",
        "› model:",
    ];
    for crumb in expected {
        assert_eq!(
            state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10),
            KeyOutcome::Continue
        );
        let line = input_row(&mut state, 100, 30);
        assert!(
            line.contains(crumb),
            "expected {crumb:?} in input line, got {line:?}"
        );
    }

    for crumb in ["› prompt", "› name:", "› fast:", "› mode:", "› open:"] {
        assert_eq!(
            state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
            KeyOutcome::Continue
        );
        let line = input_row(&mut state, 100, 30);
        assert!(
            line.contains(crumb),
            "expected {crumb:?} on Shift-Tab, got {line:?}"
        );
    }

    let mut from_list = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut from_list, "brain");
    from_list.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert!(
        input_row(&mut from_list, 100, 30).contains("› prompt"),
        "Shift-Tab from list must open prompt"
    );

    let mut no_fast = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut no_fast, "brain --model neon");
    let mut seen = Vec::new();
    for _ in 0..7 {
        no_fast.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        seen.push(input_row(&mut no_fast, 100, 30));
    }
    assert!(seen[0].contains("› model:"), "{seen:?}");
    assert!(seen[1].contains("› effort:"), "{seen:?}");
    assert!(seen[2].contains("› where:"), "{seen:?}");
    assert!(seen[3].contains("› open:"), "{seen:?}");
    assert!(seen[4].contains("› mode:"), "{seen:?}");
    assert!(
        seen[5].contains("› name:"),
        "fast must be skipped: {seen:?}"
    );
    assert!(seen[6].contains("› prompt"), "{seen:?}");

    let mut no_effort = picker_test_state(opener, FoldedHistory::default());
    type_text(&mut no_effort, "brain --model gemini-pro-orchestrator");
    no_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(input_row(&mut no_effort, 100, 30).contains("› model:"));
    no_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        input_row(&mut no_effort, 100, 30).contains("› where:"),
        "EffortAuthority::None must skip effort"
    );
}

#[test]
fn picker_preview_does_not_mutate_query_and_esc_or_empty_backspace_restores() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener, FoldedHistory::default());
    type_text(&mut state, "brain");
    assert_eq!(state.query, "+brain");

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.input_mode, InputMode::Typing);
    press_text(&mut state, "neon");
    assert_eq!(
        state.query, "+brain",
        "browsing/filtering a picker must never mutate state.query"
    );
    let preview_footer = state.footer_command();
    assert_eq!(
        preview_footer,
        (
            "$ rimz agents launch brainstormer --model neon".to_owned(),
            true
        )
    );
    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        rendered.contains("› model") && rendered.contains("neon"),
        "details form must preview highlighted model with › marker:\n{rendered}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(state.input_mode, InputMode::Navigating);
    assert_eq!(state.query, "+brain");
    assert!(input_row(&mut state, 100, 30).contains("j/k"));
    assert!(footer_row(&mut state, 60, 16).contains("esc cancel"));

    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(state.input_mode, InputMode::Navigating);
    assert_eq!(state.query, "+brain");
    assert!(!input_row(&mut state, 100, 30).contains("› model:"));
    assert_eq!(
        state.footer_command().0,
        "$ rimz agents launch brainstormer"
    );

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.input_mode, InputMode::Navigating);
    state.handle_key(KeyCode::Char('j'), KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+brain", "j in picker nav only moves preview");
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        state.input_mode,
        InputMode::Navigating,
        "Enter restores the list Navigating mode the picker was opened from"
    );
    assert!(
        state.query.contains("--model"),
        "Enter took the highlighted model: {}",
        state.query
    );

    let saved_query = state.query.clone();
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "ca");
    assert_eq!(state.input_mode, InputMode::Typing);
    state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    assert!(
        input_row(&mut state, 100, 30).contains("› model:"),
        "erasing last filter char keeps picker open"
    );
    state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    assert!(
        !input_row(&mut state, 100, 30).contains("› model:"),
        "Backspace on empty filter closes picker"
    );
    assert_eq!(state.query, saved_query);

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(state.input_mode, InputMode::Typing);
    press_text(&mut state, "check the diff");
    assert_eq!(
        state.query, saved_query,
        "prompt typing previews before commit"
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(state.input_mode, InputMode::Navigating);
    assert!(
        state.query.contains("--prompt 'check the diff'"),
        "Esc in Prompt must keep text: {}",
        state.query
    );
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate,
        "Enter in Prompt must launch"
    );
}

#[test]
fn rule_6_1_3_picks_write_and_remove_flags_preserving_every_other_byte() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let mut messy = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(
        &mut messy,
        "brain   --budget 5   --model neon   --   --raw-arg",
    );
    messy.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut messy, "carbon");
    messy.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        messy.query,
        "+brain   --budget 5   --model carbon   --   --raw-arg"
    );

    let mut prof_row = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut prof_row, "brain --model neon");
    prof_row.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut prof_row, "opus");
    prof_row.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(prof_row.query, "+brain");

    use rimz::config::{CombinationFields, CombinationKey};
    let mut history = FoldedHistory::default();
    let brain_neon_key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    history.recents.push(launch::RecentRow {
        key: brain_neon_key.clone(),
        member_keys: vec![brain_neon_key],
        pinned: false,
        stats: None,
    });
    let mut rec_row = picker_test_state(opener.clone(), history);
    press_text(&mut rec_row, "brain");
    rec_row.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut rec_row, "opus");
    rec_row.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(rec_row.query, "+brain --model opus");

    let mut eff = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut eff, "brain --effort xhigh");
    eff.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    eff.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut eff, "high");
    eff.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(eff.query, "+brain");

    let mut no_model = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut no_model, "antigravity --model neon");
    no_model.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut no_model, "provider default");
    no_model.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(no_model.query, "+antigravity");

    let mut full = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut full, "brain 'old prompt'");
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut full, "engine-dedup");
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    full.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut full, "yolo");
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut full, "on");
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut full, "lead-1");
    full.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    full.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    press_text(&mut full, "new prompt");
    full.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    let args = full.selected_action().expect("ready action").args;
    assert!(
        args.windows(2).any(|w| w == ["-w", "engine-dedup"]),
        "{args:?}"
    );
    assert!(!args.iter().any(|a| a == "--new-pane"), "{args:?}");
    assert!(args.iter().any(|a| a == "--bg"), "{args:?}");
    assert!(args.iter().any(|a| a == "--yolo"), "{args:?}");
    assert!(args.iter().any(|a| a == "--fast"), "{args:?}");
    assert!(args.windows(2).any(|w| w == ["-n", "lead-1"]), "{args:?}");
    assert!(
        args.windows(2).any(|w| w == ["--prompt", "new prompt"]),
        "{args:?}"
    );
    assert!(
        !full.query.contains("old prompt"),
        "positional prompt must be replaced: {}",
        full.query
    );

    let mut clear_pane = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut clear_pane, "brain --new-pane");
    assert!(clear_pane.selected_action().is_none());
    for _ in 0..4 {
        clear_pane.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    clear_pane.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(clear_pane.query, "+brain");
    assert!(clear_pane.selected_action().is_some());
}

#[test]
fn rule_6_1_4_pick_removals_and_notices() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let mut eff_drop = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut eff_drop, "brain --model neon --effort xhigh");
    eff_drop.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut eff_drop, "carbon");
    eff_drop.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(eff_drop.query, "+brain --model carbon");
    assert_eq!(
        eff_drop.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon does not take xhigh; effort is its default, high".to_owned(),
        })
    );

    let mut eff_none = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut eff_none, "brain --effort high");
    eff_none.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut eff_none, "gemini-pro-orchestrator");
    eff_none.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(eff_none.query, "+brain --model gemini-pro-orchestrator");
    assert_eq!(
        eff_none.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "gemini-pro-orchestrator takes no effort; --effort high removed".to_owned(),
        })
    );

    let mut fast_drop = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut fast_drop, "brain --fast");
    fast_drop.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut fast_drop, "neon");
    fast_drop.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(fast_drop.query, "+brain --model neon");
    assert_eq!(
        fast_drop.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "antigravity has no fast mode; --fast removed".to_owned(),
        })
    );

    let mut tier_drop = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut tier_drop, "brain --tier senior");
    tier_drop.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut tier_drop, "neon");
    tier_drop.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(tier_drop.query, "+brain --model neon");
    assert_eq!(
        tier_drop.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "--tier senior replaced by --model neon".to_owned(),
        })
    );

    let mut cwd_drop = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut cwd_drop, "brain --cwd /tmp/other");
    cwd_drop.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    cwd_drop.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    cwd_drop.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut cwd_drop, "engine-dedup");
    cwd_drop.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(cwd_drop.query, "+brain -w engine-dedup");
    assert_eq!(
        cwd_drop.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "--cwd replaced by -w engine-dedup".to_owned(),
        })
    );
}

#[test]
fn where_picker_uses_published_snapshot_counts_exact_match_and_worktree_validator() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener, FoldedHistory::default());
    type_text(&mut state, "brain");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);

    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(rendered.contains("AGENTS HERE"), "{rendered}");
    assert!(rendered.contains("OTHER WORKTREES"), "{rendered}");
    assert!(
        rendered.contains("engine-dedup") && rendered.contains("2 agents"),
        "{rendered}"
    );
    assert!(
        rendered.contains("account-facts") && rendered.contains("1 agent"),
        "{rendered}"
    );
    let engine_pos = rendered.find("engine-dedup").unwrap();
    let account_pos = rendered.find("account-facts").unwrap();
    let other_pos = rendered.find("OTHER WORKTREES").unwrap();
    let alpha_pos = rendered.find("alpha-clean").unwrap();
    let zeta_pos = rendered.find("zeta-clean").unwrap();
    assert!(engine_pos < account_pos && account_pos < other_pos);
    assert!(other_pos < alpha_pos && alpha_pos < zeta_pos);

    press_text(&mut state, "palette-m");
    let named = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(named.contains("+ new worktree palette-m"), "{named}");
    assert_eq!(
        state.footer_command().0,
        "$ rimz agents launch brainstormer -w palette-m --from-trunk"
    );

    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "engine-dedup");
    let exact = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(!exact.contains("+ new worktree"), "{exact}");
    assert_eq!(
        state.footer_command().0,
        "$ rimz agents launch brainstormer -w engine-dedup"
    );

    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "palette m");
    let expected_err = rimz::worktree::parse_requested_name("palette m")
        .unwrap_err()
        .to_string();
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: expected_err,
        })
    );
    assert!(!state.footer_command().1, "invalid where name mutes footer");
    assert!(footer_row(&mut state, 100, 30).contains("fix the name"));
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(
        input_row(&mut state, 100, 30).contains("› where:"),
        "Enter on invalid where name stays in picker"
    );
}

#[test]
fn name_field_reuses_launcher_validator_and_open_picker_omits_pane_rows() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut state, "brain");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert!(input_row(&mut state, 100, 30).contains("› name:"));
    press_text(&mut state, "brainstorm neon");

    let expected_err = rimz::harness::plan::validate_agent_name("brainstorm neon")
        .unwrap_err()
        .to_string();
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: expected_err,
        })
    );
    assert!(!state.footer_command().1);
    assert!(footer_row(&mut state, 100, 30).contains("fix the name"));
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(input_row(&mut state, 100, 30).contains("› name:"));
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(state.input_mode, InputMode::Navigating);
    assert_eq!(state.query, "+brain -n 'brainstorm neon'");

    for case_opener in [opener, None] {
        let mut open_state = picker_test_state(case_opener.clone(), FoldedHistory::default());
        type_text(&mut open_state, "brain");
        for _ in 0..4 {
            open_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        }
        let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(
            &mut open_state,
            60,
            16,
            true,
        ));
        assert!(
            rendered.contains("no pane offered: the palette cannot split a pane"),
            "{case_opener:?}:\n{rendered}"
        );
        assert!(
            !rendered.contains("--new-pane"),
            "pane rows must not appear ({case_opener:?}):\n{rendered}"
        );
        assert!(
            input_row(&mut open_state, 60, 16)
                .trim_end()
                .ends_with(" 2"),
            "{case_opener:?}"
        );
    }
}

#[test]
fn model_and_effort_pickers_handle_unlisted_variant_and_checked_filtering() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let mut unknown = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut unknown, "brain");
    unknown.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut unknown, "neom");
    let rendered =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut unknown, 100, 30, true));
    assert!(rendered.contains("+ use neom as written"), "{rendered}");
    assert!(rendered.contains("not in the catalog"), "{rendered}");
    assert_eq!(
        unknown.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "neom is not a model RimZ knows: did you mean neon? Enter uses it as written"
                .to_owned(),
        })
    );
    unknown.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(unknown.query, "+brain --model neom");

    let mut variant = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut variant, "conductor");
    variant.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut variant, "opus");
    variant.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let var_render =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut variant, 60, 16, true));
    assert!(var_render.contains("opus[1m]"), "{var_render}");
    assert!(var_render.contains("→ claude"), "{var_render}");
    assert_eq!(
        variant.footer_command().0,
        "$ rimz agents launch conductor --model 'opus[1m]'"
    );

    let mut unchecked = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut unchecked, "brain");
    unchecked.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    unchecked.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut unchecked, "ultra");
    let eff_render = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut unchecked,
        100,
        30,
        true,
    ));
    assert!(
        eff_render.contains("+ use ultra as written"),
        "{eff_render}"
    );
    assert_eq!(unchecked.active_notice(), None);
    unchecked.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(unchecked.query, "+brain --effort ultra");

    let mut checked = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut checked, "brain --model neon");
    checked.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    checked.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut checked, "ultra");
    assert_eq!(
        checked.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(
        input_row(&mut checked, 100, 30).contains("› effort:"),
        "Enter must be inert when checked effort has no match"
    );
}

#[test]
fn repeat_launch_selects_matching_row_when_data_lands() {
    use rimz::config::{CombinationFields, CombinationKey};

    let make_history = || {
        let brain_neon = CombinationKey::new(CombinationFields {
            profile: "brainstormer".to_owned(),
            model: Some("neon".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        let brain_plain = CombinationKey::for_profile("brainstormer").unwrap();
        FoldedHistory {
            pins: Vec::new(),
            recents: vec![
                RecentRow {
                    key: brain_neon.clone(),
                    member_keys: vec![brain_neon],
                    pinned: false,
                    stats: None,
                },
                RecentRow {
                    key: brain_plain.clone(),
                    member_keys: vec![brain_plain],
                    pinned: false,
                    stats: None,
                },
            ],
            load_notice: None,
            config_path: "~/.rimz/config.toml".to_owned(),
        }
    };

    let make_setup = || {
        let state = picker_test_state(None, make_history());
        state.launch_setup().cloned().expect("ready setup")
    };

    let recorded: Vec<String> = ["agents", "launch", "brainstormer", "-w", "stage-file"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let replay =
        prepare_repeat(&recorded, Path::new("/workspace/main"), None).expect("valid repeat");
    let mut state = PaletteState::new(Mode::New, None, "room");
    state.set_repeat_query(replay.query.clone(), replay.args.clone());
    state.begin_launch(replay.summary.clone());
    state.set_launch_state(LaunchDataState::Loading { slow: false });
    state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: worktree `stage-file` has work in progress".to_owned(),
    ));

    assert_eq!(
        state.selected_action().map(|a| a.args),
        Some(replay.args.clone()),
        "retry must rerun the replayed command, not merge the top recent's --model neon"
    );
    assert_eq!(
        state.footer_command().0,
        "$ rimz agents launch brainstormer -w stage-file"
    );
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    let model_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Model))
        .expect("model row");
    let model_text: String = model_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(model_text, "opus");

    let yolo_recorded: Vec<String> = ["agents", "launch", "brainstormer", "--yolo"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let yolo_replay = prepare_repeat(&yolo_recorded, Path::new("/workspace/main"), None)
        .expect("valid yolo repeat");
    let mut yolo_state = PaletteState::new(Mode::New, None, "room");
    yolo_state.set_repeat_query(yolo_replay.query.clone(), yolo_replay.args.clone());
    yolo_state.begin_launch(yolo_replay.summary.clone());
    yolo_state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: boom".to_owned(),
    ));
    yolo_state.set_launch_state(LaunchDataState::Loading { slow: false });
    yolo_state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));

    assert_eq!(
        yolo_state.selected_action().map(|a| a.args),
        Some(yolo_replay.args),
        "fallback must pick the profile row, not brainstormer · neon"
    );
    assert_eq!(
        yolo_state.footer_command().0,
        "$ rimz agents launch brainstormer --yolo"
    );

    let root_recorded: Vec<String> = ["agents", "launch", "brainstormer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let tree_opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3"));
    let mut tree_state = PaletteState::new(Mode::New, tree_opener, "room");
    tree_state.refresh(
        vec![Candidate {
            id: "c3".to_owned(),
            pane: Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3")),
            target: "@a-one#engine-dedup".to_owned(),
            agent: true,
            compact: true,
            label: "@a-one".to_owned(),
            name: String::new(),
            role: None,
            kind: "claude".to_owned(),
            status: "running".to_owned(),
            description: String::new(),
            row_description: String::new(),
            worktree: "engine-dedup".to_owned(),
            branch: "engine-dedup".to_owned(),
            pr: None,
            group_key: "channel:engine-dedup".to_owned(),
            checkout: Some(PathBuf::from("/workspace/worktrees/engine-dedup")),
            place: CardPlace::Worktree {
                name: "engine-dedup".to_owned(),
                path: PathBuf::from("/workspace/worktrees/engine-dedup"),
            },
            cohort: None,
            team: None,
            status_head: status_head_from_str(true, "running"),
            age_clock: RowAgeClock::None,
            unread: false,
            inbox_key: rest_inbox_key(0),
            ask_kind: None,
            ask_detail: None,
            extra_asks: 0,
            error_or_pause_reason: None,
            unloaded: false,
            model_display: None,
            effort: None,
            fast: false,
            last_activity: None,
            registered_at: None,
            context_percent: None,
            resumable: true,
        }],
        true,
    );
    let tree_replay = prepare_repeat(
        &root_recorded,
        Path::new("/workspace/main"),
        tree_state.current_checkout().as_deref(),
    )
    .expect("valid root repeat");
    assert_eq!(
        tree_replay.args,
        [
            "agents",
            "launch",
            "brainstormer",
            "--cwd",
            "/workspace/main"
        ]
    );
    tree_state.set_repeat_query(tree_replay.query.clone(), tree_replay.args.clone());
    tree_state.begin_launch(tree_replay.summary.clone());
    tree_state.set_launch_state(LaunchDataState::Loading { slow: false });
    tree_state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
    tree_state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: launch failed".to_owned(),
    ));

    assert_eq!(
        tree_state.selected_action().map(|a| a.args),
        Some(tree_replay.args),
        "repeat retry from a tree opener must run the same root argv as the first launch"
    );
    let tree_entries = tree_state.entries();
    assert_eq!(
        tree_state
            .selected_new_row(&tree_entries)
            .and_then(|row| match row {
                SelectedNewRow::Recent { row, .. } => Some(row.key.clone()),
                SelectedNewRow::Profile(_) | SelectedNewRow::Team(_) => None,
            }),
        Some(CombinationKey::for_profile("brainstormer").unwrap()),
        "tree opener repeat must select the matching recent row"
    );
}

#[test]
fn repeat_retry_keeps_channel_record_verbatim_from_unmanaged_opener() {
    use rimz::config::{CombinationFields, CombinationKey};

    let brain_neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let brain_plain = CombinationKey::for_profile("brainstormer").unwrap();
    let history = FoldedHistory {
        pins: Vec::new(),
        recents: vec![
            RecentRow {
                key: brain_neon.clone(),
                member_keys: vec![brain_neon],
                pinned: false,
                stats: None,
            },
            RecentRow {
                key: brain_plain.clone(),
                member_keys: vec![brain_plain.clone()],
                pinned: false,
                stats: None,
            },
        ],
        load_notice: None,
        config_path: "~/.rimz/config.toml".to_owned(),
    };
    let setup = picker_test_state(None, history)
        .launch_setup()
        .cloned()
        .expect("ready setup");

    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%9"));
    let mut state = PaletteState::new(Mode::New, opener, "room");
    state.refresh(
        vec![Candidate {
            id: "c9".to_owned(),
            pane: Some(PaneId::from_parts(rimz::MuxName::Tmux, "%9")),
            target: "@other#ext".to_owned(),
            agent: true,
            compact: true,
            label: "@other".to_owned(),
            name: String::new(),
            role: None,
            kind: "claude".to_owned(),
            status: "running".to_owned(),
            description: String::new(),
            row_description: String::new(),
            worktree: "ext".to_owned(),
            branch: "main".to_owned(),
            pr: None,
            group_key: "/tmp/other".to_owned(),
            checkout: Some(PathBuf::from("/tmp/other")),
            place: CardPlace::OtherCheckout {
                path: PathBuf::from("/tmp/other"),
            },
            cohort: None,
            team: None,
            status_head: status_head_from_str(true, "running"),
            age_clock: RowAgeClock::None,
            unread: false,
            inbox_key: rest_inbox_key(0),
            ask_kind: None,
            ask_detail: None,
            extra_asks: 0,
            error_or_pause_reason: None,
            unloaded: false,
            model_display: None,
            effort: None,
            fast: false,
            last_activity: None,
            registered_at: None,
            context_percent: None,
            resumable: true,
        }],
        true,
    );

    let recorded: Vec<String> = ["agents", "launch", "brainstormer", "--channel", "review"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let replay = prepare_repeat(
        &recorded,
        Path::new("/workspace/main"),
        state.current_checkout().as_deref(),
    )
    .expect("valid channel repeat");
    assert_eq!(replay.args, recorded);
    assert_eq!(replay.query, "+brainstormer --channel review");

    state.set_repeat_query(replay.query.clone(), replay.args.clone());
    state.begin_launch(replay.summary.clone());
    state.set_launch_state(LaunchDataState::Loading { slow: false });
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: launch failed".to_owned(),
    ));

    assert_eq!(
        state.selected_action().map(|a| a.args),
        Some(replay.args),
        "channel repeat retry from unmanaged checkout must run exact replayed argv"
    );
    assert_eq!(
        state.footer_command(),
        (
            "$ rimz agents launch brainstormer --channel review".to_owned(),
            true
        )
    );
    let entries = state.entries();
    assert_eq!(
        state
            .selected_new_row(&entries)
            .and_then(|row| row.row_key().cloned()),
        Some(brain_plain),
        "channel repeat must select matching plain row, not top neon recent"
    );
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    let where_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let where_text: String = where_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(where_text, "#review  channel");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
}

#[test]
fn repeat_retry_keeps_root_record_when_opener_card_lands_after_prepare_repeat() {
    use rimz::config::{CombinationFields, CombinationKey};

    let make_setup = || {
        let brain_neon = CombinationKey::new(CombinationFields {
            profile: "brainstormer".to_owned(),
            model: Some("neon".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        let brain_plain = CombinationKey::for_profile("brainstormer").unwrap();
        let history = FoldedHistory {
            pins: Vec::new(),
            recents: vec![
                RecentRow {
                    key: brain_neon.clone(),
                    member_keys: vec![brain_neon],
                    pinned: false,
                    stats: None,
                },
                RecentRow {
                    key: brain_plain.clone(),
                    member_keys: vec![brain_plain],
                    pinned: false,
                    stats: None,
                },
            ],
            load_notice: None,
            config_path: "~/.rimz/config.toml".to_owned(),
        };
        picker_test_state(None, history)
            .launch_setup()
            .cloned()
            .expect("ready setup")
    };

    let opener_card = Candidate {
        id: "c3".to_owned(),
        pane: Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3")),
        target: "@a-one#engine-dedup".to_owned(),
        agent: true,
        compact: true,
        label: "@a-one".to_owned(),
        name: String::new(),
        role: None,
        kind: "claude".to_owned(),
        status: "running".to_owned(),
        description: String::new(),
        row_description: String::new(),
        worktree: "engine-dedup".to_owned(),
        branch: "engine-dedup".to_owned(),
        pr: None,
        group_key: "channel:engine-dedup".to_owned(),
        checkout: Some(PathBuf::from("/workspace/worktrees/engine-dedup")),
        place: CardPlace::Worktree {
            name: "engine-dedup".to_owned(),
            path: PathBuf::from("/workspace/worktrees/engine-dedup"),
        },
        cohort: None,
        team: None,
        status_head: status_head_from_str(true, "running"),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(0),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        unloaded: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: true,
    };

    let recorded_plain: Vec<String> = ["agents", "launch", "brainstormer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let replay_plain = prepare_repeat(&recorded_plain, Path::new("/workspace/main"), None)
        .expect("valid root repeat");
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3"));
    let mut state = PaletteState::new(Mode::New, opener.clone(), "room");
    assert_eq!(state.current_checkout(), None);
    state.set_repeat_query(replay_plain.query.clone(), replay_plain.args.clone());
    state.begin_launch(replay_plain.summary.clone());
    state.set_launch_state(LaunchDataState::Loading { slow: false });
    state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
    state.refresh(vec![opener_card.clone()], true);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: launch failed".to_owned(),
    ));

    assert_eq!(
        state.selected_action().map(|a| a.args),
        Some(replay_plain.args),
        "late opener card must not inject -w engine-dedup into repeat retry"
    );
    assert_eq!(
        state.footer_command(),
        ("$ rimz agents launch brainstormer".to_owned(), true)
    );
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    let where_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let where_text: String = where_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(where_text, "main  root checkout");
    assert_eq!(where_row.mark.as_deref(), Some("← engine-dedup"));
    assert_eq!(draft.launch_summary.place, "main");

    let recorded_yolo: Vec<String> = ["agents", "launch", "brainstormer", "--yolo"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let replay_yolo = prepare_repeat(&recorded_yolo, Path::new("/workspace/main"), None)
        .expect("valid yolo repeat");
    let mut before_loader = PaletteState::new(Mode::New, opener, "room");
    before_loader.set_repeat_query(replay_yolo.query.clone(), replay_yolo.args.clone());
    before_loader.begin_launch(replay_yolo.summary.clone());
    before_loader.refresh(vec![opener_card], true);
    before_loader.set_launch_state(LaunchDataState::Loading { slow: false });
    before_loader.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
    before_loader.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: launch failed".to_owned(),
    ));

    assert_eq!(
        before_loader.selected_action().map(|a| a.args),
        Some(replay_yolo.args),
        "late opener card arriving before loader must not inject -w engine-dedup into retry"
    );
    assert_eq!(
        before_loader.footer_command(),
        ("$ rimz agents launch brainstormer --yolo".to_owned(), true)
    );
    let entries_b = before_loader.entries();
    let draft_b = before_loader
        .resolve_new_draft(&entries_b)
        .expect("ready draft");
    let where_b = draft_b
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let where_b_text: String = where_b.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(where_b_text, "main  root checkout");
    assert_eq!(where_b.mark.as_deref(), Some("← engine-dedup"));
}

#[test]
fn repeat_pin_drops_on_query_edit_and_row_move_returning_to_normal_resolution() {
    use rimz::config::{CombinationFields, CombinationKey};

    let make_setup = || {
        let brain_neon = CombinationKey::new(CombinationFields {
            profile: "brainstormer".to_owned(),
            model: Some("neon".to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        let brain_plain = CombinationKey::for_profile("brainstormer").unwrap();
        let history = FoldedHistory {
            pins: Vec::new(),
            recents: vec![
                RecentRow {
                    key: brain_neon.clone(),
                    member_keys: vec![brain_neon],
                    pinned: false,
                    stats: None,
                },
                RecentRow {
                    key: brain_plain.clone(),
                    member_keys: vec![brain_plain],
                    pinned: false,
                    stats: None,
                },
            ],
            load_notice: None,
            config_path: "~/.rimz/config.toml".to_owned(),
        };
        picker_test_state(None, history)
            .launch_setup()
            .cloned()
            .expect("ready setup")
    };

    let make_late_tree_repeat = || {
        let recorded: Vec<String> = ["agents", "launch", "brainstormer"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let replay = prepare_repeat(&recorded, Path::new("/workspace/main"), None)
            .expect("valid root repeat");
        let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3"));
        let mut state = PaletteState::new(Mode::New, opener, "room");
        state.set_repeat_query(replay.query, replay.args);
        state.begin_launch(replay.summary);
        state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
        state.refresh(
            vec![Candidate {
                id: "c3".to_owned(),
                pane: Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3")),
                target: "@a-one#engine-dedup".to_owned(),
                agent: true,
                compact: true,
                label: "@a-one".to_owned(),
                name: String::new(),
                role: None,
                kind: "claude".to_owned(),
                status: "running".to_owned(),
                description: String::new(),
                row_description: String::new(),
                worktree: "engine-dedup".to_owned(),
                branch: "engine-dedup".to_owned(),
                pr: None,
                group_key: "channel:engine-dedup".to_owned(),
                checkout: Some(PathBuf::from("/workspace/worktrees/engine-dedup")),
                place: CardPlace::Worktree {
                    name: "engine-dedup".to_owned(),
                    path: PathBuf::from("/workspace/worktrees/engine-dedup"),
                },
                cohort: None,
                team: None,
                status_head: status_head_from_str(true, "running"),
                age_clock: RowAgeClock::None,
                unread: false,
                inbox_key: rest_inbox_key(0),
                ask_kind: None,
                ask_detail: None,
                extra_asks: 0,
                error_or_pause_reason: None,
                unloaded: false,
                model_display: None,
                effort: None,
                fast: false,
                last_activity: None,
                registered_at: None,
                context_percent: None,
                resumable: true,
            }],
            true,
        );
        state.finish_launch(LaunchChildOutcome::from_exit(
            Some(1),
            "error: launch failed".to_owned(),
        ));
        state
    };

    let mut edited = make_late_tree_repeat();
    edited.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    edited.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    edited.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(
        edited.selected_action().map(|a| a.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
        ]),
        "cancelling picker without editing must keep repeat pin"
    );

    let mut confirmed = make_late_tree_repeat();
    let query_before = confirmed.query.clone();
    confirmed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    confirmed.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(confirmed.query, query_before);
    assert_eq!(
        confirmed.selected_action().map(|a| a.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
        ]),
        "confirming a picker choice that leaves the query unchanged must keep repeat pin"
    );

    edited.handle_key(KeyCode::Char('/'), KeyModifiers::NONE, 10);
    press_text(&mut edited, " --bg");
    assert_eq!(
        edited.selected_action().map(|a| a.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
            "-w".to_owned(),
            "engine-dedup".to_owned(),
            "--bg".to_owned(),
        ]),
        "editing the query must return draft resolution to opener checkout"
    );
    let edited_entries = edited.entries();
    let edited_draft = edited
        .resolve_new_draft(&edited_entries)
        .expect("ready draft");
    let edited_where = edited_draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let edited_where_text: String = edited_where
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(edited_where_text, "engine-dedup  current checkout");

    let mut moved = make_late_tree_repeat();
    moved.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        moved.selected_action().map(|a| a.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
            "--model".to_owned(),
            "neon".to_owned(),
            "-w".to_owned(),
            "engine-dedup".to_owned(),
        ]),
        "moving selection must return draft resolution to opener checkout"
    );
    moved.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        moved.selected_action().map(|a| a.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
            "-w".to_owned(),
            "engine-dedup".to_owned(),
        ]),
        "moving back after dropping repeat pin must stay on normal opener resolution"
    );
}

#[test]
fn clearing_new_worktree_seed_during_loading_is_not_undone_when_data_lands() {
    let mut state = PaletteState::new(Mode::New, None, "room");
    state.seed_new_worktree();
    assert_eq!(state.query, "+ -w --from-trunk");

    state.set_launch_state(LaunchDataState::Loading { slow: false });
    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    assert_eq!(state.query, "+");

    let setup = picker_test_state(None, FoldedHistory::default())
        .launch_setup()
        .cloned()
        .expect("ready setup");
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));

    assert_eq!(
        state.query, "+",
        "loader landing must not re-seed -w --from-trunk after Ctrl-u cleared it"
    );
}

#[test]
fn mode_and_fast_pickers_omit_profile_default_on_recent_with_slot() {
    use rimz::agents::definition::PermissionMode;
    use rimz::config::{CombinationFields, CombinationKey};

    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let combo = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        fast: Some(true),
        mode: Some(PermissionMode::Yolo),
        ..CombinationFields::default()
    })
    .unwrap();
    let history = FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: combo.clone(),
            member_keys: vec![combo],
            pinned: false,
            stats: None,
        }],
        load_notice: None,
        config_path: "~/.rimz/config.toml".to_owned(),
    };

    let mut state = picker_test_state(opener.clone(), history);
    press_text(&mut state, "brain");
    for _ in 0..5 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    let mode_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        !mode_buf.contains("profile default"),
        "mode picker on recent with mode must omit no-op `profile default`:\n{mode_buf}"
    );
    assert!(mode_buf.contains("yolo"), "{mode_buf}");

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let fast_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        !fast_buf.contains("profile default"),
        "fast picker on recent with fast must omit no-op `profile default`:\n{fast_buf}"
    );
    assert!(fast_buf.contains("--fast"), "{fast_buf}");

    let mut plain = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut plain, "brain");
    for _ in 0..5 {
        plain.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    let plain_mode =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut plain, 100, 30, true));
    assert!(plain_mode.contains("profile default"), "{plain_mode}");
    plain.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let plain_fast =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut plain, 100, 30, true));
    assert!(plain_fast.contains("profile default"), "{plain_fast}");
}

#[test]
fn dashed_worktree_name_matches_existing_tree_across_form_and_picker() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener.clone(), FoldedHistory::default());
    let mut setup = state.launch_setup().cloned().expect("ready setup");
    setup.trees.as_mut().unwrap().push(Tree {
        name: "feat-engine-dedup".to_owned(),
        path: PathBuf::from("/workspace/worktrees/feat-engine-dedup"),
        branch: "feat/engine-dedup".to_owned(),
    });
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));

    press_text(&mut state, "brain -w feat/engine-dedup");
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    let where_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let where_text: String = where_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert!(
        where_text.contains("worktree") && !where_text.contains("new"),
        "expected existing worktree, got {where_text:?}"
    );
    assert!(
        !draft.strip.contains(", new"),
        "strip must not mark existing dashed tree as new: {}",
        draft.strip
    );
    assert_eq!(draft.launch_summary.place, "feat/engine-dedup");

    for _ in 0..3 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        rendered.contains("✓ feat-engine-dedup"),
        "where picker must check the matched dashed worktree:\n{rendered}"
    );
}

#[test]
fn effort_pick_writes_flag_until_preview_baseline_is_known() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let mut pending = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut pending, "brain --model neon");
    pending.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    pending.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let pending_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut pending, 100, 30, true));
    assert!(
        !pending_buf.contains("high      default"),
        "pending preview must not tag guessed catalog default:\n{pending_buf}"
    );
    pending.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(pending.query, "+brain --model neon --effort high");

    let mut tab_past = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut tab_past, "brain --model neon");
    tab_past.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    tab_past.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    tab_past.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(tab_past.query, "+brain --model neon");

    let mut failed = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut failed, "brain --model neon");
    let req = failed
        .preview_request_needed()
        .expect("switched model requests preview");
    failed.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::Failed {
            reason: "cache unreadable".to_owned(),
            detail: None,
        },
        resolved_at: std::time::Instant::now(),
    });
    assert_eq!(
        failed.preview_request_needed(),
        None,
        "failed preview must remain cached without requesting retries"
    );
    failed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    failed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    failed.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(failed.query, "+brain --model neon --effort high");

    let mut resolved = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut resolved, "brain --model neon");
    let req = resolved
        .preview_request_needed()
        .expect("switched model requests preview");
    resolved.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("high"),
        )),
        resolved_at: std::time::Instant::now(),
    });
    resolved.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    resolved.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let resolved_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut resolved, 100, 30, true));
    assert!(
        resolved_buf.contains("high      default"),
        "resolved preview must tag confirmed baseline default:\n{resolved_buf}"
    );
    resolved.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(resolved.query, "+brain --model neon");
}

#[test]
fn switched_model_keeps_effort_default_baseline_under_explicit_effort() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let mut cached = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut cached, "brain --model neon");
    let req = cached
        .preview_request_needed()
        .expect("switched model requests preview");
    assert_eq!(req.query, "rimz agents launch brainstormer --model neon");
    cached.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("high"),
        )),
        resolved_at: std::time::Instant::now(),
    });

    cached.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    cached.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut cached, "low");
    cached.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(cached.query, "+brain --model neon --effort low");

    cached.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    cached.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let resolving_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut cached, 100, 30, true));
    assert!(
        resolving_buf.contains("high      default"),
        "effort picker must keep default tag while explicit --effort preview resolves:\n{resolving_buf}"
    );
    cached.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    cached.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    let req_low = cached
        .preview_request_needed()
        .expect("explicit --effort requests preview for full resolution");
    assert_eq!(
        req_low.query,
        "rimz agents launch brainstormer --model neon --effort low"
    );
    let mut low_preview =
        fixtures::minimal_resolution_preview("antigravity", Some("neon"), Some("low"));
    low_preview.effort_baseline = Some("high".to_owned());
    cached.apply_preview_result(super::new_draft::PreviewResult {
        key: req_low.key,
        seat: None,
        outcome: PreviewOutcome::resolved(low_preview),
        resolved_at: std::time::Instant::now(),
    });
    assert_eq!(cached.preview_request_needed(), None);

    cached.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    cached.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let cached_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut cached, 100, 30, true));
    assert!(
        cached_buf.contains("high      default"),
        "effort picker must keep default tag when --effort is explicit:\n{cached_buf}"
    );
    press_text(&mut cached, "high");
    cached.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(cached.query, "+brain --model neon");

    let mut typed = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut typed, "brain --model neon --effort low");
    let typed_req = typed
        .preview_request_needed()
        .expect("explicit --effort on a switched model must request preview");
    assert_eq!(
        typed_req.query,
        "rimz agents launch brainstormer --model neon --effort low"
    );
    let mut typed_preview =
        fixtures::minimal_resolution_preview("antigravity", Some("neon"), Some("low"));
    typed_preview.effort_baseline = Some("high".to_owned());
    typed.apply_preview_result(super::new_draft::PreviewResult {
        key: typed_req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(typed_preview),
        resolved_at: std::time::Instant::now(),
    });
    assert_eq!(typed.preview_request_needed(), None);

    typed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    typed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let typed_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut typed, 100, 30, true));
    assert!(
        typed_buf.contains("high      default"),
        "effort picker must tag settled baseline after hand-typed --effort:\n{typed_buf}"
    );
    press_text(&mut typed, "high");
    typed.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(typed.query, "+brain --model neon");

    let mut own = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut own, "brain --effort low");
    own.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    own.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let own_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut own, 100, 30, true));
    assert!(
        own_buf.contains("high      default"),
        "own-model profile must keep profile effort default tag:\n{own_buf}"
    );
}

#[test]
fn empty_profile_effort_requests_preview_on_own_model() {
    use rimz::config::tiers::ModelTier;

    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener, FoldedHistory::default());
    let mut setup = state.launch_setup().cloned().expect("ready setup");
    setup.profiles.push(Profile {
        name: "tier-senior".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: Some(ModelTier::Senior),
        effort: String::new(),
        fast: false,
        description: "Senior tier profile.".to_owned(),
    });
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));

    press_text(&mut state, "tier-senior");
    let req = state
        .preview_request_needed()
        .expect("empty profile effort must request preview");
    assert_eq!(req.query, "rimz agents launch tier-senior");

    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("medium"),
        )),
        resolved_at: std::time::Instant::now(),
    });
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    let effort_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Effort))
        .expect("effort row");
    let effort_text: String = effort_row
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(effort_text, "medium");
    assert_eq!(
        effort_row.mark, None,
        "resolved own-profile effort is not an override"
    );
}

#[test]
fn score_recent_does_not_match_on_effort() {
    use rimz::config::{CombinationFields, CombinationKey};

    let catalog = fixtures::fixture_catalog();
    let prof = Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer profile.".to_owned(),
    };
    let key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let row = RecentRow {
        key: key.clone(),
        member_keys: vec![key],
        pinned: false,
        stats: None,
    };
    let display = recent_display(&row.key, &prof, &catalog, None);
    assert_eq!(display.effort, "xhigh");
    assert!(
        score_recent("xhigh", &row, &prof, &display, &catalog).is_none(),
        "recent rows must not match on effort"
    );
    assert!(
        score_recent("high", &row, &prof, &display, &catalog).is_none(),
        "recent rows must not match on effort substring"
    );
    assert!(score_recent("neon", &row, &prof, &display, &catalog).is_some());
}

#[test]
fn loop_poll_timeout_uses_spinner_tick_while_launching() {
    let idle = LaunchLoader::new();
    assert_eq!(loop_poll_timeout(&idle, false, false), EVENT_POLL);
    assert_eq!(
        loop_poll_timeout(&idle, true, false),
        crate::cli::spinner::SPINNER_TICK
    );
    assert_eq!(
        loop_poll_timeout(&idle, true, true),
        crate::cli::spinner::SPINNER_TICK
    );
    assert_eq!(loop_poll_timeout(&idle, false, true), LAUNCH_POLL_INTERVAL);
}

#[test]
fn render_returns_needed_preview_request_from_single_frame_resolve() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut state, "brain --model neon");
    let expected = state.preview_requests_needed();
    assert_eq!(expected.len(), 1);
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, true);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut returned = Vec::new();
    terminal
        .draw(|frame| {
            returned = render(frame, &mut state, &theme);
        })
        .unwrap();
    assert_eq!(returned, expected);
}

#[test]
fn blocked_and_pending_footers_on_recent_row_do_not_prepend_recorded_flags() {
    use rimz::config::{CombinationFields, CombinationKey};

    let brain_neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let history = FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: brain_neon.clone(),
            member_keys: vec![brain_neon],
            pinned: false,
            stats: None,
        }],
        load_notice: None,
        config_path: "~/.rimz/config.toml".to_owned(),
    };

    let form_value = |state: &PaletteState, field: FormField| -> String {
        let entries = state.entries();
        let draft = state.resolve_new_draft(&entries).expect("resolved draft");
        let row = draft
            .form
            .rows
            .iter()
            .find(|r| r.field == Some(field))
            .expect("form row");
        row.segments.iter().map(|s| s.text.as_str()).collect()
    };

    let mut err_state = picker_test_state(None, history.clone());
    press_text(&mut err_state, "brain --model opus --bogus");
    let entries = err_state.entries();
    assert!(
        matches!(
            entries[err_state.selected].new_row,
            Some(NewRowRef::Recent(0))
        ),
        "recent row must be selected: {:?}",
        entries[err_state.selected].label
    );
    let (err_cmd, err_enabled) = err_state.footer_command();
    assert!(!err_enabled);
    assert_eq!(
        err_cmd,
        "$ rimz agents launch brainstormer --model opus --bogus"
    );
    assert!(
        footer_row(&mut err_state, 100, 30).contains("fix the flag to launch"),
        "{}",
        footer_row(&mut err_state, 100, 30)
    );
    assert_eq!(form_value(&err_state, FormField::Model), "opus");
    assert_eq!(
        form_value(&err_state, FormField::Where),
        "main  current checkout"
    );

    for (typed, expected_cmd, expected_model) in [
        (
            "brain --mod",
            "$ rimz agents launch brainstormer --mod",
            "neon  → antigravity",
        ),
        (
            "brain --model opus --mod",
            "$ rimz agents launch brainstormer --model opus --mod",
            "opus",
        ),
        (
            "brain --model",
            "$ rimz agents launch brainstormer --model",
            "neon  → antigravity",
        ),
    ] {
        let mut pend_state = picker_test_state(None, history.clone());
        press_text(&mut pend_state, typed);
        let (cmd, enabled) = pend_state.footer_command();
        assert!(!enabled, "{typed}");
        assert_eq!(cmd, expected_cmd, "{typed}");
        assert_eq!(pend_state.active_notice(), None, "{typed}");
        assert_eq!(
            form_value(&pend_state, FormField::Model),
            expected_model,
            "{typed}"
        );
    }

    let mut refused_state = picker_test_state(None, history.clone());
    press_text(&mut refused_state, "brain --model opus -p 'hi'");
    let (refused_cmd, refused_enabled) = refused_state.footer_command();
    assert!(!refused_enabled);
    assert_eq!(
        refused_cmd,
        "$ rimz agents launch brainstormer --model opus -p 'hi'"
    );
    assert_eq!(form_value(&refused_state, FormField::Model), "opus");

    let mut wt_opener = picker_test_state(Some(pane(9)), history.clone());
    press_text(&mut wt_opener, "brain -w account-facts --bogus");
    let (wt_cmd, wt_enabled) = wt_opener.footer_command();
    assert!(!wt_enabled);
    assert_eq!(
        wt_cmd,
        "$ rimz agents launch brainstormer -w account-facts --bogus"
    );

    let mut pane_plain = picker_test_state(None, history.clone());
    press_text(&mut pane_plain, "brain --new-pane");
    let (pane_plain_cmd, pane_plain_enabled) = pane_plain.footer_command();
    assert!(!pane_plain_enabled);
    assert_eq!(
        pane_plain_cmd,
        "$ rimz agents launch brainstormer --model neon --new-pane"
    );
    assert_eq!(
        form_value(&pane_plain, FormField::Model),
        "neon  → antigravity"
    );
    assert_eq!(form_value(&pane_plain, FormField::Open), "new pane");

    let mut pane_override = picker_test_state(None, history);
    press_text(&mut pane_override, "brain --model opus --new-pane");
    let (pane_over_cmd, pane_over_enabled) = pane_override.footer_command();
    assert!(!pane_over_enabled);
    assert_eq!(
        pane_over_cmd,
        "$ rimz agents launch brainstormer --model opus --new-pane"
    );
    assert_eq!(form_value(&pane_override, FormField::Model), "opus");
    assert_eq!(form_value(&pane_override, FormField::Open), "new pane");
}

#[test]
fn launch_result_blocks_keep_errors_first_and_mark_bottom_cut_when_overflowing() {
    use ratatui::style::Color;
    use rimz::theme::Palette;

    let config = ThemeConfig::default();
    let palette = Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let muted = crate::cli::render::tui_color(palette.muted);

    let detail_lines = |buf: &ratatui::buffer::Buffer| -> Vec<(u16, u16, String)> {
        let sep_x = (0..buf.area.width)
            .find(|&x| buf[(x, 3)].symbol() == "│")
            .expect("large frame has vertical separator");
        let start_x = sep_x + 2;
        (3..buf.area.height - 2)
            .map(|y| {
                let text: String = (start_x..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect();
                (y, start_x, text.trim_end().to_owned())
            })
            .collect()
    };

    let mut long_fail_stderr = String::new();
    for idx in 1..=16 {
        long_fail_stderr.push_str(&format!(
            "rimz: warning: leading trust notice line {idx:02} for /workspace/main\n"
        ));
    }
    long_fail_stderr.push_str(
        "error: agent name `worker` is already in use\n  pick another name with `-n <name>`\n",
    );

    let mut failed = launch_state(setup(), Some("/project"));
    let summary = failed.current_launch_summary().unwrap();
    failed.begin_launch(summary);
    failed.finish_launch(LaunchChildOutcome::from_exit(Some(1), long_fail_stderr));

    for no_color in [false, true] {
        let buf = fixtures::render_state_buffer(&mut failed, 100, 30, no_color);
        let lines = detail_lines(&buf);
        let hdr_pos = lines
            .iter()
            .position(|(_, _, text)| text == "LAUNCH FAILED · exit 1")
            .expect("LAUNCH FAILED header");
        let first_line = &lines[hdr_pos + 1].2;
        assert!(
            first_line.starts_with("error: agent name `worker`"),
            "LAUNCH FAILED block must list error lines first: {lines:?}"
        );
        let (cut_y, start_x, ref cut_text) = *lines
            .iter()
            .rev()
            .find(|(_, _, text)| !text.is_empty())
            .expect("last non-empty line in LAUNCH FAILED block");
        assert!(
            cut_text.ends_with('…'),
            "overflowing LAUNCH FAILED block must cut at the end with `…`: {lines:?}"
        );
        let ell_x = start_x + (cut_text.chars().count().saturating_sub(1)) as u16;
        let expected_fg = if no_color { Color::Reset } else { muted };
        assert_eq!(buf[(ell_x, cut_y)].fg, expected_fg);

        let block: String = lines[hdr_pos + 1..]
            .iter()
            .map(|(_, _, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            block.contains("agent name `worker` is already in use")
                && block.contains("pick another name")
                && block.contains("notice line 01"),
            "LAUNCH FAILED block must show error first followed by leading warnings:\n{block}"
        );
        assert!(
            !block.contains("notice line 16"),
            "trailing warning tail must be elided:\n{block}"
        );
    }

    let small_failed =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut failed, 60, 16, true));
    assert!(!small_failed.contains('│'), "{small_failed}");
    assert!(
        small_failed.contains("✗ launch failed: agent name `worker`"),
        "60x16 notice must still show the real error:\n{small_failed}"
    );

    let tight_buf = fixtures::render_state_buffer(&mut failed, 80, 19, true);
    let tight_lines = detail_lines(&tight_buf);
    let tight_hdr = tight_lines
        .iter()
        .position(|(_, _, text)| text == "LAUNCH FAILED · exit 1")
        .expect("1-line LAUNCH FAILED header");
    let tight_line = &tight_lines[tight_hdr + 1].2;
    assert!(
        tight_line.starts_with("error: agent name") && tight_line.ends_with('…'),
        "1-line LAUNCH FAILED block must keep error head and end-cut marker: {tight_line:?}"
    );

    let mut short_fail = launch_state(setup(), Some("/project"));
    let summary = short_fail.current_launch_summary().unwrap();
    short_fail.begin_launch(summary);
    short_fail.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: opening agent tab\n".to_owned(),
    ));
    let short_buf = fixtures::render_state_buffer(&mut short_fail, 100, 30, true);
    let short_lines = detail_lines(&short_buf);
    let short_hdr = short_lines
        .iter()
        .position(|(_, _, text)| text == "LAUNCH FAILED · exit 1")
        .expect("short LAUNCH FAILED header");
    assert_eq!(short_lines[short_hdr + 1].2, "error: opening agent tab");
}

#[test]
fn root_lane_cards_and_reserved_root_name_follow_trunk_rename() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let root_path = PathBuf::from("/workspace/project");
    let tree = |name: &str| Tree {
        name: name.to_owned(),
        path: PathBuf::from(format!("/workspace/worktrees/{name}")),
        branch: name.to_owned(),
    };
    let make_card =
        |id: &str, pane_num: usize, worktree: &str, checkout: Option<PathBuf>| Candidate {
            id: id.to_owned(),
            pane: Some(PaneId::from_parts(
                rimz::MuxName::Tmux,
                format!("%{pane_num}"),
            )),
            target: format!("@agent-{pane_num}#{worktree}"),
            agent: true,
            compact: true,
            label: format!("@agent-{pane_num}"),
            name: String::new(),
            role: None,
            kind: "claude".to_owned(),
            status: "running".to_owned(),
            description: String::new(),
            row_description: String::new(),
            worktree: worktree.to_owned(),
            branch: if worktree == rimz::ids::LaneName::TRUNK {
                "main".to_owned()
            } else {
                worktree.to_owned()
            },
            pr: None,
            group_key: if worktree == rimz::ids::LaneName::TRUNK {
                root_path.display().to_string()
            } else {
                format!("channel:{worktree}")
            },
            checkout: checkout.clone(),
            place: match checkout {
                None => CardPlace::Unknown,
                Some(path) if worktree == rimz::ids::LaneName::TRUNK => CardPlace::RoomCheckout {
                    name: "main".to_owned(),
                    path,
                },
                Some(path) => CardPlace::Worktree {
                    name: worktree.to_owned(),
                    path,
                },
            },
            cohort: None,
            team: None,
            status_head: status_head_from_str(true, "running"),
            age_clock: RowAgeClock::None,
            unread: false,
            inbox_key: rest_inbox_key(pane_num),
            ask_kind: None,
            ask_detail: None,
            extra_asks: 0,
            error_or_pause_reason: None,
            unloaded: false,
            model_display: None,
            effort: None,
            fast: false,
            last_activity: None,
            registered_at: None,
            context_percent: None,
            resumable: true,
        };

    let mut with_named_trees = setup();
    with_named_trees.root = root_path.clone();
    with_named_trees.trees = Some(vec![tree("main"), tree("root")]);
    assert_eq!(
        opener_place(&with_named_trees, Some(&root_path)),
        PlaceOption {
            place: Place::Root,
            label: "project".to_owned(),
            branch: String::new(),
        }
    );
    assert_eq!(
        opener_place(&with_named_trees, None),
        PlaceOption {
            place: Place::Root,
            label: "project".to_owned(),
            branch: String::new(),
        }
    );

    let mut state = PaletteState::new(Mode::New, opener.clone(), "room")
        .with_launch_state(LaunchDataState::Ready(Box::new(with_named_trees.clone())));
    state.refresh(
        vec![
            make_card("r1", 2, rimz::ids::LaneName::TRUNK, Some(root_path.clone())),
            make_card("r2", 3, rimz::ids::LaneName::TRUNK, None),
            make_card("m1", 4, "main", None),
        ],
        true,
    );
    type_text(&mut state, "coder");

    let form = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        form.contains("project  current checkout"),
        "form must keep root checkout directory name:\n{form}"
    );
    let strip = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        strip.contains("project"),
        "narrow strip must keep root checkout directory name:\n{strip}"
    );

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let where_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        where_buf.contains("project") && where_buf.contains("current checkout · root"),
        "where picker opener must keep directory name `project`:\n{where_buf}"
    );
    let agents_here_pos = where_buf.find("AGENTS HERE").expect("AGENTS HERE header");
    let other_pos = where_buf
        .find("OTHER WORKTREES")
        .expect("OTHER WORKTREES header");
    let main_row = where_buf.find("main").expect("main worktree row");
    let root_tree_row = where_buf[other_pos..].find("root");
    assert!(
        main_row > agents_here_pos && main_row < other_pos,
        "worktree `main` must sit in AGENTS HERE with 1 agent:\n{where_buf}"
    );
    assert!(
        where_buf[agents_here_pos..other_pos].contains("1 agent"),
        "root card must not inflate `main` tree count:\n{where_buf}"
    );
    assert!(
        root_tree_row.is_some(),
        "checkout-less root card must not count toward `root` worktree:\n{where_buf}"
    );

    with_named_trees.trees = Some(vec![tree("engine-dedup")]);
    let mut fresh = PaletteState::new(Mode::New, opener, "room")
        .with_launch_state(LaunchDataState::Ready(Box::new(with_named_trees)));
    fresh.refresh(
        vec![make_card("r1", 2, rimz::ids::LaneName::TRUNK, None)],
        true,
    );
    type_text(&mut fresh, "coder");
    fresh.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    fresh.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    fresh.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);

    press_text(&mut fresh, "root");
    let expected_err = rimz::worktree::admit_fresh_name(rimz::ids::LaneName::TRUNK)
        .unwrap_err()
        .to_string();
    assert_eq!(
        fresh.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: expected_err,
        })
    );
    assert!(!fresh.footer_command().1, "`root` in where mutes footer");
    assert!(footer_row(&mut fresh, 100, 30).contains("fix the name"));
    assert_eq!(
        fresh.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(input_row(&mut fresh, 100, 30).contains("› where:"));

    fresh.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    press_text(&mut fresh, "main");
    assert!(
        fresh.active_notice().is_none(),
        "`main` is an ordinary worktree name: {:?}",
        fresh.active_notice()
    );
    let main_picker =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut fresh, 100, 30, true));
    assert!(
        main_picker.contains("+ new worktree main"),
        "typing `main` must offer `+ new worktree main`:\n{main_picker}"
    );
    assert_eq!(
        fresh.footer_command(),
        (
            "$ rimz agents launch coder -w main --from-trunk".to_owned(),
            true
        )
    );
}

#[test]
fn exact_profile_filter_ranks_above_fuzzy_recent_and_renders_in_order() {
    use rimz::config::{CombinationFields, CombinationKey};
    use rimz::launch_history::{CombinationStats, OriginCounts};

    let now = fixtures::fixture_now();
    let stats = |count: u64| CombinationStats {
        count,
        by_origin: OriginCounts {
            palette: count,
            shell: 0,
        },
        first_used: now,
        last_used: now,
        current_score: count as f64,
    };
    let slim_key = CombinationKey::new(CombinationFields {
        profile: "coder-slim".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let make_setup = |history: FoldedHistory| LaunchSetup {
        profiles: vec![
            Profile {
                name: "coder".to_owned(),
                kind: "claude".to_owned(),
                brand_kind: Some("claude".to_owned()),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                fast: false,
                description: "Coder profile.".to_owned(),
            },
            Profile {
                name: "coder-slim".to_owned(),
                kind: "claude".to_owned(),
                brand_kind: Some("claude".to_owned()),
                model: "sonnet".to_owned(),
                tier: None,
                effort: "medium".to_owned(),
                fast: false,
                description: "Slim coder profile.".to_owned(),
            },
        ],
        teams: Vec::new(),
        root: PathBuf::from("/workspace/main"),
        trees: Some(Vec::new()),
        catalog: fixtures::fixture_catalog(),
        history,
        resolved_efforts: std::collections::HashMap::new(),
        prompt_history_enabled: true,
        prompt_history: Vec::new(),
        prompt_history_notice: None,
        editor_name: "nvim".to_owned(),
        use_zellij_editor_chord: false,
        now: Some(now),
    };

    let history = FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: slim_key.clone(),
            member_keys: vec![slim_key.clone()],
            pinned: false,
            stats: Some(stats(3)),
        }],
        config_path: "~/.config/rimz/config.toml".to_owned(),
        load_notice: None,
    };

    let mut state = launch_state(make_setup(history), Some("/workspace/main"));
    press_text(&mut state, "coder");

    let entries = state.entries();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].id, "profile:coder");
    assert_eq!(
        state.selected_action().map(|action| action.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "coder".to_owned(),
        ])
    );

    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let coder_row = rendered
        .lines()
        .position(|line| line.contains("▶  coder "))
        .expect("exact coder profile row must be selected");
    let slim_recent_row = rendered
        .lines()
        .position(|line| line.contains("coder-slim · opus"))
        .expect("fuzzy coder-slim recent row must appear");
    let slim_profile_row = rendered
        .lines()
        .position(|line| line.contains("   coder-slim      claude"))
        .expect("fuzzy coder-slim profile row must appear");
    assert!(
        coder_row < slim_recent_row && slim_recent_row < slim_profile_row,
        "exact profile must render above fuzzy recent and fuzzy profile:\n{rendered}"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.selected_action().map(|action| action.args),
        Some(vec![
            "agents".to_owned(),
            "launch".to_owned(),
            "coder-slim".to_owned(),
            "--model".to_owned(),
            "opus".to_owned(),
            "--effort".to_owned(),
            "high".to_owned(),
        ])
    );

    let coder_pin = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let coder_recent = CombinationKey::new(CombinationFields {
        profile: "coder".to_owned(),
        model: Some("sonnet".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let both_history = FoldedHistory {
        pins: vec![RecentRow {
            key: coder_pin.clone(),
            member_keys: vec![coder_pin],
            pinned: true,
            stats: None,
        }],
        recents: vec![
            RecentRow {
                key: slim_key.clone(),
                member_keys: vec![slim_key.clone()],
                pinned: false,
                stats: Some(stats(9)),
            },
            RecentRow {
                key: coder_recent.clone(),
                member_keys: vec![coder_recent],
                pinned: false,
                stats: Some(stats(2)),
            },
        ],
        config_path: "~/.config/rimz/config.toml".to_owned(),
        load_notice: None,
    };

    let mut both = launch_state(make_setup(both_history), Some("/workspace/main"));
    press_text(&mut both, "coder");
    let both_labels: Vec<String> = both.entries().into_iter().map(|e| e.label).collect();
    assert_eq!(both_labels.len(), 5);
    assert!(
        both_labels[0].starts_with("coder · neon"),
        "{both_labels:?}"
    );
    assert!(
        both_labels[1].starts_with("coder · sonnet"),
        "{both_labels:?}"
    );
    assert_eq!(both_labels[2], "coder");
    assert!(
        both_labels[3].starts_with("coder-slim · opus"),
        "{both_labels:?}"
    );
    assert_eq!(both_labels[4], "coder-slim");

    let mut fuzzy = launch_state(
        make_setup(FoldedHistory {
            pins: Vec::new(),
            recents: vec![RecentRow {
                key: slim_key.clone(),
                member_keys: vec![slim_key],
                pinned: false,
                stats: Some(stats(3)),
            }],
            config_path: "~/.config/rimz/config.toml".to_owned(),
            load_notice: None,
        }),
        Some("/workspace/main"),
    );
    press_text(&mut fuzzy, "cod");
    assert!(
        fuzzy.entries()[0].label.starts_with("coder-slim · opus"),
        "non-exact filter must keep recent first: {:?}",
        fuzzy.entries().iter().map(|e| &e.label).collect::<Vec<_>>()
    );
}

#[test]
fn untouched_text_field_preserves_query_in_pending_error_and_ready_states() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let pending_query = "+brain --prompt 'fix the footer' --mod";
    let mut pending = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut pending, "brain --prompt 'fix the footer' --mod");
    assert_eq!(pending.query, pending_query);
    pending.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert!(
        pending
            .footer_command()
            .0
            .contains("--prompt 'fix the footer'"),
        "opening prompt on pending query must keep prompt in preview: {}",
        pending.footer_command().0
    );
    pending.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(pending.query, pending_query);

    pending.handle_key(KeyCode::Char('/'), KeyModifiers::NONE, 10);
    pending.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    pending.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(pending.query, pending_query);
    pending.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    pending.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(pending.query, pending_query);
    pending.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(pending.query, pending_query);

    pending.handle_key(KeyCode::Char('/'), KeyModifiers::NONE, 10);
    pending.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut pending, "!");
    pending.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(
        pending.query.contains("--prompt 'fix the footer!'"),
        "editing seeded prompt on pending query must write updated flag: {}",
        pending.query
    );

    let error_query = "+brain -n lead --bogus";
    let mut err_state = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut err_state, "brain -n lead --bogus");
    assert_eq!(err_state.query, error_query);
    err_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    err_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    err_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(err_state.query, error_query);
    err_state.handle_key(KeyCode::Char('/'), KeyModifiers::NONE, 10);
    err_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    err_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    err_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(err_state.query, error_query);

    let ready_query = "+brain 'keep exact prompt'";
    let mut ready = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut ready, "brain 'keep exact prompt'");
    assert_eq!(ready.query, ready_query);
    ready.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    ready.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(ready.query, ready_query);

    let mut clear_name = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut clear_name, "brain -n lead");
    clear_name.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    clear_name.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    clear_name.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    clear_name.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(clear_name.query, "+brain");
}

#[test]
fn picker_and_field_commit_keeps_cursor_where_it_was() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let mut state = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut state, "brain");
    assert_eq!(state.cursor, 6);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "neon");
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+brain --model neon");
    assert_eq!(
        state.cursor, 6,
        "cursor must stay before appended flags after a picker commit"
    );
    state.handle_key(KeyCode::Char('s'), KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+brains --model neon");

    let mut named = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut named, "brain");
    assert_eq!(named.cursor, 6);
    named.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    named.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut named, "lead");
    named.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(named.query, "+brain -n lead");
    assert_eq!(
        named.cursor, 6,
        "cursor must stay before appended flags after a text-field commit"
    );

    let mut shrunk = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut shrunk, "brain --model neon");
    assert_eq!(shrunk.cursor, shrunk.query.len());
    shrunk.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut shrunk, "opus");
    shrunk.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(shrunk.query, "+brain");
    assert_eq!(shrunk.cursor, shrunk.query.len());
}

#[test]
fn pin_key_preserves_harness_variant_name_and_relaunches_it() {
    const CASE_ENV: &str = "RIMZ_PALETTE_PIN_HARNESS_VARIANT_CASE";
    let test_name =
        std::any::type_name_of_val(&pin_key_preserves_harness_variant_name_and_relaunches_it)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut state, "brain --harness opencode-mini --model opus");

    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    let action = draft.action.as_ref().expect("launch action");
    assert!(
        action
            .args
            .windows(2)
            .any(|pair| pair == ["--harness", "opencode-mini"]),
        "argv must carry variant harness name: {:?}",
        action.args
    );
    let pin_key = draft.pin_key.expect("pin key for harness variant");
    assert_eq!(
        pin_key.harness(),
        Some("opencode-mini"),
        "pin key must store harness name, not harness kind"
    );

    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    let notice = state.active_notice().expect("pin notice");
    assert_eq!(notice.tone, NoticeTone::Muted);
    assert!(
        notice.text.starts_with("pinned ") && notice.text.contains("via opencode-mini"),
        "unexpected pin notice: {:?}",
        notice.text
    );
    let in_memory_pins = &state.launch_setup().expect("setup").history.pins;
    assert_eq!(in_memory_pins.len(), 1);
    assert_eq!(in_memory_pins[0].key.harness(), Some("opencode-mini"));

    let view = rimz::launch_history::view(fixtures::fixture_now(), |name| name == "brainstormer")
        .expect("reload history view");
    let profiles = &state.launch_setup().expect("setup").profiles;
    let history = FoldedHistory::from_view(view, profiles, &fixtures::fixture_catalog());
    assert_eq!(history.pins.len(), 1);
    assert_eq!(history.pins[0].key.harness(), Some("opencode-mini"));

    let mut pinned = picker_test_state(opener, history);
    press_text(&mut pinned, "brain");
    let pinned_entries = pinned.entries();
    assert!(
        pinned_entries[0].label.contains("via opencode-mini"),
        "pinned row label must display variant harness: {}",
        pinned_entries[0].label
    );
    assert_eq!(pinned_entries[0].meta, "opencode");
    let pinned_action = pinned.selected_action().expect("pinned launch action");
    assert!(
        pinned_action
            .args
            .windows(2)
            .any(|pair| pair == ["--harness", "opencode-mini"]),
        "launching pin must run the pinned variant harness: {:?}",
        pinned_action.args
    );
}

#[test]
fn foreign_model_on_keeping_runtime_uses_profile_fast_support() {
    let now = fixtures::fixture_now();
    let setup = LaunchSetup {
        profiles: vec![
            Profile {
                name: "brainstormer".to_owned(),
                kind: "claude".to_owned(),
                brand_kind: Some("claude".to_owned()),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                fast: false,
                description: "Claude profile.".to_owned(),
            },
            Profile {
                name: "oc".to_owned(),
                kind: "opencode".to_owned(),
                brand_kind: Some("opencode".to_owned()),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                fast: false,
                description: "OpenCode profile.".to_owned(),
            },
            Profile {
                name: "pi-runner".to_owned(),
                kind: "pi".to_owned(),
                brand_kind: Some("pi".to_owned()),
                model: String::new(),
                tier: None,
                effort: String::new(),
                fast: false,
                description: "Pi profile.".to_owned(),
            },
        ],
        teams: Vec::new(),
        root: PathBuf::from("/workspace/main"),
        trees: Some(Vec::new()),
        catalog: fixtures::fixture_catalog(),
        history: FoldedHistory::default(),
        resolved_efforts: std::collections::HashMap::new(),
        prompt_history_enabled: true,
        prompt_history: Vec::new(),
        prompt_history_notice: None,
        editor_name: "nvim".to_owned(),
        use_zellij_editor_chord: false,
        now: Some(now),
    };

    let mut oc = launch_state(setup.clone(), Some("/workspace/main"));
    press_text(&mut oc, "oc --model opus");
    let oc_entries = oc.entries();
    let oc_draft = oc.resolve_new_draft(&oc_entries).expect("oc draft");
    assert_eq!(oc_draft.summary.effective_provider, "opencode");
    assert!(
        !oc_draft.summary.supports_fast,
        "opencode keeping foreign model opus must not report fast support"
    );
    let fast_row = oc_draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Fast))
        .expect("fast row");
    let fast_text: String = fast_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(fast_text, "not on opencode");

    for _ in 0..5 {
        oc.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert!(input_row(&mut oc, 100, 30).contains("› mode:"));
    oc.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        input_row(&mut oc, 100, 30).contains("› name:"),
        "tab from mode on opencode must skip fast: {}",
        input_row(&mut oc, 100, 30)
    );

    let mut oc_fast = launch_state(setup.clone(), Some("/workspace/main"));
    press_text(&mut oc_fast, "oc --model opus --fast");
    assert_eq!(
        oc_fast.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "opencode has no fast mode; --fast does nothing".to_owned(),
        })
    );

    let mut pi = launch_state(setup.clone(), Some("/workspace/main"));
    press_text(&mut pi, "pi-runner --model neon");
    let pi_entries = pi.entries();
    let pi_draft = pi.resolve_new_draft(&pi_entries).expect("pi draft");
    assert_eq!(pi_draft.summary.effective_provider, "pi");
    assert!(
        pi_draft.summary.supports_fast,
        "pi keeping foreign model neon must use pi's fast support"
    );

    let mut switched = launch_state(setup, Some("/workspace/main"));
    press_text(&mut switched, "brainstormer --model neon");
    let sw_entries = switched.entries();
    let sw_draft = switched
        .resolve_new_draft(&sw_entries)
        .expect("switched draft");
    assert_eq!(sw_draft.summary.effective_provider, "antigravity");
    assert!(!sw_draft.summary.supports_fast);
}

#[test]
fn recent_entry_ids_are_distinct_for_colliding_display_text() {
    use rimz::config::{CombinationFields, CombinationKey};

    let model_high = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("high".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let effort_high = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        effort: Some("high".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    assert_ne!(model_high, effort_high);
    assert_eq!(model_high.display_text(), effort_high.display_text());
    assert_ne!(
        recent_entry_id(&model_high),
        recent_entry_id(&effort_high),
        "distinct combination keys with equal display_text must have distinct entry ids"
    );

    let model_fast = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("fast".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let flag_fast = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        fast: Some(true),
        ..CombinationFields::default()
    })
    .unwrap();
    assert_ne!(model_fast, flag_fast);
    assert_ne!(recent_entry_id(&model_fast), recent_entry_id(&flag_fast));

    let history = FoldedHistory {
        pins: Vec::new(),
        recents: vec![
            RecentRow {
                key: model_high.clone(),
                member_keys: vec![model_high],
                pinned: false,
                stats: None,
            },
            RecentRow {
                key: effort_high.clone(),
                member_keys: vec![effort_high],
                pinned: false,
                stats: None,
            },
        ],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    };
    let state = picker_test_state(None, history);
    let entries = state.entries();
    assert_ne!(entries[0].id, entries[1].id);
}

#[test]
fn model_override_on_recent_drops_or_preserves_inherited_effort_and_fast() {
    use rimz::config::{CombinationFields, CombinationKey};

    let opus_xhigh = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let opus_fast = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("opus".to_owned()),
        fast: Some(true),
        ..CombinationFields::default()
    })
    .unwrap();

    let make_history = |key: CombinationKey| FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: key.clone(),
            member_keys: vec![key],
            pinned: false,
            stats: None,
        }],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    };

    let mut drop_effort = picker_test_state(None, make_history(opus_xhigh.clone()));
    drop_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut drop_effort, "carbon");
    drop_effort.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let drop_effort_args = drop_effort.selected_action().expect("action").args;
    assert!(
        !drop_effort_args.iter().any(|arg| arg == "--effort"),
        "picking carbon on opus·xhigh recent must drop inherited --effort: {drop_effort_args:?}"
    );
    assert!(
        drop_effort_args
            .windows(2)
            .any(|w| w == ["--model", "carbon"])
    );
    assert_eq!(
        drop_effort.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon does not take xhigh; effort is its default, high".to_owned(),
        })
    );

    let mut drop_fast = picker_test_state(None, make_history(opus_fast.clone()));
    drop_fast.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut drop_fast, "neon");
    drop_fast.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let drop_fast_args = drop_fast.selected_action().expect("action").args;
    assert!(
        !drop_fast_args.iter().any(|arg| arg == "--fast"),
        "picking neon on fast recent must drop inherited --fast: {drop_fast_args:?}"
    );
    assert!(drop_fast_args.windows(2).any(|w| w == ["--model", "neon"]));
    assert_eq!(
        drop_fast.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "antigravity has no fast mode; --fast removed".to_owned(),
        })
    );

    let mut typed_effort = picker_test_state(None, make_history(opus_xhigh.clone()));
    press_text(&mut typed_effort, "brain --effort xhigh");
    typed_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut typed_effort, "carbon");
    typed_effort.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let typed_effort_args = typed_effort.selected_action().expect("action").args;
    assert!(
        !typed_effort_args.iter().any(|arg| arg == "--effort"),
        "picking carbon after typed --effort xhigh on opus·xhigh recent must drop --effort: {typed_effort_args:?}"
    );
    assert_eq!(
        typed_effort.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon does not take xhigh; effort is its default, high".to_owned(),
        })
    );

    let mut keep_effort = picker_test_state(None, make_history(opus_xhigh.clone()));
    keep_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut keep_effort, "neon");
    keep_effort.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let keep_effort_args = keep_effort.selected_action().expect("action").args;
    assert!(
        keep_effort_args
            .windows(2)
            .any(|w| w == ["--model", "neon"]),
        "expected --model neon: {keep_effort_args:?}"
    );
    assert!(
        keep_effort_args
            .windows(2)
            .any(|w| w == ["--effort", "xhigh"]),
        "picking neon on opus·xhigh recent must preserve --effort xhigh: {keep_effort_args:?}"
    );
    assert_eq!(keep_effort.active_notice(), None);

    let mut keep_fast = picker_test_state(None, make_history(opus_fast.clone()));
    keep_fast.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut keep_fast, "sonnet");
    keep_fast.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let keep_fast_args = keep_fast.selected_action().expect("action").args;
    assert!(
        keep_fast_args
            .windows(2)
            .any(|w| w == ["--model", "sonnet"]),
        "expected --model sonnet: {keep_fast_args:?}"
    );
    assert!(
        keep_fast_args.iter().any(|arg| arg == "--fast"),
        "picking sonnet on fast recent must preserve --fast: {keep_fast_args:?}"
    );
    assert_eq!(keep_fast.active_notice(), None);

    let mut hand_typed = picker_test_state(None, make_history(opus_xhigh));
    press_text(&mut hand_typed, "brain --model carbon");
    let hand_typed_args = hand_typed.selected_action().expect("action").args;
    assert!(
        !hand_typed_args.iter().any(|arg| arg == "--effort"),
        "hand-typed --model carbon on opus·xhigh recent must not inherit --effort: {hand_typed_args:?}"
    );

    let mut hand_typed_fast = picker_test_state(None, make_history(opus_fast.clone()));
    press_text(&mut hand_typed_fast, "brain --model neon");
    let hand_typed_fast_args = hand_typed_fast.selected_action().expect("action").args;
    assert!(
        !hand_typed_fast_args.iter().any(|arg| arg == "--fast"),
        "hand-typed --model neon on fast recent must not inherit --fast: {hand_typed_fast_args:?}"
    );

    let neon_xhigh = CombinationKey::new(CombinationFields {
        profile: "conductor".to_owned(),
        model: Some("neon".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();

    let mut direct_hydrogen = picker_test_state(None, make_history(neon_xhigh.clone()));
    direct_hydrogen.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut direct_hydrogen, "hydrogen");
    direct_hydrogen.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let direct_hydrogen_args = direct_hydrogen.selected_action().expect("action").args;

    let mut carbon_then_hydrogen = picker_test_state(None, make_history(neon_xhigh.clone()));
    carbon_then_hydrogen.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_hydrogen, "carbon");
    carbon_then_hydrogen.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        carbon_then_hydrogen.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon does not take xhigh; effort is its default, high".to_owned(),
        })
    );
    carbon_then_hydrogen.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_hydrogen, "hydrogen");
    carbon_then_hydrogen.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let carbon_then_hydrogen_args = carbon_then_hydrogen.selected_action().expect("action").args;
    assert_eq!(
        carbon_then_hydrogen.query, direct_hydrogen.query,
        "carbon then hydrogen must produce the same query as picking hydrogen first"
    );
    assert_eq!(
        carbon_then_hydrogen_args, direct_hydrogen_args,
        "carbon then hydrogen must carry row --effort xhigh like picking hydrogen first"
    );
    assert!(
        carbon_then_hydrogen_args
            .windows(2)
            .any(|w| w == ["--model", "hydrogen"])
            && carbon_then_hydrogen_args
                .windows(2)
                .any(|w| w == ["--effort", "xhigh"]),
        "expected --model hydrogen --effort xhigh: {carbon_then_hydrogen_args:?}"
    );
    assert_eq!(carbon_then_hydrogen.active_notice(), None);

    let mut carbon_then_orch = picker_test_state(None, make_history(neon_xhigh.clone()));
    carbon_then_orch.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_orch, "carbon");
    carbon_then_orch.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    carbon_then_orch.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_orch, "gemini-pro-orchestrator");
    carbon_then_orch.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let carbon_then_orch_args = carbon_then_orch.selected_action().expect("action").args;
    assert!(
        !carbon_then_orch_args.iter().any(|arg| arg == "--effort"),
        "expected no --effort on orchestrator: {carbon_then_orch_args:?}"
    );
    assert_eq!(
        carbon_then_orch.active_notice(),
        None,
        "picking another model that rejects effort when effort is not in the draft must not show a removal notice"
    );

    let mut carbon_then_carbon = picker_test_state(None, make_history(neon_xhigh.clone()));
    carbon_then_carbon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_carbon, "carbon");
    carbon_then_carbon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    carbon_then_carbon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_carbon, "carbon");
    carbon_then_carbon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        carbon_then_carbon.active_notice(),
        None,
        "re-picking carbon when effort is not in the draft must not show a removal notice"
    );

    let mut direct_neon = picker_test_state(None, make_history(neon_xhigh.clone()));
    direct_neon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut direct_neon, "neon");
    direct_neon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let mut hydrogen_then_neon = picker_test_state(None, make_history(neon_xhigh));
    hydrogen_then_neon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut hydrogen_then_neon, "hydrogen");
    hydrogen_then_neon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    hydrogen_then_neon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut hydrogen_then_neon, "neon");
    hydrogen_then_neon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        hydrogen_then_neon.query, direct_neon.query,
        "picking baseline neon after hydrogen must drop carried --effort back to the row query"
    );
    assert_eq!(
        hydrogen_then_neon.selected_action().expect("action").args,
        direct_neon.selected_action().expect("action").args,
    );
    assert_eq!(hydrogen_then_neon.active_notice(), None);

    let mut direct_sonnet = picker_test_state(None, make_history(opus_fast.clone()));
    direct_sonnet.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut direct_sonnet, "sonnet");
    direct_sonnet.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let direct_sonnet_args = direct_sonnet.selected_action().expect("action").args;

    let mut neon_then_sonnet = picker_test_state(None, make_history(opus_fast.clone()));
    neon_then_sonnet.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut neon_then_sonnet, "neon");
    neon_then_sonnet.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        neon_then_sonnet.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "antigravity has no fast mode; --fast removed".to_owned(),
        })
    );
    neon_then_sonnet.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut neon_then_sonnet, "sonnet");
    neon_then_sonnet.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let neon_then_sonnet_args = neon_then_sonnet.selected_action().expect("action").args;
    assert_eq!(
        neon_then_sonnet.query, direct_sonnet.query,
        "neon then sonnet must produce the same query as picking sonnet first"
    );
    assert_eq!(
        neon_then_sonnet_args, direct_sonnet_args,
        "neon then sonnet must carry row --fast like picking sonnet first"
    );
    assert_eq!(neon_then_sonnet.active_notice(), None);

    let mut neon_then_carbon = picker_test_state(None, make_history(opus_fast.clone()));
    neon_then_carbon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut neon_then_carbon, "neon");
    neon_then_carbon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    neon_then_carbon.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut neon_then_carbon, "carbon");
    neon_then_carbon.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let neon_then_carbon_args = neon_then_carbon.selected_action().expect("action").args;
    assert!(
        !neon_then_carbon_args.iter().any(|arg| arg == "--fast"),
        "expected no --fast on carbon: {neon_then_carbon_args:?}"
    );
    assert_eq!(
        neon_then_carbon.active_notice(),
        None,
        "picking another non-fast model when fast is not in the draft must not show a removal notice"
    );

    let mut direct_opus = picker_test_state(None, make_history(opus_fast.clone()));
    direct_opus.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut direct_opus, "opus");
    direct_opus.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let mut sonnet_then_opus = picker_test_state(None, make_history(opus_fast));
    sonnet_then_opus.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut sonnet_then_opus, "sonnet");
    sonnet_then_opus.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    sonnet_then_opus.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut sonnet_then_opus, "opus");
    sonnet_then_opus.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        sonnet_then_opus.query, direct_opus.query,
        "picking baseline opus after sonnet must drop carried --fast back to the row query"
    );
    assert_eq!(
        sonnet_then_opus.selected_action().expect("action").args,
        direct_opus.selected_action().expect("action").args,
    );
    assert_eq!(sonnet_then_opus.active_notice(), None);

    let tier_key = CombinationKey::new(CombinationFields {
        profile: "tier-claude".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("xhigh".to_owned()),
        fast: Some(true),
        ..CombinationFields::default()
    })
    .unwrap();
    let make_tier_state = || {
        let mut state = picker_test_state(None, make_history(tier_key.clone()));
        let mut setup = state.launch_setup().expect("setup").clone();
        setup.profiles.push(Profile {
            name: "tier-claude".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: Some(rimz::config::tiers::ModelTier::Senior),
            effort: String::new(),
            fast: false,
            description: "Tier claude profile.".to_owned(),
        });
        setup.profiles.sort_by(|a, b| a.name.cmp(&b.name));
        state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));
        state
    };
    let mut direct_reset = make_tier_state();
    direct_reset.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut direct_reset, "profile tier");
    direct_reset.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let direct_reset_args = direct_reset.selected_action().expect("action").args;

    let mut carbon_then_reset = make_tier_state();
    carbon_then_reset.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_reset, "carbon");
    carbon_then_reset.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    carbon_then_reset.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut carbon_then_reset, "profile tier");
    carbon_then_reset.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let carbon_then_reset_args = carbon_then_reset.selected_action().expect("action").args;
    assert_eq!(
        carbon_then_reset.query, direct_reset.query,
        "carbon then model reset must match picking model reset first"
    );
    assert_eq!(
        carbon_then_reset_args, direct_reset_args,
        "carbon then model reset must restore --tier senior --effort xhigh --fast"
    );
    assert!(
        carbon_then_reset_args
            .windows(2)
            .any(|w| w == ["--tier", "senior"])
            && carbon_then_reset_args
                .windows(2)
                .any(|w| w == ["--effort", "xhigh"])
            && carbon_then_reset_args.iter().any(|arg| arg == "--fast"),
        "expected --tier senior --effort xhigh --fast: {carbon_then_reset_args:?}"
    );
    assert_eq!(carbon_then_reset.active_notice(), None);
}

#[test]
fn confirming_baseline_model_on_invalid_pin_skips_contradicting_removal_notice() {
    use rimz::config::{CombinationFields, CombinationKey};

    let make_pin_history = |key: CombinationKey| FoldedHistory {
        pins: vec![RecentRow {
            key: key.clone(),
            member_keys: vec![key],
            pinned: true,
            stats: None,
        }],
        recents: Vec::new(),
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    };

    let carbon_xhigh = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("carbon".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut invalid_effort = picker_test_state(None, make_pin_history(carbon_xhigh));
    invalid_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    invalid_effort.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let invalid_effort_args = invalid_effort.selected_action().expect("action").args;
    assert!(
        invalid_effort_args
            .windows(2)
            .any(|w| w == ["--model", "carbon"])
            && invalid_effort_args
                .windows(2)
                .any(|w| w == ["--effort", "xhigh"]),
        "confirming baseline carbon on invalid pin keeps row effort in argv: {invalid_effort_args:?}"
    );
    assert_eq!(
        invalid_effort.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon takes low, medium, high; xhigh may be refused".to_owned(),
        })
    );

    let neon_fast = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        fast: Some(true),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut invalid_fast = picker_test_state(None, make_pin_history(neon_fast));
    invalid_fast.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    invalid_fast.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let invalid_fast_args = invalid_fast.selected_action().expect("action").args;
    assert!(
        invalid_fast_args
            .windows(2)
            .any(|w| w == ["--model", "neon"])
            && invalid_fast_args.iter().any(|arg| arg == "--fast"),
        "confirming baseline neon on invalid pin keeps row --fast in argv: {invalid_fast_args:?}"
    );
    assert_eq!(
        invalid_fast.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "antigravity has no fast mode; --fast does nothing".to_owned(),
        })
    );

    let carbon_plain = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("carbon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut typed_effort = picker_test_state(None, make_pin_history(carbon_plain));
    press_text(&mut typed_effort, "brainstormer --effort xhigh");
    typed_effort.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    typed_effort.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let typed_effort_args = typed_effort.selected_action().expect("action").args;
    assert!(
        !typed_effort_args.iter().any(|arg| arg == "--effort"),
        "typed invalid --effort on valid pin must still be removed: {typed_effort_args:?}"
    );
    assert_eq!(
        typed_effort.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "carbon does not take xhigh; effort is its default, high".to_owned(),
        })
    );

    let neon_plain = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut typed_fast = picker_test_state(None, make_pin_history(neon_plain));
    press_text(&mut typed_fast, "brainstormer --fast");
    typed_fast.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    typed_fast.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let typed_fast_args = typed_fast.selected_action().expect("action").args;
    assert!(
        !typed_fast_args.iter().any(|arg| arg == "--fast"),
        "typed invalid --fast on valid pin must still be removed: {typed_fast_args:?}"
    );
    assert_eq!(
        typed_fast.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "antigravity has no fast mode; --fast removed".to_owned(),
        })
    );
}

#[test]
fn confirming_current_model_under_harness_keeps_model_flag() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brainstormer --harness claude --model opus");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);

    let args = state.selected_action().expect("action").args;
    assert!(
        args.windows(2).any(|w| w == ["--harness", "claude"]),
        "expected --harness claude: {args:?}"
    );
    assert!(
        args.windows(2).any(|w| w == ["--model", "opus"]),
        "confirming checked model under --harness must keep --model opus: {args:?}"
    );
    assert!(
        state.query.contains("--model opus"),
        "query: {}",
        state.query
    );
}

#[test]
fn model_reset_under_harness_omits_row_without_tier_and_writes_tier_with_one() {
    use rimz::config::{CombinationFields, CombinationKey};

    let with_extra_profiles = |history: FoldedHistory| {
        let mut state = picker_test_state(None, history);
        let mut setup = state.launch_setup().expect("setup").clone();
        setup.profiles.push(Profile {
            name: "open-default".to_owned(),
            kind: "opencode".to_owned(),
            brand_kind: Some("opencode".to_owned()),
            model: String::new(),
            tier: None,
            effort: String::new(),
            fast: false,
            description: "Provider default profile.".to_owned(),
        });
        setup.profiles.push(Profile {
            name: "tier-claude".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: Some(rimz::config::tiers::ModelTier::Senior),
            effort: String::new(),
            fast: false,
            description: "Tier claude profile.".to_owned(),
        });
        setup.profiles.sort_by(|a, b| a.name.cmp(&b.name));
        state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));
        state
    };
    let has_model_reset = |state: &PaletteState| {
        let entries = state.entries();
        let (_, picker) = state.resolve_new_draft_and_picker(&entries);
        picker
            .expect("model picker")
            .choices
            .iter()
            .any(|choice| matches!(choice, picker::PickerChoice::ModelReset))
    };

    let mut typed_no_tier = with_extra_profiles(FoldedHistory::default());
    press_text(
        &mut typed_no_tier,
        "open-default --harness opencode --model opus",
    );
    typed_no_tier.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        !has_model_reset(&typed_no_tier),
        "profile without tier must omit model reset row under typed --harness"
    );

    let mut control_no_harness = with_extra_profiles(FoldedHistory::default());
    press_text(&mut control_no_harness, "open-default --model opus");
    control_no_harness.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        has_model_reset(&control_no_harness),
        "profile without tier still offers model reset row when no harness is set"
    );

    let row_harness_key = CombinationKey::new(CombinationFields {
        profile: "open-default".to_owned(),
        harness: Some("opencode".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut inherited_no_tier = with_extra_profiles(FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: row_harness_key.clone(),
            member_keys: vec![row_harness_key],
            pinned: false,
            stats: None,
        }],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    });
    press_text(&mut inherited_no_tier, "open-default --model opus");
    inherited_no_tier.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        !has_model_reset(&inherited_no_tier),
        "profile without tier must omit model reset row when harness comes from the row"
    );

    let mut typed_tier = with_extra_profiles(FoldedHistory::default());
    press_text(&mut typed_tier, "tier-claude --harness claude --model opus");
    typed_tier.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        has_model_reset(&typed_tier),
        "profile with tier must offer model reset row under --harness"
    );
    press_text(&mut typed_tier, "profile tier");
    typed_tier.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        typed_tier.query.contains("--tier senior") && !typed_tier.query.contains("--model"),
        "picking reset on tier profile under --harness must write --tier and drop --model: {}",
        typed_tier.query
    );
    let typed_tier_args = typed_tier.selected_action().expect("action").args;
    assert!(
        typed_tier_args
            .windows(2)
            .any(|w| w == ["--harness", "claude"])
            && typed_tier_args
                .windows(2)
                .any(|w| w == ["--tier", "senior"])
            && !typed_tier_args.iter().any(|arg| arg == "--model"),
        "expected --harness claude --tier senior without --model: {typed_tier_args:?}"
    );

    let mut confirm_tier = with_extra_profiles(FoldedHistory::default());
    press_text(
        &mut confirm_tier,
        "tier-claude --harness claude --tier senior",
    );
    confirm_tier.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    confirm_tier.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        confirm_tier.query.contains("--tier senior"),
        "confirming checked tier reset under --harness must keep --tier senior: {}",
        confirm_tier.query
    );
    let confirm_tier_args = confirm_tier.selected_action().expect("action").args;
    assert!(
        confirm_tier_args
            .windows(2)
            .any(|w| w == ["--harness", "claude"])
            && confirm_tier_args
                .windows(2)
                .any(|w| w == ["--tier", "senior"]),
        "expected --harness claude --tier senior: {confirm_tier_args:?}"
    );

    let row_tier_key = CombinationKey::new(CombinationFields {
        profile: "tier-claude".to_owned(),
        harness: Some("claude".to_owned()),
        tier: Some(rimz::config::tiers::ModelTier::Senior),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut inherited_tier = with_extra_profiles(FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: row_tier_key.clone(),
            member_keys: vec![row_tier_key],
            pinned: false,
            stats: None,
        }],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    });
    press_text(&mut inherited_tier, "tier-claude --model opus");
    inherited_tier.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut inherited_tier, "profile tier");
    inherited_tier.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        inherited_tier.query.contains("--tier senior") && !inherited_tier.query.contains("--model"),
        "picking reset on tier recent under inherited harness must write --tier: {}",
        inherited_tier.query
    );
    let inherited_tier_args = inherited_tier.selected_action().expect("action").args;
    assert!(
        inherited_tier_args
            .windows(2)
            .any(|w| w == ["--harness", "claude"])
            && inherited_tier_args
                .windows(2)
                .any(|w| w == ["--tier", "senior"])
            && !inherited_tier_args.iter().any(|arg| arg == "--model"),
        "expected --harness claude --tier senior without --model: {inherited_tier_args:?}"
    );
}

#[test]
fn tier_profile_with_routed_model_lists_and_applies_model_reset() {
    use rimz::config::{CombinationFields, CombinationKey, tiers::ModelTier};

    let make_history = |key: CombinationKey| FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: key.clone(),
            member_keys: vec![key],
            pinned: false,
            stats: None,
        }],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    };
    let with_profiles = |history: FoldedHistory| {
        let mut state = picker_test_state(None, history);
        let mut setup = state.launch_setup().expect("setup").clone();
        setup.profiles.push(Profile {
            name: "tiered".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: Some(ModelTier::Senior),
            effort: "xhigh".to_owned(),
            fast: false,
            description: "Senior tier profile with routed model.".to_owned(),
        });
        setup.profiles.push(Profile {
            name: "open-default".to_owned(),
            kind: "opencode".to_owned(),
            brand_kind: Some("opencode".to_owned()),
            model: String::new(),
            tier: None,
            effort: String::new(),
            fast: false,
            description: "Provider default profile.".to_owned(),
        });
        setup.profiles.sort_by(|a, b| a.name.cmp(&b.name));
        state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));
        state
    };
    let model_picker = |state: &PaletteState| {
        let entries = state.entries();
        let (_, picker) = state.resolve_new_draft_and_picker(&entries);
        picker.expect("model picker")
    };
    let reset_row = |state: &PaletteState| {
        model_picker(state)
            .rows
            .into_iter()
            .find_map(|row| match row {
                picker::PickerDisplayRow::ModelReset { label, checked, .. } => {
                    Some((label, checked))
                }
                _ => None,
            })
    };

    let mut bare = with_profiles(FoldedHistory::default());
    press_text(&mut bare, "tiered");
    bare.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        reset_row(&bare),
        Some(("↺ profile tier senior".to_owned(), false)),
        "tier profile with routed model must list ↺ profile tier senior"
    );
    let opus_row = model_picker(&bare)
        .rows
        .into_iter()
        .find_map(|row| match row {
            picker::PickerDisplayRow::Model {
                name, tag, checked, ..
            } if name == "opus" => Some((tag, checked)),
            _ => None,
        });
    assert_eq!(
        opus_row,
        Some((Some(picker::ModelTag::Profile), true)),
        "routed model row must keep its profile tag and checked state"
    );
    bare.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(bare.query, "+tiered");

    let mut profile_typed = with_profiles(FoldedHistory::default());
    press_text(&mut profile_typed, "tiered --model sol");
    profile_typed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(reset_row(&profile_typed).is_some());
    press_text(&mut profile_typed, "profile tier");
    profile_typed.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        profile_typed.query, "+tiered",
        "reset on profile row with typed --model must clear --model and add nothing"
    );
    assert_eq!(
        profile_typed.selected_action().expect("action").args,
        vec!["agents", "launch", "tiered"]
    );

    let mut profile_routed_pick = with_profiles(FoldedHistory::default());
    press_text(&mut profile_routed_pick, "tiered --model sol");
    profile_routed_pick.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut profile_routed_pick, "opus");
    profile_routed_pick.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        profile_routed_pick.query, "+tiered",
        "routed model row on profile row keeps present behaviour"
    );

    let mut harness_profile = with_profiles(FoldedHistory::default());
    press_text(&mut harness_profile, "tiered --harness codex --model sol");
    harness_profile.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        reset_row(&harness_profile),
        Some(("↺ profile tier senior".to_owned(), false))
    );
    press_text(&mut harness_profile, "profile tier");
    harness_profile.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        harness_profile.query.contains("--harness codex")
            && harness_profile.query.contains("--tier senior")
            && !harness_profile.query.contains("--model"),
        "reset under --harness must keep --harness, write --tier, drop --model: {}",
        harness_profile.query
    );
    let harness_args = harness_profile.selected_action().expect("action").args;
    assert!(
        harness_args.windows(2).any(|w| w == ["--harness", "codex"])
            && harness_args.windows(2).any(|w| w == ["--tier", "senior"])
            && !harness_args.iter().any(|arg| arg == "--model"),
        "expected --harness codex --tier senior without --model: {harness_args:?}"
    );
    harness_profile.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        reset_row(&harness_profile),
        Some(("↺ profile tier senior".to_owned(), true)),
        "reset row must be checked after applying --tier senior"
    );
    harness_profile.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        harness_profile.query.contains("--harness codex")
            && harness_profile.query.contains("--tier senior")
    );

    let mut harness_routed_pick = with_profiles(FoldedHistory::default());
    press_text(
        &mut harness_routed_pick,
        "tiered --harness codex --model sol",
    );
    harness_routed_pick.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut harness_routed_pick, "opus");
    harness_routed_pick.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        harness_routed_pick.query.contains("--harness codex")
            && harness_routed_pick.query.contains("--model opus"),
        "routed model row under --harness keeps present behaviour: {}",
        harness_routed_pick.query
    );

    let recent_other_model = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        model: Some("sol".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut from_other_model = with_profiles(make_history(recent_other_model.clone()));
    press_text(&mut from_other_model, "tiered --model neon");
    from_other_model.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(reset_row(&from_other_model).is_some());
    press_text(&mut from_other_model, "profile tier");
    from_other_model.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        from_other_model.query.contains("--tier senior")
            && !from_other_model.query.contains("--model"),
        "reset on recent with another model must write --tier and clear --model: {}",
        from_other_model.query
    );
    assert_eq!(
        from_other_model.selected_action().expect("action").args,
        vec!["agents", "launch", "tiered", "--tier", "senior"]
    );

    let mut recent_routed_pick = with_profiles(make_history(recent_other_model));
    press_text(&mut recent_routed_pick, "tiered");
    recent_routed_pick.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut recent_routed_pick, "opus");
    recent_routed_pick.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        recent_routed_pick.query.contains("--model opus"),
        "routed model row on recent with another model keeps present behaviour: {}",
        recent_routed_pick.query
    );

    let recent_pinned_routed = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        model: Some("opus".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut from_pinned_routed = with_profiles(make_history(recent_pinned_routed));
    press_text(&mut from_pinned_routed, "tiered");
    from_pinned_routed.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(reset_row(&from_pinned_routed).is_some());
    press_text(&mut from_pinned_routed, "profile tier");
    from_pinned_routed.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        from_pinned_routed.query.contains("--tier senior")
            && !from_pinned_routed.query.contains("--model"),
        "reset on recent pinning routed model must write --tier senior: {}",
        from_pinned_routed.query
    );
    assert_eq!(
        from_pinned_routed.selected_action().expect("action").args,
        vec!["agents", "launch", "tiered", "--tier", "senior"]
    );

    let recent_other_tier = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        tier: Some(ModelTier::Junior),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut from_other_tier = with_profiles(make_history(recent_other_tier));
    press_text(&mut from_other_tier, "tiered --model sol");
    from_other_tier.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(reset_row(&from_other_tier).is_some());
    press_text(&mut from_other_tier, "profile tier");
    from_other_tier.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        from_other_tier.query.contains("--tier senior")
            && !from_other_tier.query.contains("--model"),
        "reset on recent with another tier must write --tier senior: {}",
        from_other_tier.query
    );
    assert_eq!(
        from_other_tier.selected_action().expect("action").args,
        vec!["agents", "launch", "tiered", "--tier", "senior"]
    );

    let recent_harness = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        harness: Some("codex".to_owned()),
        model: Some("sol".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut from_harness_recent = with_profiles(make_history(recent_harness));
    press_text(&mut from_harness_recent, "tiered");
    from_harness_recent.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(reset_row(&from_harness_recent).is_some());
    press_text(&mut from_harness_recent, "profile tier");
    from_harness_recent.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        from_harness_recent.query.contains("--tier senior")
            && !from_harness_recent.query.contains("--model"),
        "reset on recent with harness must write --tier senior: {}",
        from_harness_recent.query
    );
    let harness_recent_args = from_harness_recent.selected_action().expect("action").args;
    assert!(
        harness_recent_args
            .windows(2)
            .any(|w| w == ["--harness", "codex"])
            && harness_recent_args
                .windows(2)
                .any(|w| w == ["--tier", "senior"])
            && !harness_recent_args.iter().any(|arg| arg == "--model"),
        "expected --harness codex --tier senior: {harness_recent_args:?}"
    );

    let mut concrete_model_profile = with_profiles(FoldedHistory::default());
    press_text(&mut concrete_model_profile, "brainstormer --model sol");
    concrete_model_profile.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        reset_row(&concrete_model_profile),
        None,
        "profile with configured model and no tier must still omit reset row"
    );

    let mut no_model_no_tier_harness = with_profiles(FoldedHistory::default());
    press_text(
        &mut no_model_no_tier_harness,
        "open-default --harness opencode --model opus",
    );
    no_model_no_tier_harness.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        reset_row(&no_model_no_tier_harness),
        None,
        "profile with neither model nor tier must still omit reset row under --harness"
    );
}

#[test]
fn tier_profile_plain_recent_model_reset_clears_typed_model_without_adding_tier() {
    use rimz::agents::definition::PermissionMode;
    use rimz::config::{CombinationFields, CombinationKey, tiers::ModelTier};

    let yolo_recent = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        mode: Some(PermissionMode::Yolo),
        ..CombinationFields::default()
    })
    .unwrap();
    let mut state = picker_test_state(
        None,
        FoldedHistory {
            pins: Vec::new(),
            recents: vec![RecentRow {
                key: yolo_recent.clone(),
                member_keys: vec![yolo_recent],
                pinned: false,
                stats: None,
            }],
            config_path: "~/.rimz/config.toml".to_owned(),
            load_notice: None,
        },
    );
    let mut setup = state.launch_setup().expect("setup").clone();
    setup.profiles.push(Profile {
        name: "tiered".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: Some(ModelTier::Senior),
        effort: "xhigh".to_owned(),
        fast: false,
        description: "Senior tier profile with routed model.".to_owned(),
    });
    setup.profiles.sort_by(|a, b| a.name.cmp(&b.name));
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));

    press_text(&mut state, "tiered --model sol");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "profile tier");
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        state.query, "+tiered",
        "reset on a tier recent that already uses the profile tier must not add redundant --tier"
    );
    assert_eq!(
        state.selected_action().expect("action").args,
        vec!["agents", "launch", "tiered", "--yolo"]
    );
}

#[test]
fn where_picker_checked_named_new_worktree_keeps_name_on_enter() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brainstormer -w feature --from-trunk");
    for _ in 0..3 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert!(
        input_row(&mut state, 100, 30).contains("› where:"),
        "expected where picker: {}",
        input_row(&mut state, 100, 30)
    );

    let entries = state.entries();
    let (_, picker) = state.resolve_new_draft_and_picker(&entries);
    let picker = picker.expect("where picker");
    assert!(
        picker
            .choices
            .iter()
            .any(|c| matches!(c, picker::PickerChoice::WhereNewNamed(n) if n == "feature")),
        "empty-filter where picker must list named new worktree: {:?}",
        picker.choices
    );
    let checked = picker.checked_index.and_then(|i| picker.choices.get(i));
    assert!(
        matches!(checked, Some(picker::PickerChoice::WhereNewNamed(n)) if n == "feature"),
        "checked row must be WhereNewNamed(feature), got {checked:?}"
    );

    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let args = state.selected_action().expect("action").args;
    assert!(
        args.windows(3)
            .any(|w| w == ["-w", "feature", "--from-trunk"]),
        "confirming checked where row must keep -w feature --from-trunk: {args:?}"
    );
}

#[test]
fn score_option_treats_detail_as_prose_rejecting_scattered_matches() {
    assert!(
        score::score_option("spm", "yolo", "skips permission prompts").is_none(),
        "scattered letters 'spm' must not match prose detail 'skips permission prompts'"
    );
    assert!(score::score_option("prompts", "yolo", "skips permission prompts").is_some());
    assert!(score::score_option("--bg", "new tab, stay here", "--bg").is_some());

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brainstormer");
    for _ in 0..5 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert!(
        input_row(&mut state, 100, 30).contains("› mode:"),
        "expected mode picker: {}",
        input_row(&mut state, 100, 30)
    );
    press_text(&mut state, "spm");
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let args = state.selected_action().expect("action").args;
    assert!(
        !args.iter().any(|arg| arg == "--yolo"),
        "typing scattered 'spm' in mode picker must not select --yolo: {args:?}"
    );
}

#[test]
fn open_picker_filtering_for_pane_renders_info_line_instead_of_empty_message() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brainstormer");
    for _ in 0..4 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert!(
        input_row(&mut state, 100, 30).contains("› open:"),
        "expected open picker: {}",
        input_row(&mut state, 100, 30)
    );
    press_text(&mut state, "pane");
    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        rendered.contains("no pane offered: the palette cannot split a pane"),
        "filtering open picker for 'pane' must show info line:\n{rendered}"
    );
    assert!(
        !rendered.contains("no matching option"),
        "filtering open picker for 'pane' must not show empty message:\n{rendered}"
    );

    for _ in 0..4 {
        state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    }
    press_text(&mut state, "zzzz");
    let unmatched =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        unmatched.contains("no matching option"),
        "unmatched open picker filter must still show empty message:\n{unmatched}"
    );
}

#[test]
fn where_picker_skips_empty_header_on_invalid_name_and_lists_slashed_existing_tree() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    let mut setup = state.launch_setup().expect("launch setup").clone();
    if let Some(trees) = setup.trees.as_mut() {
        trees.push(Tree {
            name: "feat-fix".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat-fix"),
            branch: "feat-fix".to_owned(),
        });
    }
    state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));
    press_text(&mut state, "brainstormer");
    for _ in 0..3 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert!(
        input_row(&mut state, 100, 30).contains("› where:"),
        "expected where picker: {}",
        input_row(&mut state, 100, 30)
    );

    press_text(&mut state, "feature/");
    let invalid_matching =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let left_col: Vec<&str> = invalid_matching
        .lines()
        .skip(3)
        .filter_map(|line| line.split('│').next())
        .collect();
    assert!(
        !left_col.iter().any(|col| col.trim() == "WHERE"),
        "invalid typed name must not render an empty WHERE header above matching trees:\n{invalid_matching}"
    );
    assert!(
        invalid_matching.contains("OTHER WORKTREES") && invalid_matching.contains("alpha-clean"),
        "matching trees should still appear:\n{invalid_matching}"
    );

    for _ in 0.."feature/".len() {
        state.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    }
    press_text(&mut state, "feat/fix");
    let slashed = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        slashed.contains("feat-fix") && !slashed.contains("no matching place"),
        "typing feat/fix in where picker must list existing feat-fix tree:\n{slashed}"
    );
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let args = state.selected_action().expect("action").args;
    assert!(
        args.windows(2).any(|w| w == ["-w", "feat-fix"]),
        "selecting feat-fix via feat/fix filter must write -w feat-fix: {args:?}"
    );
}

#[test]
fn merge_skips_conflicting_opener_place_and_surfaces_merge_errors() {
    use rimz::agents::definition::PermissionMode;
    use rimz::config::{CombinationFields, CombinationKey};

    let recent_key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        mode: Some(PermissionMode::Ask),
        ..CombinationFields::default()
    })
    .unwrap();
    let history = FoldedHistory {
        pins: Vec::new(),
        recents: vec![RecentRow {
            key: recent_key.clone(),
            member_keys: vec![recent_key],
            pinned: false,
            stats: None,
        }],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    };

    let tree_opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3"));
    let mut tree_state = picker_test_state(tree_opener, history.clone());
    press_text(&mut tree_state, "brain --channel review");
    let tree_entries = tree_state.entries();
    let tree_draft = tree_state
        .resolve_new_draft(&tree_entries)
        .expect("tree draft");
    let tree_args = tree_draft.action.expect("action").args;
    assert!(
        tree_args.windows(2).any(|w| w == ["--model", "neon"]),
        "merge with --channel must keep recent row's --model neon: {tree_args:?}"
    );
    assert!(
        tree_args.iter().any(|arg| arg == "--ask"),
        "merge with --channel must keep recent row's --ask: {tree_args:?}"
    );
    assert!(
        tree_args.windows(2).any(|w| w == ["--channel", "review"]),
        "expected --channel review: {tree_args:?}"
    );
    assert!(
        !tree_args
            .iter()
            .any(|arg| arg == "-w" || arg == "--worktree"),
        "merge with --channel must not inject opener's -w: {tree_args:?}"
    );
    let where_row = tree_draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let where_val: String = where_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert!(
        !where_val.contains("engine-dedup"),
        "form where value must not name skipped opener tree: {where_val:?}"
    );

    let setup = tree_state.launch_setup().expect("setup").clone();
    let mut cwd_state = launch_state(setup.clone(), Some("/tmp/external-checkout"));
    press_text(&mut cwd_state, "brain --existing");
    let cwd_entries = cwd_state.entries();
    let cwd_draft = cwd_state
        .resolve_new_draft(&cwd_entries)
        .expect("cwd draft");
    let cwd_args = cwd_draft.action.expect("action").args;
    assert!(
        cwd_args.windows(2).any(|w| w == ["--model", "neon"]),
        "merge with --existing on unmanaged cwd must keep recent row's --model neon: {cwd_args:?}"
    );
    assert!(
        cwd_args.iter().any(|arg| arg == "--ask"),
        "merge with --existing on unmanaged cwd must keep recent row's --ask: {cwd_args:?}"
    );
    assert!(
        cwd_args.iter().any(|arg| arg == "--existing"),
        "expected --existing: {cwd_args:?}"
    );
    assert!(
        !cwd_args.iter().any(|arg| arg == "--cwd"),
        "merge with --existing must not inject unmanaged opener --cwd: {cwd_args:?}"
    );
    let cwd_where = cwd_draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let cwd_where_val: String = cwd_where.segments.iter().map(|s| s.text.as_str()).collect();
    assert!(
        !cwd_where_val.contains("external-checkout"),
        "form where value must not name skipped unmanaged cwd: {cwd_where_val:?}"
    );

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let parser: new_draft::DraftParser = Arc::new(move |input| {
        if calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            LaunchDraft::parse(input)
        } else {
            DraftParse::Error("forced merge conflict".to_owned())
        }
    });
    let mut err_state = launch_state(setup, Some("/workspace/main")).with_draft_parser(parser);
    press_text(&mut err_state, "brain --bg");
    calls.store(0, std::sync::atomic::Ordering::SeqCst);
    let err_entries = err_state.entries();
    let err_draft = err_state
        .resolve_new_draft(&err_entries)
        .expect("err draft");
    assert!(
        err_draft.action.is_none(),
        "failed merged reparse must block launch instead of launching typed draft without row fields"
    );
    assert_eq!(
        err_draft.block,
        Some(new_draft::DraftBlock::Error {
            notice: "forced merge conflict".to_owned(),
            hint: "fix the flag to launch",
        })
    );
}

#[test]
fn unpinning_statsless_pin_clears_launch_result_when_selection_changes() {
    const CASE_ENV: &str = "RIMZ_PALETTE_UNPIN_CLEARS_RESULT_CASE";
    let test_name = std::any::type_name_of_val(
        &unpinning_statsless_pin_clears_launch_result_when_selection_changes,
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use rimz::config::{CombinationFields, CombinationKey};

    let pin_key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let catalog = fixtures::fixture_catalog();
    let now = fixtures::fixture_now();
    rimz::launch_history::pin(&pin_key).expect("pin");
    let view = rimz::launch_history::view(now, |name| name == "brainstormer").expect("view");
    let history = FoldedHistory::from_view(view, &[], &catalog);
    assert_eq!(history.pins.len(), 1);
    assert!(history.pins[0].stats.is_none());

    let mut failed_state = picker_test_state(None, history);
    let summary = failed_state.current_launch_summary().expect("summary");
    failed_state.begin_launch(summary);
    failed_state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        "error: launch failed\n".to_owned(),
    ));
    assert!(failed_state.launch_failure().is_some());
    let before_frame = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut failed_state,
        100,
        30,
        true,
    ));
    assert!(
        before_frame.contains("LAUNCH FAILED"),
        "failed state must render LAUNCH FAILED before unpinning:\n{before_frame}"
    );
    failed_state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(
        failed_state.launch_failure().is_none(),
        "unpinning stats-less pin must clear Failed when selected row changes"
    );
    let after_frame = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut failed_state,
        100,
        30,
        true,
    ));
    assert!(
        !after_frame.contains("LAUNCH FAILED"),
        "unpinning stats-less pin must remove LAUNCH FAILED from the rendered frame:\n{after_frame}"
    );
    assert_eq!(
        failed_state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "unpinned brainstormer · neon · high".to_owned(),
        })
    );
}

#[test]
fn idle_poll_ticks_skip_redraw_while_state_changes_and_events_redraw() {
    use ratatui::crossterm::event::{Event, KeyEvent, KeyEventKind};

    let parse_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let parse_calls_ref = Arc::clone(&parse_calls);
    let parser: new_draft::DraftParser = Arc::new(move |input| {
        parse_calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        LaunchDraft::parse(input)
    });

    let mut state = picker_test_state(None, FoldedHistory::default()).with_draft_parser(parser);
    press_text(&mut state, "brain --model neon");
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, true);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut driver = LoopDriver::new(false, Instant::now());

    parse_calls.store(0, std::sync::atomic::Ordering::SeqCst);
    let (drew_initial, _) = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert!(drew_initial);
    let initial_parses = parse_calls.load(std::sync::atomic::Ordering::SeqCst);
    assert!(initial_parses > 0);

    driver.apply_event(None, &mut state);
    let (drew_idle, _) = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert!(
        !drew_idle,
        "idle poll timeout with no state change must skip redraw"
    );
    assert_eq!(
        parse_calls.load(std::sync::atomic::Ordering::SeqCst),
        initial_parses,
        "idle poll timeout must not reparse the launch draft"
    );

    let same_cards = vec![Candidate {
        id: "c2".to_owned(),
        pane: Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2")),
        target: "@level-kernel#root".to_owned(),
        agent: true,
        compact: true,
        label: "@level-kernel".to_owned(),
        name: String::new(),
        role: None,
        kind: "claude".to_owned(),
        status: "running".to_owned(),
        description: String::new(),
        row_description: String::new(),
        worktree: "root".to_owned(),
        branch: "main".to_owned(),
        pr: None,
        group_key: "root".to_owned(),
        checkout: Some(PathBuf::from("/workspace/main")),
        place: CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: PathBuf::from("/workspace/main"),
        },
        cohort: None,
        team: None,
        status_head: status_head_from_str(true, "running"),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(0),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        unloaded: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: true,
    }];
    let changed = state.refresh(same_cards.clone(), true);
    assert!(changed);
    driver.mark_dirty(changed);
    assert!(
        driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0,
        "changed room refresh must trigger redraw"
    );
    let unchanged = state.refresh(same_cards, true);
    assert!(!unchanged, "unchanged room refresh must report no change");
    driver.mark_dirty(unchanged);
    let (drew_unchanged_refresh, _) = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert!(!drew_unchanged_refresh);

    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('a'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert!(
        driver
            .apply_event(Some(release_event), &mut state)
            .is_none()
    );
    let (drew_release, _) = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert!(!drew_release);

    assert!(
        driver
            .apply_event(Some(Event::Resize(80, 24)), &mut state)
            .is_none()
    );
    let (drew_resize, _) = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert!(drew_resize, "resize event must trigger redraw");

    let key_event = Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert_eq!(
        driver.apply_event(Some(key_event), &mut state),
        Some(KeyOutcome::Continue)
    );
    let (drew_key, _) = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert!(drew_key, "key press must trigger redraw");

    let enter_event = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        driver.apply_event(Some(enter_event), &mut state),
        Some(KeyOutcome::Activate)
    );
    let summary = state.current_launch_summary().expect("summary");
    state.begin_launch(summary);
    assert!(
        driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );
    assert!(
        !driver.tick_launch(&mut state, Duration::from_millis(50), 0),
        "same spinner frame before 2s elapsed must not report dirty"
    );
    assert!(
        !driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );
    assert!(
        driver.tick_launch(&mut state, Duration::from_millis(120), 1),
        "advancing spinner frame must report dirty"
    );
    assert!(
        driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );
    assert!(
        !driver.tick_launch(&mut state, Duration::from_millis(150), 1),
        "repeated same spinner frame must not report dirty"
    );
    assert!(
        !driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );
    assert!(
        driver.tick_launch(&mut state, Duration::from_secs(2), 1),
        "crossing 2s elapsed threshold must report dirty"
    );
    assert!(
        driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );
    assert!(
        !driver.tick_launch(&mut state, Duration::from_millis(2500), 1),
        "sub-second tick after 2s with same spinner frame must not report dirty"
    );
    assert!(
        !driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );
    assert!(
        driver.tick_launch(&mut state, Duration::from_secs(3), 1),
        "incrementing displayed seconds after 2s must report dirty"
    );
    assert!(
        driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0
    );

    driver.apply_launch_outcome(
        &mut state,
        LaunchChildOutcome::from_exit(Some(1), "error: boom\n".to_owned()),
        Instant::now(),
    );
    assert!(
        driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap()
            .0,
        "launch outcome must trigger redraw"
    );

    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let last_launch = tmp.path().join("last-launch.json");
        let retry_enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            driver.apply_event(Some(retry_enter), &mut state),
            Some(KeyOutcome::Activate)
        );
        let retry_summary = state.current_launch_summary().expect("summary");
        state.begin_launch(retry_summary);
        assert!(
            driver
                .draw_if_dirty(&mut terminal, &mut state, &theme)
                .unwrap()
                .0
        );
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf 'error: child boom\\n' >&2; exit 1"]);
        let mut running = Some(RunningLaunch::spawn_command(cmd, Vec::new()).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while running.is_some() {
            assert!(Instant::now() < deadline, "test child did not exit in time");
            driver.poll_launch(&mut running, &last_launch, &mut state);
            if running.is_some() {
                let _ = driver
                    .draw_if_dirty(&mut terminal, &mut state, &theme)
                    .unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            driver
                .draw_if_dirty(&mut terminal, &mut state, &theme)
                .unwrap()
                .0,
            "polled launch exit must trigger redraw"
        );
        assert!(state.launch_failure().is_some());
    }
}

#[test]
fn picker_open_parses_each_distinct_query_once() {
    use ratatui::crossterm::event::{Event, KeyEvent};
    use std::sync::Mutex;

    let recorded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_ref = Arc::clone(&recorded);
    let parser: new_draft::DraftParser = Arc::new(move |input| {
        recorded_ref.lock().unwrap().push(input.to_owned());
        LaunchDraft::parse(input)
    });

    let mut state = picker_test_state(None, FoldedHistory::default()).with_draft_parser(parser);
    press_text(&mut state, "brainstormer --model neon --effort high -w x");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, true);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut driver = LoopDriver::new(false, Instant::now());

    recorded.lock().unwrap().clear();
    let _ = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert_eq!(
        *recorded.lock().unwrap(),
        vec!["brainstormer --model neon --effort high -w x".to_owned()],
        "hovering the current model must parse the committed query once"
    );

    for ch in "neon".chars() {
        recorded.lock().unwrap().clear();
        driver.apply_event(
            Some(Event::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            ))),
            &mut state,
        );
        let _ = driver
            .draw_if_dirty(&mut terminal, &mut state, &theme)
            .unwrap();
        assert_eq!(
            *recorded.lock().unwrap(),
            vec!["brainstormer --model neon --effort high -w x".to_owned()],
            "filtering on {ch} while hovering the current model must parse once"
        );
    }

    driver.apply_event(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        ))),
        &mut state,
    );
    for ch in "opus".chars() {
        driver.apply_event(
            Some(Event::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            ))),
            &mut state,
        );
    }
    recorded.lock().unwrap().clear();
    let _ = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    let switched = recorded.lock().unwrap().clone();
    assert_eq!(
        switched.len(),
        2,
        "expected base and switched preview parse"
    );
    assert_ne!(
        switched[0], switched[1],
        "distinct base and preview queries must each parse once"
    );

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    recorded.lock().unwrap().clear();
    driver.apply_event(
        Some(Event::Key(KeyEvent::new(
            KeyCode::Char('z'),
            KeyModifiers::NONE,
        ))),
        &mut state,
    );
    let _ = driver
        .draw_if_dirty(&mut terminal, &mut state, &theme)
        .unwrap();
    assert_eq!(
        *recorded.lock().unwrap(),
        vec!["brainstormer --model neon --effort high -w x".to_owned()],
        "zero-match effort picker filter must reuse the base parse"
    );

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    let entries = state.entries();
    recorded.lock().unwrap().clear();
    let _ = state.resolve_new_draft_and_picker(&entries);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec!["brainstormer --model neon --effort high -w x".to_owned()],
        "untouched Prompt text field must reuse the base parse"
    );
}

#[test]
fn explicit_root_cwd_renders_as_root_checkout_in_form_and_summary() {
    let tree_opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%3"));
    let mut picked = picker_test_state(tree_opener.clone(), FoldedHistory::default());
    press_text(&mut picked, "brainstormer");
    for _ in 0..3 {
        picked.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert!(
        input_row(&mut picked, 100, 30).contains("› where:"),
        "expected where picker: {}",
        input_row(&mut picked, 100, 30)
    );
    press_text(&mut picked, "main");
    picked.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        picked.query.contains("--cwd /workspace/main"),
        "picking root checkout from a worktree must write --cwd /workspace/main: {}",
        picked.query
    );

    let entries = picked.entries();
    let draft = picked.resolve_new_draft(&entries).expect("draft");
    let where_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let where_text: String = where_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(
        where_text, "main  root checkout",
        "explicit root --cwd must read as root checkout in form"
    );
    assert_eq!(where_row.mark.as_deref(), Some("← engine-dedup"));
    assert_eq!(draft.launch_summary.place, "main");
    assert_eq!(draft.launch_summary.short_place, "main");
    assert_eq!(
        draft.launch_summary.footer_text(false),
        "launching brainstormer in main…"
    );
    let strip = fixtures::buffer_text(&fixtures::render_state_buffer(&mut picked, 60, 16, true));
    let strip_line = strip
        .lines()
        .find(|line| line.contains('⇥'))
        .expect("narrow strip line");
    assert!(
        strip_line.contains("main") && !strip_line.contains("/workspace/main"),
        "narrow strip must show root checkout name, not absolute path: {strip_line:?}"
    );

    let recorded: Vec<String> = ["agents", "launch", "brainstormer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let replay = prepare_repeat(
        &recorded,
        Path::new("/workspace/main"),
        Some(Path::new("/workspace/worktrees/engine-dedup")),
    )
    .expect("valid repeat");
    assert_eq!(replay.summary.place, "main");
    assert_eq!(replay.summary.short_place, "main");
    assert_eq!(
        replay.summary.footer_text(false),
        "launching brainstormer in main…"
    );

    let mut repeated = picker_test_state(tree_opener, FoldedHistory::default());
    repeated.set_repeat_query(replay.query, replay.args);
    let rep_entries = repeated.entries();
    let rep_draft = repeated.resolve_new_draft(&rep_entries).expect("rep draft");
    let rep_where = rep_draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let rep_where_text: String = rep_where.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(rep_where_text, "main  root checkout");
    assert_eq!(rep_where.mark.as_deref(), Some("← engine-dedup"));
    assert_eq!(rep_draft.launch_summary.place, "main");

    let root_opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut typed_root = picker_test_state(root_opener, FoldedHistory::default());
    press_text(&mut typed_root, "brainstormer --cwd /workspace/main");
    let root_entries = typed_root.entries();
    let root_draft = typed_root
        .resolve_new_draft(&root_entries)
        .expect("root draft");
    let root_where = root_draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    let root_where_text: String = root_where
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(root_where_text, "main  current checkout");
    assert_eq!(root_where.mark, None);
    assert_eq!(root_draft.launch_summary.place, "main");
    assert_eq!(root_draft.launch_summary.short_place, "main");
}

#[test]
fn recent_display_effort_matches_launcher_for_switched_model() {
    const CASE_ENV: &str = "RIMZ_PALETTE_RECENT_EFFORT_CASE";
    let test_name =
        std::any::type_name_of_val(&recent_display_effort_matches_launcher_for_switched_model)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use crate::cli::agents_cmd::draft::PreviewContext;
    use rimz::config::{CombinationFields, CombinationKey, MachineConfig};
    use rimz::launch_history::LaunchOrigin;

    let project_dir = tempfile::tempdir().expect("temp project");
    let project_root = project_dir.path();
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "hydrogen".to_owned(),
        toml::from_str(
            "agent = 'antigravity'\nmodel = 'gemini-4-hydrogen'\neffort = 'xhigh'\ndescription = 'Hydrogen profile.'",
        )
        .unwrap(),
    );
    machine.agents.profiles.0.insert(
        "maxed".to_owned(),
        toml::from_str(
            "agent = 'antigravity'\nmodel = 'gemini-4-hydrogen'\neffort = 'max'\ndescription = 'Maxed profile.'",
        )
        .unwrap(),
    );

    let now = fixtures::fixture_now();
    let cases = [
        ("hydrogen", "neon", "hydrogen --model neon", "xhigh"),
        (
            "hydrogen",
            "gemini-pro-orchestrator-neon",
            "hydrogen --model gemini-pro-orchestrator-neon",
            "",
        ),
        ("maxed", "carbon", "maxed --model carbon", "high"),
    ];
    for (idx, (profile, model, _, _)) in cases.iter().enumerate() {
        let key = CombinationKey::new(CombinationFields {
            profile: (*profile).to_owned(),
            model: Some((*model).to_owned()),
            ..CombinationFields::default()
        })
        .unwrap();
        let ts = now
            .checked_sub(jiff::SignedDuration::from_secs((idx as i64) * 60))
            .unwrap();
        rimz::launch_history::record(&key, LaunchOrigin::Palette, ts).expect("record");
    }

    let workspace_id = rimz::ids::WorkspaceId::from_project_root(project_root);
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), project_root).unwrap();
    let state = rimz::StatePaths::under(workspace_id, project_root).unwrap();
    let setup = launch_setup(
        &machine,
        &rimz::config::AgentSpecSources::default(),
        project_root,
        &runtime,
        &state,
        MuxName::Tmux,
        Some(now),
    );
    let effective = rimz::config::effective::load(&machine, project_root).expect("effective");
    let preview_ctx = PreviewContext {
        snapshot: None,
        machine: &machine,
        effective: &effective,
        room: None,
        lane: None,
        cwd: project_root,
        repo_root: None,
        now,
    };

    let mut state = PaletteState::new(Mode::New, None, "room").with_launch(setup);
    let entries = state.entries();

    for (profile, model, query, expected_effort) in cases {
        let DraftParse::Ready(draft) = LaunchDraft::parse(query) else {
            panic!("draft should parse: {query}");
        };
        let preview = draft.preview(&preview_ctx).expect("preview");
        assert_eq!(
            preview.effort.as_deref().unwrap_or(""),
            expected_effort,
            "launcher preview effort for {query}"
        );

        let entry = entries
            .iter()
            .find(|entry| {
                entry.label.starts_with(&format!("{profile} · "))
                    && entry
                        .recent_display
                        .as_ref()
                        .is_some_and(|display| display.model == model)
            })
            .unwrap_or_else(|| panic!("missing recent entry for {profile} · {model}"));
        let display = entry.recent_display.as_ref().expect("recent_display");
        assert_eq!(
            display.effort, expected_effort,
            "recent row effort for {profile} · {model} must match launcher preview"
        );
    }

    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        rendered.contains("hydrogen") && rendered.contains("neon · xhigh"),
        "rendered RECENT row must show profile's effort xhigh, not catalog default high:\n{rendered}"
    );
    assert!(
        !rendered.contains("neon · high"),
        "rendered RECENT row must not show neon's catalog default high:\n{rendered}"
    );
}

#[test]
fn resolve_recent_efforts_uses_room_availability_for_tier_fallback() {
    const CASE_ENV: &str = "RIMZ_PALETTE_RECENT_EFFORT_ROOM_CASE";
    let test_name = std::any::type_name_of_val(
        &resolve_recent_efforts_uses_room_availability_for_tier_fallback,
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use crate::cli::agents_cmd::draft::PreviewContext;
    use rimz::config::tiers::ModelTier;
    use rimz::config::{CombinationFields, CombinationKey, MachineConfig};
    use rimz::launch_history::LaunchOrigin;

    let project_dir = tempfile::tempdir().expect("temp project");
    let project_root = project_dir.path();
    let mut machine: MachineConfig =
        toml::from_str("[tiers]\nsenior = ['opus', 'carbon']\n").expect("machine config");
    machine.agents.profiles.0.insert(
        "maxed".to_owned(),
        toml::from_str(
            "agent = 'claude'\nmodel = 'opus'\neffort = 'max'\ndescription = 'Maxed profile.'",
        )
        .unwrap(),
    );

    let now = fixtures::fixture_now();
    let key = CombinationKey::new(CombinationFields {
        profile: "maxed".to_owned(),
        tier: Some(ModelTier::Senior),
        ..CombinationFields::default()
    })
    .unwrap();
    rimz::launch_history::record(&key, LaunchOrigin::Palette, now).expect("record");

    let workspace_id = rimz::ids::WorkspaceId::from_project_root(project_root);
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), project_root).unwrap();
    let state = rimz::StatePaths::under(workspace_id, project_root).unwrap();
    runtime.ensure_dirs().unwrap();

    let reset = now + jiff::SignedDuration::from_hours(1);
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::account::RateLimitsCache::shared_path(&runtime),
        &rimz::agents::account::RateLimitsCache {
            entries: [(
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude"))
                    .into(),
                rimz::agents::account::RateLimitCacheEntry {
                    limits: rimz::agents::AgentRateLimits {
                        windows: vec![rimz::agents::RateLimitWindow {
                            scope: Some(rimz::agents::RateLimitWindowScope {
                                id: "model:opus".to_owned(),
                                label: "opus".to_owned(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(reset),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();

    let effective = rimz::config::effective::load(&machine, project_root).expect("effective");
    let no_room_ctx = PreviewContext {
        snapshot: None,
        machine: &machine,
        effective: &effective,
        room: None,
        lane: None,
        cwd: project_root,
        repo_root: None,
        now,
    };
    let room_ctx = PreviewContext {
        room: Some((&runtime, &state)),
        ..no_room_ctx
    };
    let DraftParse::Ready(draft) = LaunchDraft::parse("maxed --tier senior") else {
        panic!("draft should parse");
    };
    let no_room_preview = draft.preview(&no_room_ctx).expect("no-room preview");
    let room_preview = draft.preview(&room_ctx).expect("room preview");
    assert_eq!(no_room_preview.model.as_deref(), Some("opus"));
    assert_eq!(room_preview.model.as_deref(), Some("carbon"));
    let expected_effort = room_preview.effort.as_deref().unwrap_or("");
    assert_ne!(
        no_room_preview.effort.as_deref().unwrap_or(""),
        expected_effort,
        "room exhaustion must change the resolved effort from opus to carbon"
    );

    let setup = launch_setup(
        &machine,
        &rimz::config::AgentSpecSources::default(),
        project_root,
        &runtime,
        &state,
        MuxName::Tmux,
        Some(now),
    );
    assert_eq!(
        setup.resolved_efforts.get(&key).map(String::as_str),
        Some(expected_effort),
        "resolve_recent_efforts must resolve with the room so recents match launcher effort"
    );
}

#[test]
fn resolve_recent_efforts_uses_injected_clock() {
    const CASE_ENV: &str = "RIMZ_PALETTE_RECENT_EFFORT_CLOCK_CASE";
    let test_name = std::any::type_name_of_val(&resolve_recent_efforts_uses_injected_clock)
        .split_once("::")
        .expect("crate prefix")
        .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use crate::cli::agents_cmd::draft::PreviewContext;
    use rimz::config::tiers::ModelTier;
    use rimz::config::{CombinationFields, CombinationKey, MachineConfig};
    use rimz::launch_history::LaunchOrigin;

    let project_dir = tempfile::tempdir().expect("temp project");
    let project_root = project_dir.path();
    let mut machine: MachineConfig =
        toml::from_str("[tiers]\nsenior = ['opus', 'carbon']\n").expect("machine config");
    machine.agents.profiles.0.insert(
        "maxed".to_owned(),
        toml::from_str(
            "agent = 'claude'\nmodel = 'opus'\neffort = 'max'\ndescription = 'Maxed profile.'",
        )
        .unwrap(),
    );

    let before_reset = fixtures::fixture_now();
    let reset = before_reset + jiff::SignedDuration::from_hours(1);
    let after_reset = reset + jiff::SignedDuration::from_hours(1);

    let key = CombinationKey::new(CombinationFields {
        profile: "maxed".to_owned(),
        tier: Some(ModelTier::Senior),
        ..CombinationFields::default()
    })
    .unwrap();
    rimz::launch_history::record(&key, LaunchOrigin::Palette, before_reset).expect("record");

    let workspace_id = rimz::ids::WorkspaceId::from_project_root(project_root);
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), project_root).unwrap();
    let state = rimz::StatePaths::under(workspace_id, project_root).unwrap();
    runtime.ensure_dirs().unwrap();

    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::account::RateLimitsCache::shared_path(&runtime),
        &rimz::agents::account::RateLimitsCache {
            entries: [(
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude"))
                    .into(),
                rimz::agents::account::RateLimitCacheEntry {
                    limits: rimz::agents::AgentRateLimits {
                        windows: vec![rimz::agents::RateLimitWindow {
                            scope: Some(rimz::agents::RateLimitWindowScope {
                                id: "model:opus".to_owned(),
                                label: "opus".to_owned(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(reset),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();

    let effective = rimz::config::effective::load(&machine, project_root).expect("effective");
    let DraftParse::Ready(draft) = LaunchDraft::parse("maxed --tier senior") else {
        panic!("draft should parse");
    };
    let preview_at = |now| {
        draft
            .preview(&PreviewContext {
                snapshot: None,
                machine: &machine,
                effective: &effective,
                room: Some((&runtime, &state)),
                lane: None,
                cwd: project_root,
                repo_root: None,
                now,
            })
            .expect("room preview")
    };
    let before_preview = preview_at(before_reset);
    let after_preview = preview_at(after_reset);
    assert_eq!(before_preview.model.as_deref(), Some("carbon"));
    assert_eq!(after_preview.model.as_deref(), Some("opus"));
    assert_eq!(before_preview.effort.as_deref(), None);
    assert_eq!(after_preview.effort.as_deref(), Some("max"));

    let setup_before = launch_setup(
        &machine,
        &rimz::config::AgentSpecSources::default(),
        project_root,
        &runtime,
        &state,
        MuxName::Tmux,
        Some(before_reset),
    );
    assert_eq!(
        setup_before.resolved_efforts.get(&key).map(String::as_str),
        Some(""),
        "resolve_recent_efforts must use the injected clock before the rate-limit reset"
    );

    let setup_after = launch_setup(
        &machine,
        &rimz::config::AgentSpecSources::default(),
        project_root,
        &runtime,
        &state,
        MuxName::Tmux,
        Some(after_reset),
    );
    assert_eq!(
        setup_after.resolved_efforts.get(&key).map(String::as_str),
        Some("max"),
        "resolve_recent_efforts must use the injected clock after the rate-limit reset"
    );
}

#[test]
fn details_title_shows_effective_provider_when_model_switches_and_keeps_profile_row_kind() {
    use rimz::theme::{Palette, resolve_provider_brand};

    let config = ThemeConfig::default();
    let palette = Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let agy_brand = crate::cli::render::tui_color(
        resolve_provider_brand("antigravity", &config.providers).tone(&palette),
    );

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let text = fixtures::buffer_text(&buf);
    let title_row = text.lines().nth(3).expect("details title row");
    assert!(
        title_row.contains("brainstormer · antigravity"),
        "details title must show effective provider antigravity: {title_row:?}"
    );
    assert!(
        text.contains("brainstormer") && text.contains("claude · opus · high"),
        "PROFILES row must keep profile's own kind:\n{text}"
    );
    let agy_x = title_row
        .find("antigravity")
        .map(|byte| title_row[..byte].chars().count() as u16)
        .expect("antigravity in title row");
    assert_eq!(buf[(agy_x, 3)].fg, agy_brand);
}

#[test]
fn exact_profile_match_leads_under_best_match_header_without_repeating_group_headers() {
    use rimz::config::{CombinationFields, CombinationKey};

    let coder_key = CombinationKey::for_profile("coder").unwrap();
    let coder_slim_key = CombinationKey::for_profile("coder-slim").unwrap();
    let brain_neon_key = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let history = FoldedHistory {
        pins: vec![RecentRow {
            key: coder_key.clone(),
            member_keys: vec![coder_key],
            pinned: true,
            stats: None,
        }],
        recents: vec![
            RecentRow {
                key: coder_slim_key.clone(),
                member_keys: vec![coder_slim_key],
                pinned: false,
                stats: None,
            },
            RecentRow {
                key: brain_neon_key.clone(),
                member_keys: vec![brain_neon_key],
                pinned: false,
                stats: None,
            },
        ],
        config_path: "~/.rimz/config.toml".to_owned(),
        load_notice: None,
    };

    let with_coder_profiles = |history: FoldedHistory| {
        let mut state = picker_test_state(None, history);
        let mut setup = state.launch_setup().expect("setup").clone();
        setup.profiles.push(Profile {
            name: "coder".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "fable".to_owned(),
            tier: None,
            effort: "high".to_owned(),
            fast: false,
            description: "Coder".to_owned(),
        });
        setup.profiles.push(Profile {
            name: "coder-slim".to_owned(),
            kind: "antigravity".to_owned(),
            brand_kind: Some("antigravity".to_owned()),
            model: "neon".to_owned(),
            tier: None,
            effort: "xhigh".to_owned(),
            fast: false,
            description: "Coder slim".to_owned(),
        });
        setup.profiles.sort_by(|a, b| a.name.cmp(&b.name));
        state.set_launch_state(LaunchDataState::Ready(Box::new(setup)));
        state
    };

    let mut coder_state = with_coder_profiles(history.clone());
    press_text(&mut coder_state, "coder");
    let coder_text = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut coder_state,
        100,
        30,
        true,
    ));
    let left_col: Vec<String> = coder_text
        .lines()
        .skip(3)
        .take(12)
        .map(|line| line.split('│').next().unwrap_or(line).trim_end().to_owned())
        .collect();
    assert_eq!(
        left_col[0].trim(),
        "BEST MATCH",
        "exact block header has no count: {left_col:?}"
    );
    assert!(left_col[1].contains("coder"), "{left_col:?}");
    assert!(left_col[2].contains("coder"), "{left_col:?}");
    assert!(
        left_col[3].trim_start().starts_with("RECENT") && left_col[3].trim_end().ends_with('1'),
        "{left_col:?}"
    );
    assert!(left_col[4].contains("coder-slim"), "{left_col:?}");
    assert!(
        left_col[5].trim_start().starts_with("PROFILES") && left_col[5].trim_end().ends_with('1'),
        "{left_col:?}"
    );
    assert!(left_col[6].contains("coder-slim"), "{left_col:?}");
    assert_eq!(
        left_col
            .iter()
            .filter(|l| l.trim_start().starts_with("RECENT"))
            .count(),
        1,
        "RECENT header must appear once: {left_col:?}"
    );
    assert_eq!(
        left_col
            .iter()
            .filter(|l| l.trim_start().starts_with("PROFILES"))
            .count(),
        1,
        "PROFILES header must appear once: {left_col:?}"
    );

    let mut prefix_state = with_coder_profiles(history);
    press_text(&mut prefix_state, "brain");
    let prefix_text = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut prefix_state,
        100,
        30,
        true,
    ));
    assert!(
        !prefix_text.contains("BEST MATCH"),
        "non-exact prefix filter must not show BEST MATCH:\n{prefix_text}"
    );
}

fn form_field_text(state: &PaletteState, field: FormField) -> String {
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("new draft");
    draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(field))
        .expect("form row")
        .segments
        .iter()
        .map(|seg| seg.text.as_str())
        .collect()
}

#[test]
fn channel_flag_shown_in_where_is_omitted_from_also_and_narrow_count_while_kept_in_argv() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --channel review");
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("ready draft");
    assert_eq!(
        form_field_text(&state, FormField::Where),
        "#review  channel"
    );
    assert!(
        draft.form.rows.iter().all(|row| row.label() != "also"),
        "channel shown on where must not repeat in also: {:?}",
        draft.form.rows
    );
    assert!(
        !draft.strip.contains("+1"),
        "narrow strip must not count --channel in +N: {:?}",
        draft.strip
    );
    let args = state.selected_action().expect("action").args;
    assert!(
        args.windows(2).any(|w| w == ["--channel", "review"]),
        "argv must preserve --channel review: {args:?}"
    );

    let mut with_other = picker_test_state(None, FoldedHistory::default());
    press_text(&mut with_other, "brain --channel=review --budget 5");
    let entries = with_other.entries();
    let draft = with_other.resolve_new_draft(&entries).expect("ready draft");
    let also_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.label() == "also")
        .expect("also row for --budget");
    let also_text: String = also_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(also_text, "--budget 5");
    assert!(
        draft.strip.contains("+1") && !draft.strip.contains("+2"),
        "narrow strip must count only non-channel extras: {:?}",
        draft.strip
    );

    let mut with_cwd = picker_test_state(None, FoldedHistory::default());
    press_text(&mut with_cwd, "brain --cwd /tmp/other --channel review");
    let entries = with_cwd.entries();
    let draft = with_cwd.resolve_new_draft(&entries).expect("ready draft");
    let also_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.label() == "also")
        .expect("also row must keep --channel when --cwd occupies where");
    let also_text: String = also_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(also_text, "--channel review");
}

#[test]
fn where_picker_clears_channel_flag_when_picking_opener_tree_or_other_place() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%5"));
    let mut state = picker_test_state(opener.clone(), FoldedHistory::default());

    press_text(&mut state, "brain --channel review");
    assert_eq!(
        form_field_text(&state, FormField::Where),
        "#review  channel"
    );
    for _ in 0..3 {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        !state.query.contains("--channel"),
        "picking opener tree under --channel must remove --channel: {}",
        state.query
    );
    assert_eq!(
        form_field_text(&state, FormField::Where),
        "account-facts  current checkout"
    );
    let args = state.selected_action().expect("action").args;
    assert!(
        args.windows(2).any(|w| w == ["-w", "account-facts"]),
        "{args:?}"
    );

    let mut pick_root = picker_test_state(opener.clone(), FoldedHistory::default());
    press_text(&mut pick_root, "brain --channel review");
    for _ in 0..3 {
        pick_root.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    press_text(&mut pick_root, "main");
    pick_root.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        !pick_root.query.contains("--channel"),
        "picking root under --channel must remove --channel: {}",
        pick_root.query
    );
    assert_eq!(
        form_field_text(&pick_root, FormField::Where),
        "main  root checkout"
    );
    assert!(pick_root.selected_action().is_some());

    let mut pick_other = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut pick_other, "brain --channel review");
    for _ in 0..3 {
        pick_other.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    press_text(&mut pick_other, "engine-dedup");
    pick_other.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert!(
        !pick_other.query.contains("--channel") && pick_other.query.contains("-w engine-dedup"),
        "picking another worktree under --channel must replace --channel: {}",
        pick_other.query
    );
    let args = pick_other
        .selected_action()
        .expect("valid launch action")
        .args;
    assert!(
        args.windows(2).any(|w| w == ["-w", "engine-dedup"]),
        "{args:?}"
    );
}

#[test]
fn no_match_profile_suggests_nearest_name_case_insensitively() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brainstromer");
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Muted,
            text: "no matching profile; did you mean brainstormer?".to_owned(),
        })
    );

    state.set_query("+Brainstromer".to_owned());
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Muted,
            text: "no matching profile; did you mean brainstormer?".to_owned(),
        })
    );

    state.set_query("+zzzzzzzz".to_owned());
    assert_eq!(
        state.list_message(),
        Some(ListMessage {
            tone: ListMessageTone::Muted,
            text: "no matching profile".to_owned(),
        })
    );
}

#[test]
fn relative_cwd_dot_reads_as_root_in_where_row_picker_and_summary() {
    let mut from_root = picker_test_state(None, FoldedHistory::default());
    press_text(&mut from_root, "brain --cwd .");
    let entries = from_root.entries();
    let draft = from_root.resolve_new_draft(&entries).expect("ready draft");
    assert_eq!(
        form_field_text(&from_root, FormField::Where),
        "main  current checkout"
    );
    let where_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    assert_eq!(where_row.mark, None);
    assert_eq!(draft.launch_summary.place, "main");
    let args = from_root.selected_action().expect("action").args;
    assert!(args.windows(2).any(|w| w == ["--cwd", "."]), "{args:?}");
    for _ in 0..3 {
        from_root.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    let entries = from_root.entries();
    let (_, picker) = from_root.resolve_new_draft_and_picker(&entries);
    assert_eq!(picker.expect("where picker").checked_index, Some(0));

    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%5"));
    let mut from_tree = picker_test_state(opener, FoldedHistory::default());
    press_text(&mut from_tree, "brain --cwd .");
    let entries = from_tree.entries();
    let draft = from_tree.resolve_new_draft(&entries).expect("ready draft");
    assert_eq!(
        form_field_text(&from_tree, FormField::Where),
        "main  root checkout"
    );
    let where_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Where))
        .expect("where row");
    assert_eq!(where_row.mark.as_deref(), Some("← account-facts"));
    assert_eq!(draft.launch_summary.place, "main");
}

#[test]
fn blocked_draft_preserves_typed_fields_in_form_and_seeds_name_prompt_past_multi_token_errors() {
    let mut tail_err = picker_test_state(None, FoldedHistory::default());
    press_text(&mut tail_err, "brain --model neon -n lead --bogus val");
    assert!(tail_err.selected_action().is_none());
    assert_eq!(
        form_field_text(&tail_err, FormField::Model),
        "neon  → antigravity"
    );
    assert_eq!(form_field_text(&tail_err, FormField::Name), "lead");
    for _ in 0..6 {
        tail_err.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    let field = tail_err.field.as_ref().expect("name field");
    assert_eq!(field.kind, FormField::Name);
    assert_eq!(field.text, "lead");

    let mut head_err = picker_test_state(None, FoldedHistory::default());
    press_text(
        &mut head_err,
        "brain --modle neon -n lead --prompt 'fix it'",
    );
    assert!(head_err.selected_action().is_none());
    assert_eq!(form_field_text(&head_err, FormField::Name), "lead");
    assert_eq!(form_field_text(&head_err, FormField::Prompt), "fix it");
    head_err.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    let prompt_editor = head_err.prompt_editor().expect("prompt editor");
    assert_eq!(prompt_editor.area.text(), "fix it");
    head_err.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    let name_field = head_err.field.as_ref().expect("name field");
    assert_eq!(name_field.kind, FormField::Name);
    assert_eq!(name_field.text, "lead");

    let mut conflict = picker_test_state(None, FoldedHistory::default());
    press_text(&mut conflict, "brain --model neon --tier senior");
    assert!(conflict.selected_action().is_none());
    assert_eq!(
        form_field_text(&conflict, FormField::Model),
        "neon  → antigravity"
    );
}

#[test]
fn promoted_pin_reconciles_with_history_record_after_profile_default_change() {
    const CASE_ENV: &str = "RIMZ_TEST_PALETTE_PROMOTED_PIN_RECONCILE";
    let test_name = concat!(
        module_path!(),
        "::promoted_pin_reconciles_with_history_record_after_profile_default_change"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use rimz::config::{CombinationFields, CombinationKey};
    use rimz::launch_history::{self, LaunchOrigin};

    let now = fixtures::fixture_now();
    let canonical_pin = CombinationKey::for_profile("brainstormer").unwrap();
    let old_explicit = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    launch_history::pin(&canonical_pin).unwrap();
    for _ in 0..3 {
        launch_history::record(&old_explicit, LaunchOrigin::Palette, now).unwrap();
    }
    let view = launch_history::view(now, |name| name == "brainstormer").unwrap();
    let catalog = fixtures::fixture_catalog();
    let profiles = vec![Profile {
        name: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Brainstormer".to_owned(),
    }];
    let folded = FoldedHistory::from_view(view, &profiles, &catalog);
    assert_eq!(folded.pins.len(), 1);
    assert!(
        folded.recents.is_empty(),
        "explicit history matching new profile defaults must fold into promoted pin: {:?}",
        folded.recents
    );
    assert_eq!(folded.pins[0].key, canonical_pin);
    assert_eq!(folded.pins[0].stats.as_ref().map(|s| s.count), Some(3));
    assert_eq!(folded.pins[0].member_keys.len(), 2);
}

#[test]
fn history_load_notice_stays_in_new_mode_and_is_not_masked_by_repeat_none() {
    let make_setup = || {
        let mut s = setup();
        s.history.load_notice =
            Some("launch history could not be read; recents are hidden".to_owned());
        s
    };

    let mut cards_state = PaletteState::new(Mode::Cards, None, "room");
    let snap = snapshot(
        vec![agent(1, Some("a"), None), agent(2, Some("b"), None)],
        vec![row(1, Some("@a")), row(2, Some("@b"))],
    );
    cards_state.refresh(candidates(&snap), true);
    cards_state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
    assert_eq!(
        cards_state.active_notice(),
        None,
        "history load notice must not leak into Agents mode"
    );
    cards_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(cards_state.active_notice(), None);
    cards_state.handle_key(KeyCode::Char('+'), KeyModifiers::NONE, 10);
    assert_eq!(
        cards_state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "launch history could not be read; recents are hidden".to_owned(),
        })
    );
    cards_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(cards_state.active_notice(), None);

    let mut repeat_state = PaletteState::new(Mode::New, None, "room");
    repeat_state.set_repeat_none_notice();
    repeat_state.set_launch_state(LaunchDataState::Ready(Box::new(make_setup())));
    assert_eq!(
        repeat_state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "no palette launch to repeat in this room; pick one here".to_owned(),
        })
    );
    repeat_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        repeat_state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "launch history could not be read; recents are hidden".to_owned(),
        })
    );
    repeat_state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(repeat_state.active_notice(), None);
}

#[test]
fn interior_nul_blocks_enter_in_palette_new_draft() {
    for input in ["brain --prompt $'a\\x00b'", "brain --prompt 'a\0b'"] {
        let mut state = picker_test_state(None, FoldedHistory::default());
        press_text(&mut state, input);
        assert!(
            state.selected_action().is_none(),
            "interior NUL must block selected_action for {input:?}"
        );
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
            KeyOutcome::Continue
        );
        let (_, enabled) = state.footer_command();
        assert!(!enabled, "footer must be disabled on interior NUL");
        let notice = state.active_notice().expect("alarm notice for NUL");
        assert_eq!(notice.tone, NoticeTone::Alarm);
        assert_eq!(notice.text, "NUL byte is not allowed");
    }
}

#[test]
fn escaped_trailing_space_survives_resolve_new_draft() {
    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --prompt hello\\ ");
    let action = state
        .selected_action()
        .expect("escaped trailing space must parse ready");
    assert!(
        action.args.windows(2).any(|w| w == ["--prompt", "hello "]),
        "escaped trailing space must stay in prompt value: {:?}",
        action.args
    );

    let mut padded = picker_test_state(None, FoldedHistory::default());
    press_text(&mut padded, "brain --prompt hello\\   ");
    let action = padded
        .selected_action()
        .expect("escaped space followed by unescaped spaces must parse ready");
    assert!(
        action.args.windows(2).any(|w| w == ["--prompt", "hello "]),
        "{:?}",
        action.args
    );

    let mut literal_bs = picker_test_state(None, FoldedHistory::default());
    press_text(&mut literal_bs, "brain --prompt hello\\\\ ");
    let action = literal_bs
        .selected_action()
        .expect("escaped backslash followed by trailing space must parse ready");
    assert!(
        action.args.windows(2).any(|w| w == ["--prompt", "hello\\"]),
        "{:?}",
        action.args
    );
}

#[test]
fn picker_choices_across_row_kinds_and_draft_states_parse_ready_and_preview_ok() {
    use crate::cli::agents_cmd::draft::{DraftParse, LaunchDraft, PreviewContext};
    use rimz::config::tiers::ModelTier;
    use rimz::config::{CombinationFields, CombinationKey, MachineConfig};
    use rimz::ids::WorkspaceId;
    use rimz::{RuntimePaths, StatePaths};

    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    for (rel, content) in [
        (
            "agents/brainstormer.md",
            "---\ndescription: Brainstormer\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nBrainstorm.\n",
        ),
        (
            "agents/tiered.md",
            "---\ndescription: Tiered\nharness: claude\ntier: senior\neffort: xhigh\ntools: [Read]\n---\nTiered.\n",
        ),
        (
            "agents/open-default.md",
            "---\ndescription: Open default\nharness: opencode\ntools: [Read]\n---\nOpen.\n",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let config_toml = "[tiers]\nintern = ['luna', 'haiku']\njunior = ['sol', 'sonnet']\n\
         senior = ['opus', 'astra']\nprincipal = ['fable']\n";
    std::fs::write(root.path().join("config.toml"), config_toml).unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), config_toml, root.path())
            .unwrap();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &project, root.path()).unwrap();
    let ws_id = WorkspaceId::from_project_root(&project);
    let runtime = RuntimePaths::under(ws_id.clone(), root.path()).unwrap();
    let state_paths = StatePaths::under(ws_id, root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let catalog = rimz::agents::ModelCatalog::build(&machine, &runtime, |_| None);

    let profiles = vec![
        Profile {
            name: "brainstormer".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: None,
            effort: "high".to_owned(),
            fast: false,
            description: "Brainstormer".to_owned(),
        },
        Profile {
            name: "open-default".to_owned(),
            kind: "opencode".to_owned(),
            brand_kind: Some("opencode".to_owned()),
            model: String::new(),
            tier: None,
            effort: String::new(),
            fast: false,
            description: "Open default".to_owned(),
        },
        Profile {
            name: "tiered".to_owned(),
            kind: "claude".to_owned(),
            brand_kind: Some("claude".to_owned()),
            model: "opus".to_owned(),
            tier: Some(ModelTier::Senior),
            effort: "xhigh".to_owned(),
            fast: false,
            description: "Tiered".to_owned(),
        },
    ];

    let pin_brain_neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let rec_tiered_opus = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("xhigh".to_owned()),
        fast: Some(true),
        ..CombinationFields::default()
    })
    .unwrap();
    let rec_tiered_junior = CombinationKey::new(CombinationFields {
        profile: "tiered".to_owned(),
        tier: Some(ModelTier::Junior),
        ..CombinationFields::default()
    })
    .unwrap();

    let make_state = |history: FoldedHistory, opener: Option<PaneId>| {
        let setup = LaunchSetup {
            profiles: profiles.clone(),
            teams: Vec::new(),
            root: project.clone(),
            trees: Some(vec![
                Tree {
                    name: "engine-dedup".to_owned(),
                    path: root.path().join("wt-engine-dedup"),
                    branch: "engine-dedup".to_owned(),
                },
                Tree {
                    name: "account-facts".to_owned(),
                    path: root.path().join("wt-account-facts"),
                    branch: "account-facts".to_owned(),
                },
            ]),
            catalog: catalog.clone(),
            history,
            resolved_efforts: std::collections::HashMap::new(),
            prompt_history_enabled: true,
            prompt_history: Vec::new(),
            prompt_history_notice: None,
            editor_name: "nvim".to_owned(),
            use_zellij_editor_chord: false,
            now: Some(fixtures::fixture_now()),
        };
        let mut st = PaletteState::new(Mode::New, opener, "room").with_launch(setup);
        st.refresh(
            vec![Candidate {
                id: "c5".to_owned(),
                pane: Some(pane(5)),
                target: "@tree#account-facts".to_owned(),
                agent: true,
                compact: true,
                label: "@tree".to_owned(),
                name: String::new(),
                role: None,
                kind: "claude".to_owned(),
                status: "running".to_owned(),
                description: String::new(),
                row_description: String::new(),
                worktree: "account-facts".to_owned(),
                branch: "account-facts".to_owned(),
                pr: None,
                group_key: "channel:account-facts".to_owned(),
                checkout: Some(root.path().join("wt-account-facts")),
                place: CardPlace::Worktree {
                    name: "account-facts".to_owned(),
                    path: root.path().join("wt-account-facts"),
                },
                cohort: None,
                team: None,
                status_head: status_head_from_str(true, "running"),
                age_clock: RowAgeClock::None,
                unread: false,
                inbox_key: rest_inbox_key(0),
                ask_kind: None,
                ask_detail: None,
                extra_asks: 0,
                error_or_pause_reason: None,
                unloaded: false,
                model_display: None,
                effort: None,
                fast: false,
                last_activity: None,
                registered_at: None,
                context_percent: None,
                resumable: true,
            }],
            true,
        );
        st
    };

    let row_cases: Vec<(&str, &str, FoldedHistory, Option<PaneId>)> = vec![
        (
            "profile:brainstormer",
            "brainstormer",
            FoldedHistory::default(),
            None,
        ),
        (
            "profile:tiered",
            "tiered",
            FoldedHistory::default(),
            Some(pane(5)),
        ),
        (
            "profile:open-default",
            "open-default",
            FoldedHistory::default(),
            None,
        ),
        (
            "pin:brainstormer-neon",
            "brainstormer",
            FoldedHistory {
                pins: vec![RecentRow {
                    key: pin_brain_neon.clone(),
                    member_keys: vec![pin_brain_neon],
                    pinned: true,
                    stats: None,
                }],
                recents: Vec::new(),
                config_path: "~/.rimz/config.toml".to_owned(),
                load_notice: None,
            },
            Some(pane(5)),
        ),
        (
            "recent:tiered-opus-fast",
            "tiered",
            FoldedHistory {
                pins: Vec::new(),
                recents: vec![RecentRow {
                    key: rec_tiered_opus.clone(),
                    member_keys: vec![rec_tiered_opus],
                    pinned: false,
                    stats: None,
                }],
                config_path: "~/.rimz/config.toml".to_owned(),
                load_notice: None,
            },
            None,
        ),
        (
            "recent:tiered-junior",
            "tiered",
            FoldedHistory {
                pins: Vec::new(),
                recents: vec![RecentRow {
                    key: rec_tiered_junior.clone(),
                    member_keys: vec![rec_tiered_junior],
                    pinned: false,
                    stats: None,
                }],
                config_path: "~/.rimz/config.toml".to_owned(),
                load_notice: None,
            },
            Some(pane(5)),
        ),
    ];

    let draft_states = [
        "",
        "--model neon",
        "--effort low --fast",
        "--channel review",
        "--cwd . --bg --yolo",
        "--new-pane",
    ];
    let fields = [
        FormField::Model,
        FormField::Effort,
        FormField::Where,
        FormField::Open,
        FormField::Mode,
        FormField::Fast,
    ];

    let open_picker = |state: &mut PaletteState, base_query: &str, field: FormField| {
        state.set_query(base_query.to_owned());
        let reverse = matches!(field, FormField::Mode | FormField::Fast);
        let key = if reverse {
            KeyCode::BackTab
        } else {
            KeyCode::Tab
        };
        let mods = if reverse {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        for _ in 0..=10 {
            state.handle_key(key, mods, 10);
            if state.field.as_ref().is_some_and(|f| f.kind == field) {
                return;
            }
        }
        panic!(
            "failed to reach {field:?} via {key:?} for query `{base_query}` (current: {:?})",
            state.field.as_ref().map(|f| f.kind)
        );
    };

    let ctx = PreviewContext {
        snapshot: None,
        machine: &machine,
        effective: &effective,
        room: Some((&runtime, &state_paths)),
        lane: None,
        cwd: &project,
        repo_root: None,
        now: fixtures::fixture_now(),
    };
    let mut previewed_commands = std::collections::HashSet::new();
    let mut checked_combinations = 0usize;
    for (row_label, filter, history, opener) in row_cases {
        let mut state = make_state(history, opener);
        for tail in draft_states {
            let base_query = if tail.is_empty() {
                format!("+{filter}")
            } else {
                format!("+{filter} {tail}")
            };
            state.set_query(base_query.clone());
            let entries = state.entries();
            let base_draft = state
                .resolve_new_draft(&entries)
                .unwrap_or_else(|| panic!("{row_label} | {tail}: missing base draft"));

            for field in fields {
                if !field.is_available(&base_draft.summary) {
                    continue;
                }
                if tail == "--new-pane" && !matches!(field, FormField::Open | FormField::Model) {
                    continue;
                }
                open_picker(&mut state, &base_query, field);
                let opened_entries = state.entries();
                let (_, picker_view) = state.resolve_new_draft_and_picker(&opened_entries);
                let picker_view = picker_view.expect("picker view");
                let checked_index = picker_view.checked_index;
                let choices = picker_view.choices;
                assert!(
                    !choices.is_empty(),
                    "{row_label} | {tail} | {field:?}: empty picker"
                );

                let mut pick_indices = Vec::new();
                if tail.is_empty() {
                    pick_indices.push(0usize);
                } else if let Some(first_unchecked) =
                    (0..choices.len()).find(|&idx| Some(idx) != checked_index)
                {
                    pick_indices.push(first_unchecked);
                } else {
                    pick_indices.push(0usize);
                }
                if let Some(reset_idx) = choices
                    .iter()
                    .position(|c| matches!(c, picker::PickerChoice::ModelReset))
                    && !pick_indices.contains(&reset_idx)
                {
                    pick_indices.push(reset_idx);
                }
                let last = choices.len() - 1;
                if tail.is_empty() && !pick_indices.contains(&last) {
                    pick_indices.push(last);
                }

                for (step_idx, choice_idx) in pick_indices.into_iter().enumerate() {
                    if step_idx > 0 {
                        open_picker(&mut state, &base_query, field);
                    }
                    if let Some(active) = state.field.as_mut() {
                        active.selected = choice_idx;
                        active.touched = true;
                    }
                    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);

                    let after_entries = state.entries();
                    let after_draft = state.resolve_new_draft(&after_entries).unwrap_or_else(|| {
                        panic!(
                            "{row_label} | {tail} | {field:?}[{choice_idx}={:?}]: missing draft after pick ({})",
                            choices[choice_idx], state.query
                        )
                    });
                    let expect_blocked = tail.contains("--new-pane") && field != FormField::Open;
                    if !expect_blocked {
                        assert_eq!(
                            after_draft.block, None,
                            "{row_label} | {tail} | {field:?}[{choice_idx}={:?}] ({}): unexpected block",
                            choices[choice_idx], state.query
                        );
                        let action = after_draft.action.as_ref().expect("ready action");
                        let cmd = action.command_line();
                        let parsed = LaunchDraft::parse(&cmd);
                        let DraftParse::Ready(parsed_draft) = parsed else {
                            panic!(
                                "{row_label} | {tail} | {field:?}[{choice_idx}={:?}]: `{cmd}` did not parse ready: {parsed:?}",
                                choices[choice_idx]
                            );
                        };
                        if previewed_commands.insert(cmd.clone()) {
                            let preview = parsed_draft.preview(&ctx).unwrap_or_else(|err| {
                                panic!(
                                    "{row_label} | {tail} | {field:?}[{choice_idx}={:?}]: preview failed for `{cmd}`: {err:#}",
                                    choices[choice_idx]
                                )
                            });
                            assert!(
                                !preview.provider.is_empty(),
                                "{row_label} | {tail} | {field:?}[{choice_idx}={:?}]: empty provider for `{cmd}`",
                                choices[choice_idx]
                            );
                        }
                    }
                    checked_combinations += 1;
                }
            }
        }
    }
    assert!(
        checked_combinations >= 180 && previewed_commands.len() >= 80,
        "expected broad matrix coverage, checked {checked_combinations} combinations ({} unique previews)",
        previewed_commands.len()
    );
}

#[test]
fn preview_worker_debounces_per_trigger_and_dispatches_committed_pick_immediately() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_w = Arc::clone(&seen);
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
        seen_w.lock().unwrap().push(req.query.clone());
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        ))
    });

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    let t0 = Instant::now();

    let wait_count = |worker: &mut super::new_draft::PreviewWorker,
                      state: &mut PaletteState,
                      expected: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.lock().unwrap().len() < expected || worker.is_busy() {
            worker.poll(state);
            if Instant::now() >= deadline {
                panic!("timed out waiting for {expected} preview calls");
            }
            std::thread::yield_now();
        }
    };

    let req_list = super::new_draft::PreviewRequest {
        key: super::new_draft::PreviewKey {
            row_id: "profile:brainstormer".to_owned(),
            argv: vec![
                "agents".to_owned(),
                "launch".to_owned(),
                "brainstormer".to_owned(),
            ],
        },
        seat: None,
        query: "rimz agents launch brainstormer".to_owned(),
    };
    worker.schedule(
        req_list.clone(),
        super::new_draft::PreviewTrigger::ListSelection,
        t0,
    );
    assert!(!worker.flush_due(t0 + Duration::from_millis(119)));
    let before_list = Instant::now();
    assert!(worker.flush_due(t0 + Duration::from_millis(120)));
    wait_count(&mut worker, &mut state, 1);
    let after_list = Instant::now();
    let resolved = state.current_preview().expect("resolved preview stored");
    let first_resolved_at = resolved.resolved_at;
    assert!(
        first_resolved_at >= before_list && first_resolved_at <= after_list,
        "resolved_at must reflect worker completion time"
    );

    let req_picker = super::new_draft::PreviewRequest {
        key: super::new_draft::PreviewKey {
            row_id: "profile:brainstormer".to_owned(),
            argv: vec![
                "agents".to_owned(),
                "launch".to_owned(),
                "brainstormer".to_owned(),
                "--model".to_owned(),
                "neon".to_owned(),
            ],
        },
        seat: None,
        query: "rimz agents launch brainstormer --model neon".to_owned(),
    };
    worker.schedule(
        req_picker,
        super::new_draft::PreviewTrigger::PickerHighlight,
        t0 + Duration::from_millis(200),
    );
    assert!(!worker.flush_due(t0 + Duration::from_millis(399)));
    assert!(worker.flush_due(t0 + Duration::from_millis(400)));
    wait_count(&mut worker, &mut state, 2);

    let req_idle = super::new_draft::PreviewRequest {
        key: super::new_draft::PreviewKey {
            row_id: "profile:brainstormer".to_owned(),
            argv: vec![
                "agents".to_owned(),
                "launch".to_owned(),
                "brainstormer".to_owned(),
                "--effort".to_owned(),
                "low".to_owned(),
            ],
        },
        seat: None,
        query: "rimz agents launch brainstormer --effort low".to_owned(),
    };
    worker.schedule(
        req_idle,
        super::new_draft::PreviewTrigger::QueryIdle,
        t0 + Duration::from_millis(500),
    );
    assert!(!worker.flush_due(t0 + Duration::from_millis(749)));
    assert!(worker.flush_due(t0 + Duration::from_millis(750)));
    wait_count(&mut worker, &mut state, 3);

    let req_pick = super::new_draft::PreviewRequest {
        key: super::new_draft::PreviewKey {
            row_id: "profile:brainstormer".to_owned(),
            argv: vec![
                "agents".to_owned(),
                "launch".to_owned(),
                "brainstormer".to_owned(),
                "--effort".to_owned(),
                "medium".to_owned(),
            ],
        },
        seat: None,
        query: "rimz agents launch brainstormer --effort medium".to_owned(),
    };
    worker.schedule(
        req_pick,
        super::new_draft::PreviewTrigger::Immediate,
        t0 + Duration::from_millis(800),
    );
    wait_count(&mut worker, &mut state, 4);

    let before_recheck = Instant::now();
    worker.request_immediate(req_list);
    wait_count(&mut worker, &mut state, 5);
    let after_recheck = Instant::now();
    let rechecked_at = state
        .current_preview()
        .expect("rechecked preview")
        .resolved_at;
    assert!(
        rechecked_at >= before_recheck
            && rechecked_at <= after_recheck
            && rechecked_at >= first_resolved_at,
        "rechecked preview must carry its own worker completion timestamp"
    );
}

#[test]
fn preview_worker_discards_stale_results_and_cancels_when_query_pending_or_error() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let release_w = Arc::clone(&release_rx);
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
        if req.query.contains("neon") {
            let _ = entered_tx.send(());
            let _ = release_w
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
        }
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("medium"),
        ))
    });

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t0 = Instant::now();
    let req_a = state.preview_request_needed().expect("req for neon");
    state.sync_preview_key(Some(req_a.key.clone()), t0);
    worker.schedule(
        req_a.clone(),
        super::new_draft::PreviewTrigger::Immediate,
        t0,
    );
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker entered req_a");

    state.set_query("+brain --model carbon".to_owned());
    let req_b = state.preview_request_needed().expect("req for carbon");
    state.sync_preview_key(Some(req_b.key.clone()), t0 + Duration::from_millis(10));
    release_tx.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() {
        assert!(
            !worker.poll(&mut state),
            "stale result for req_a must be discarded"
        );
        if Instant::now() >= deadline {
            panic!("worker did not finish req_a");
        }
        std::thread::yield_now();
    }
    assert!(
        state.current_preview().is_none(),
        "stale result must not populate current_preview"
    );

    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_b.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("carbon"),
            Some("high"),
        )),
        resolved_at: t0 + Duration::from_millis(30),
    });
    assert!(state.current_preview().is_some());

    state.set_query("+brain --model neon".to_owned());
    state.sync_preview_key(Some(req_a.key.clone()), t0 + Duration::from_millis(40));
    state.set_query("+brain --model carbon".to_owned());
    state.sync_preview_key(Some(req_b.key.clone()), t0 + Duration::from_millis(50));
    assert!(
        state.current_preview().is_none(),
        "returning to a prior key must not reuse stale cached result"
    );

    state.set_query("+brain --model".to_owned());
    assert_eq!(state.preview_request_needed(), None);
    state.sync_preview_key(None, t0 + Duration::from_millis(60));
    worker.cancel_pending();

    state.set_query("+brain --modle neon".to_owned());
    assert_eq!(state.preview_request_needed(), None);
}

#[test]
fn preview_resolving_shows_faint_previous_values_and_resolving_after_150ms() {
    use std::time::{Duration, Instant};

    use rimz::agents::definition::PermissionMode;
    use rimz::harness::plan::{CachedAccountStatus, LaunchFinalizeWarning};
    use rimz::harness::spec::TuningSource;
    use rimz::ids::LoginKey;

    use crate::cli::agents_cmd::draft::{
        AccountLayer, PreviewAccount, PreviewFast, PreviewFastState, PreviewMode, PreviewWarning,
    };

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t0 = Instant::now();
    let req1 = state.preview_request_needed().expect("req1");
    state.sync_preview_key(Some(req1.key.clone()), t0);
    let mut prev = fixtures::minimal_resolution_preview("antigravity", Some("neon"), Some("high"));
    prev.effort_source = Some(TuningSource::Profile("brainstormer".to_owned()));
    prev.account = Some(PreviewAccount {
        login: "antigravity@psycho".parse::<LoginKey>().unwrap(),
        layer: AccountLayer::Machine,
        status: CachedAccountStatus::Ready,
        checked_at: None,
    });
    prev.mode = Some(PreviewMode {
        requested: PermissionMode::AutoApprove,
        effective: PermissionMode::Auto,
        source: Some(TuningSource::Profile("brainstormer".to_owned())),
    });
    prev.fast = Some(PreviewFast {
        state: PreviewFastState::Unsupported,
        source: None,
    });
    prev.warnings.push(PreviewWarning::Finalize(
        LaunchFinalizeWarning::PermissionModeRemapped {
            profile: "brainstormer".to_owned(),
            agent: "antigravity",
            requested: PermissionMode::AutoApprove,
            effective: PermissionMode::Auto,
        },
    ));
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req1.key,
        seat: None,
        outcome: PreviewOutcome::resolved(prev),
        resolved_at: t0,
    });

    press_text(&mut state, " --effort xhigh");
    let req2 = state.preview_request_needed().expect("req2");
    let t1 = t0 + Duration::from_millis(10);
    state.sync_preview_key(Some(req2.key), t1);

    assert!(!state.tick_preview_resolving(t1 + Duration::from_millis(149)));
    let entries = state.entries();
    let draft_early = state.resolve_new_draft(&entries).expect("resolving draft");
    assert_eq!(
        draft_early.preview_state,
        super::new_draft::PreviewViewState::Resolving
    );
    let acct_early = draft_early
        .form
        .rows
        .iter()
        .find(|r| r.label() == "account")
        .expect("account row");
    assert!(
        acct_early
            .segments
            .iter()
            .all(|s| s.tone == super::new_draft::FormTone::Faint)
    );
    assert_eq!(acct_early.segments[0].text, "antigravity@psycho");
    assert!(draft_early.warnings.faint);
    assert_eq!(draft_early.warnings.lines.len(), 1);

    assert!(state.tick_preview_resolving(t1 + Duration::from_millis(150)));
    let draft_slow = state.resolve_new_draft(&entries).expect("slow draft");
    let acct_slow = draft_slow
        .form
        .rows
        .iter()
        .find(|r| r.label() == "account")
        .expect("account row");
    assert_eq!(acct_slow.segments[0].text, "resolving…");
    assert_eq!(
        acct_slow.segments[0].tone,
        super::new_draft::FormTone::Faint
    );
    assert_eq!(acct_slow.mark, None);
}

#[test]
fn preview_form_renders_account_row_sources_warnings_and_skips_account_on_tab() {
    use std::time::Instant;

    use rimz::agents::definition::{PermissionMode, SkippedPresetField};
    use rimz::agents::{TierSkip, TierSkipReason, TierStamp};
    use rimz::config::tiers::ModelTier;
    use rimz::harness::plan::{CachedAccountStatus, LaunchFinalizeWarning};
    use rimz::harness::spec::TuningSource;
    use rimz::ids::LoginKey;

    use crate::cli::agents_cmd::draft::{
        AccountLayer, PreviewAccount, PreviewFast, PreviewFastState, PreviewMode, PreviewWarning,
    };

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --tier junior");
    let req = state.preview_request_needed().expect("req");
    let mut preview = fixtures::minimal_resolution_preview("codex", Some("sol"), Some("high"));
    preview.tier = Some(TierStamp {
        tier: ModelTier::Junior,
        model: "sol".to_owned(),
        used_tier: None,
        skipped: vec![TierSkip {
            model: "sonnet".to_owned(),
            reason: TierSkipReason::LoggedOut,
        }],
        unbuildable: Vec::new(),
    });
    preview.effort_source = Some(TuningSource::Profile("brainstormer".to_owned()));
    preview.account = Some(PreviewAccount {
        login: "codex@rimio".parse::<LoginKey>().unwrap(),
        layer: AccountLayer::Machine,
        status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
        checked_at: None,
    });
    preview.mode = Some(PreviewMode {
        requested: PermissionMode::AutoApprove,
        effective: PermissionMode::Auto,
        source: Some(TuningSource::Profile("brainstormer".to_owned())),
    });
    preview.fast = Some(PreviewFast {
        state: PreviewFastState::Off,
        source: Some(TuningSource::Profile("brainstormer".to_owned())),
    });
    preview.warnings = vec![
        PreviewWarning::Finalize(LaunchFinalizeWarning::PermissionModeRemapped {
            profile: "brainstormer".to_owned(),
            agent: "codex",
            requested: PermissionMode::AutoApprove,
            effective: PermissionMode::Auto,
        }),
        PreviewWarning::Finalize(LaunchFinalizeWarning::SkippedField {
            profile: "brainstormer".to_owned(),
            agent: "codex",
            field: SkippedPresetField::CodeMode,
        }),
        PreviewWarning::AccountUnavailable {
            login: "codex@rimio".parse::<LoginKey>().unwrap(),
            reason: TierSkipReason::LoggedOut,
            checked_at: None,
        },
        PreviewWarning::Finalize(LaunchFinalizeWarning::TierMoved {
            profile: "brainstormer".to_owned(),
            stamp: preview.tier.clone().unwrap(),
        }),
        PreviewWarning::Finalize(LaunchFinalizeWarning::SkippedField {
            profile: "brainstormer".to_owned(),
            agent: "codex",
            field: SkippedPresetField::AutoCompact("100k".to_owned()),
        }),
    ];
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: Instant::now(),
    });

    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("draft");
    assert_eq!(
        draft.summary.title_provider(),
        Some(("codex", Some("codex")))
    );
    let labels: Vec<&str> = draft.form.rows.iter().map(|r| r.label()).collect();
    assert_eq!(&labels[..4], &["model", "effort", "account", "where"]);

    let model_row = &draft.form.rows[0];
    assert_eq!(model_row.mark.as_deref(), Some("tier junior"));
    let acct_row = &draft.form.rows[2];
    let acct_text: String = acct_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(acct_text, "codex@rimio ⚠");
    assert_eq!(acct_row.mark.as_deref(), Some("machine"));

    let mode_row = draft
        .form
        .rows
        .iter()
        .find(|r| r.label() == "mode")
        .expect("mode row");
    let mode_text: String = mode_row.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(mode_text, "auto ⚠");
    assert_eq!(mode_row.mark.as_deref(), Some("← auto-approve"));

    let fast_row = draft
        .form
        .rows
        .iter()
        .find(|r| r.label() == "fast")
        .expect("fast row");
    assert_eq!(fast_row.segments[0].text, "off");
    assert_eq!(fast_row.mark.as_deref(), Some("profile"));

    assert_eq!(
        draft.warnings.lines,
        vec![
            "tier junior skipped sonnet: logged out".to_owned(),
            "codex@rimio is logged out".to_owned(),
            "auto-approve is not on codex; runs in auto mode".to_owned(),
        ]
    );
    assert_eq!(draft.warnings.overflow_count, 2);

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.field.as_ref().map(|f| f.kind), Some(FormField::Model));
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        state.field.as_ref().map(|f| f.kind),
        Some(FormField::Effort)
    );
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.field.as_ref().map(|f| f.kind), Some(FormField::Where));
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(
        state.field.as_ref().map(|f| f.kind),
        Some(FormField::Effort)
    );

    for (layer, expected_mark) in [
        (AccountLayer::RoomPin, "room pin"),
        (AccountLayer::Project, "project"),
        (AccountLayer::Machine, "machine"),
        (AccountLayer::Flag, "--account"),
        (AccountLayer::ProviderDefault, "default"),
    ] {
        let mut s2 = picker_test_state(None, FoldedHistory::default());
        press_text(&mut s2, "brain");
        let r2 = s2.preview_request_needed().expect("r2");
        let mut p2 = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
        p2.account = Some(PreviewAccount {
            login: "claude@work".parse::<LoginKey>().unwrap(),
            layer,
            status: CachedAccountStatus::Ready,
            checked_at: None,
        });
        s2.apply_preview_result(super::new_draft::PreviewResult {
            key: r2.key,
            seat: None,
            outcome: PreviewOutcome::resolved(p2),
            resolved_at: Instant::now(),
        });
        let e2 = s2.entries();
        let d2 = s2.resolve_new_draft(&e2).expect("d2");
        let a2 = d2
            .form
            .rows
            .iter()
            .find(|r| r.label() == "account")
            .expect("account");
        assert_eq!(a2.mark.as_deref(), Some(expected_mark));
    }
}

#[test]
fn preview_effort_may_refuse_follows_resolved_effort_from_profile_and_flag() {
    use std::time::Instant;

    use rimz::harness::spec::TuningSource;

    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model carbon");
    let req = state.preview_request_needed().expect("req");
    let mut preview =
        fixtures::minimal_resolution_preview("antigravity", Some("carbon"), Some("xhigh"));
    preview.effort_source = Some(TuningSource::Profile("brainstormer".to_owned()));
    preview.warnings.push(PreviewWarning::ModelMayRefuseEffort {
        model: "carbon".to_owned(),
        effort: "xhigh".to_owned(),
    });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: Instant::now(),
    });

    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("draft");
    let effort_row = draft
        .form
        .rows
        .iter()
        .find(|r| r.label() == "effort")
        .expect("effort row");
    let effort_text: String = effort_row
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(effort_text, "xhigh ⚠");
    assert_eq!(effort_row.mark.as_deref(), Some("profile"));
    assert_eq!(
        draft.warnings.lines,
        vec!["carbon may refuse effort xhigh".to_owned()]
    );
}

#[test]
fn preview_where_unmanaged_worktree_shows_not_managed_and_drops_mark_at_100x30() {
    use std::time::Instant;

    use rimz::worktree::WorktreeClass;

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain -w old-spike");
    let req = state.preview_request_needed().expect("req");
    let mut preview = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    preview.place = Some(WorktreeClass::Unmanaged);
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: Instant::now(),
    });

    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("draft");
    assert_eq!(
        form_field_text(&state, FormField::Where),
        "old-spike  not managed"
    );
    assert!(
        draft.strip.contains("old-spike, not managed"),
        "strip must show not managed: {}",
        draft.strip
    );

    let buf_100 = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let where_line = buf_100
        .lines()
        .find(|line| line.contains("where") && line.contains("old-spike"))
        .expect("where row in 100x30");
    assert!(
        where_line.contains("old-spike  not managed") && !where_line.contains("← main"),
        "100x30 where row must drop ← main mark first: {where_line:?}"
    );
}

#[test]
fn unmanaged_worktree_classified_off_key_path_for_peer_from_trunk_and_where_picker() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use rimz::worktree::WorktreeClass;

    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let calls_worker = std::sync::Arc::clone(&calls);
    let mut worker = PreviewWorker::with_worktree_classifier(move |name| {
        calls_worker.fetch_add(1, Ordering::SeqCst);
        Some(if name == "old-spike" {
            WorktreeClass::Unmanaged
        } else {
            WorktreeClass::New
        })
    });

    let wait_worktrees = |worker: &mut PreviewWorker, state: &mut PaletteState| {
        let names = state.worktree_names_to_classify();
        assert!(
            !names.is_empty(),
            "expected worktree classification request"
        );
        worker.request_worktrees(names);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.poll(state) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for worktree classification"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let mut s = setup();
    s.root = PathBuf::from("/workspace/main");
    s.teams = vec![super::launch::Team {
        name: "peer".to_owned(),
        layout: "agent,agent".to_owned(),
        leader: None,
        seats: vec![
            super::launch::TeamSeatSpec {
                role: "agent".to_owned(),
                is_leader: false,
                kind: String::new(),
                model: String::new(),
                tier: None,
                effort: String::new(),
                previewable: false,
            },
            super::launch::TeamSeatSpec {
                role: "agent".to_owned(),
                is_leader: false,
                kind: String::new(),
                model: String::new(),
                tier: None,
                effort: String::new(),
                previewable: false,
            },
        ],
        source: None,
    }];
    let mut peer_state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s.clone());
    press_text(&mut peer_state, "peer -w old-spike");
    assert!(
        peer_state.preview_requests_needed().is_empty(),
        "peer must stay layout-only with no seat preview requests"
    );
    wait_worktrees(&mut worker, &mut peer_state);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        peer_state.worktree_names_to_classify().is_empty(),
        "classified worktree name must be cached"
    );
    assert_eq!(
        form_field_text(&peer_state, FormField::Where),
        "old-spike  not managed"
    );
    let peer_100 = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut peer_state,
        100,
        30,
        true,
    ));
    let peer_60 = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut peer_state,
        60,
        16,
        true,
    ));
    assert!(
        peer_100.contains("old-spike  not managed") && !peer_100.contains("new, from trunk"),
        "peer 100x30 must render not managed:\n{peer_100}"
    );
    assert!(
        peer_60.contains("old-spike, not managed") && !peer_60.contains("old-spike, new"),
        "peer 60x16 strip must render not managed:\n{peer_60}"
    );

    peer_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let peer_empty_picker = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut peer_state,
        100,
        30,
        true,
    ));
    assert!(
        peer_empty_picker.contains("✓ old-spike")
            && peer_empty_picker.contains("not managed")
            && !peer_empty_picker.contains("+ new worktree old-spike"),
        "peer empty where picker must show checked unmanaged tree:\n{peer_empty_picker}"
    );
    peer_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    peer_state.set_query("+peer".to_owned());
    peer_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut peer_state, "old-spike");
    assert!(
        peer_state.worktree_names_to_classify().is_empty(),
        "typing already-cached unmanaged name in team picker must reuse cache"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let peer_filtered_picker = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut peer_state,
        100,
        30,
        true,
    ));
    assert!(
        !peer_filtered_picker.contains("+ new worktree old-spike")
            && peer_filtered_picker.contains("old-spike")
            && peer_filtered_picker.contains("not managed"),
        "peer filtered where picker must offer existing unmanaged tree, not + new worktree:\n{peer_filtered_picker}"
    );

    let mut trunk_state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut trunk_state, "brain -w old-spike --from-trunk");
    wait_worktrees(&mut worker, &mut trunk_state);
    assert_eq!(
        form_field_text(&trunk_state, FormField::Where),
        "old-spike  not managed"
    );
    let trunk_100 = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut trunk_state,
        100,
        30,
        true,
    ));
    let trunk_60 = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut trunk_state,
        60,
        16,
        true,
    ));
    assert!(
        trunk_100.contains("old-spike  not managed") && !trunk_100.contains("new, from trunk"),
        "from-trunk 100x30 must render not managed:\n{trunk_100}"
    );
    assert!(
        trunk_60.contains("old-spike, not managed") && !trunk_60.contains("old-spike, new"),
        "from-trunk 60x16 strip must render not managed:\n{trunk_60}"
    );

    trunk_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    trunk_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    trunk_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let agent_empty_picker = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut trunk_state,
        100,
        30,
        true,
    ));
    assert!(
        agent_empty_picker.contains("✓ old-spike")
            && agent_empty_picker.contains("not managed")
            && !agent_empty_picker.contains("+ new worktree old-spike"),
        "agent empty where picker with --from-trunk must show checked unmanaged tree:\n{agent_empty_picker}"
    );
    trunk_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        trunk_state.query, "+brain -w old-spike",
        "picking the unmanaged tree must drop --from-trunk"
    );

    let mut picker_state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut picker_state, "brain");
    picker_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    picker_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    picker_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut picker_state, "old-spike");
    wait_worktrees(&mut worker, &mut picker_state);
    let agent_filtered_picker = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut picker_state,
        100,
        30,
        true,
    ));
    assert!(
        !agent_filtered_picker.contains("+ new worktree old-spike")
            && agent_filtered_picker.contains("old-spike")
            && agent_filtered_picker.contains("not managed"),
        "agent filtered where picker must offer unmanaged tree, not + new worktree:\n{agent_filtered_picker}"
    );
    picker_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(
        picker_state.query, "+brain -w old-spike",
        "committing unmanaged tree from filtered picker must write -w without --from-trunk"
    );

    let git_dir = tempfile::tempdir().unwrap();
    let project = git_dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&project)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    run_git(&["init", "-q", "-b", "main"]);
    std::fs::write(project.join("README.md"), "hello\n").unwrap();
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-q", "-m", "init"]);
    let machine = Arc::new(rimz::config::MachineConfig::default());
    let wt_path = rimz::worktree::worktree_path(&project, &machine.agents.worktree, "old-spike")
        .expect("worktree path");
    std::fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
    run_git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "old-spike",
        wt_path.to_str().unwrap(),
    ]);
    let ws = rimz::ids::WorkspaceId::from_project_root(&project);
    let mut env_worker = PreviewWorker::new();
    env_worker.set_env(Arc::new(super::new_draft::PreviewEnv {
        machine,
        project_root: project.clone(),
        repo_root: Some(project),
        runtime_paths: rimz::disk::paths::RuntimePaths::under(ws.clone(), git_dir.path()).unwrap(),
        state_paths: rimz::disk::paths::StatePaths::under(ws, git_dir.path()).unwrap(),
        now: Some(fixtures::fixture_now()),
    }));
    let mut env_peer = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    press_text(&mut env_peer, "peer -w old-spike");
    wait_worktrees(&mut env_worker, &mut env_peer);
    assert_eq!(
        form_field_text(&env_peer, FormField::Where),
        "old-spike  not managed"
    );
}

#[test]
fn preview_refused_blocks_enter_while_preview_error_allows_launch() {
    use std::time::Instant;

    let mut refused = picker_test_state(None, FoldedHistory::default());
    press_text(&mut refused, "brain --harness claude --model astra");
    let req = refused.preview_request_needed().expect("req");
    refused.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::Refused("claude cannot run codex model astra".to_owned()),
        resolved_at: Instant::now(),
    });
    assert!(refused.selected_action().is_none());
    let notice = refused.active_notice().expect("refusal notice");
    assert_eq!(notice.tone, NoticeTone::Alarm);
    assert_eq!(notice.text, "claude cannot run codex model astra");
    let rendered =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut refused, 60, 16, true));
    assert!(
        rendered.contains("fix the flag"),
        "refused footer must say fix the flag:\n{rendered}"
    );

    let mut errored = picker_test_state(None, FoldedHistory::default());
    press_text(&mut errored, "brain");
    let req_e = errored.preview_request_needed().expect("req_e");
    errored.apply_preview_result(super::new_draft::PreviewResult {
        key: req_e.key,
        seat: None,
        outcome: PreviewOutcome::Failed {
            reason: "accounts cache unreadable".to_owned(),
            detail: None,
        },
        resolved_at: Instant::now(),
    });
    assert!(
        errored.selected_action().is_some(),
        "preview error must still allow Enter to launch"
    );
    let err_notice = errored.active_notice().expect("error notice");
    assert_eq!(err_notice.tone, NoticeTone::Warn);
    assert_eq!(
        err_notice.text,
        "preview failed: accounts cache unreadable · ⏎ still launches"
    );
    let entries = errored.entries();
    let draft = errored.resolve_new_draft(&entries).expect("draft");
    let acct = draft
        .form
        .rows
        .iter()
        .find(|r| r.label() == "account")
        .expect("account");
    assert_eq!(acct.segments[0].text, "could not resolve");
}

#[test]
fn preview_draft_not_ready_draws_faint_without_sources_and_hides_warnings() {
    let mut pending = picker_test_state(None, FoldedHistory::default());
    press_text(&mut pending, "brain --model");
    let entries = pending.entries();
    let draft = pending.resolve_new_draft(&entries).expect("pending draft");
    assert_eq!(
        draft.preview_state,
        super::new_draft::PreviewViewState::DraftNotReady
    );
    assert!(draft.warnings.is_empty());
    assert!(draft.action.is_none());
    for row in &draft.form.rows {
        assert_eq!(
            row.mark,
            None,
            "draft-not-ready row {} must have no source mark",
            row.label()
        );
        assert!(
            row.segments
                .iter()
                .all(|seg| seg.tone == super::new_draft::FormTone::Faint),
            "draft-not-ready row {} must draw faint: {:?}",
            row.label(),
            row.segments
        );
    }
    let acct = draft
        .form
        .rows
        .iter()
        .find(|r| r.label() == "account")
        .expect("account row");
    assert_eq!(acct.segments[0].text, "—");
}

#[test]
fn preview_narrow_strip_shows_first_warning_plus_count_and_yields_to_notice() {
    use std::time::Instant;

    use jiff::SignedDuration;
    use rimz::agents::TierSkipReason;
    use rimz::agents::definition::PermissionMode;
    use rimz::harness::plan::{CachedAccountStatus, LaunchFinalizeWarning};
    use rimz::ids::LoginKey;

    use crate::cli::agents_cmd::draft::{AccountLayer, PreviewAccount, PreviewWarning};

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon --account default");
    let req = state.preview_request_needed().expect("req");
    let mut preview =
        fixtures::minimal_resolution_preview("antigravity", Some("neon"), Some("high"));
    let checked_3m = fixtures::fixture_now()
        .checked_sub(SignedDuration::from_mins(3))
        .unwrap();
    preview.account = Some(PreviewAccount {
        login: "antigravity@default".parse::<LoginKey>().unwrap(),
        layer: AccountLayer::Flag,
        status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
        checked_at: Some(checked_3m),
    });
    preview.warnings = vec![
        PreviewWarning::Finalize(LaunchFinalizeWarning::PermissionModeRemapped {
            profile: "brainstormer".to_owned(),
            agent: "antigravity",
            requested: PermissionMode::AutoApprove,
            effective: PermissionMode::Auto,
        }),
        PreviewWarning::AccountUnavailable {
            login: "antigravity@default".parse::<LoginKey>().unwrap(),
            reason: TierSkipReason::LoggedOut,
            checked_at: Some(checked_3m),
        },
    ];
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: Instant::now(),
    });

    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let strip_line = rendered.lines().nth(14).expect("row 14 strip");
    assert!(
        strip_line.contains("⚠ antigravity@default is logged out (checked 3m ago)  +1"),
        "60-col strip must show first warning + count:\n{rendered}"
    );

    state.set_repeat_none_notice();
    let with_notice =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let notice_line = with_notice.lines().nth(14).expect("row 14 notice");
    assert!(
        notice_line.contains("no palette launch to repeat"),
        "notice must win over 60-col warning strip:\n{with_notice}"
    );
}

#[test]
fn preview_worker_resolves_effort_baseline_under_explicit_effort() {
    const CASE_ENV: &str = "RIMZ_PALETTE_WORKER_EFFORT_BASELINE";
    let test_name =
        "cli::palette::tests::preview_worker_resolves_effort_baseline_under_explicit_effort";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rimz::config::MachineConfig;
    use rimz::ids::WorkspaceId;
    use rimz::{RuntimePaths, StatePaths};

    let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
    let agents_dir = rimz_home.join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("brainstormer.md"),
        "---\ndescription: Brainstormer.\nharness: claude\nmodel: opus\neffort: high\n---\nBody.\n",
    )
    .unwrap();
    let machine = Arc::new(MachineConfig::load().expect("machine config"));
    let dir = tempfile::tempdir().unwrap();
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime_paths = RuntimePaths::under(ws.clone(), dir.path()).unwrap();
    let state_paths = StatePaths::under(ws, dir.path()).unwrap();

    let mut worker = super::new_draft::PreviewWorker::new();
    worker.set_env(Arc::new(super::new_draft::PreviewEnv {
        machine,
        project_root: dir.path().to_path_buf(),
        repo_root: Some(dir.path().to_path_buf()),
        runtime_paths,
        state_paths,
        now: Some(fixtures::fixture_now()),
    }));

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model astra --effort low");
    let req = state.preview_request_needed().expect("req");
    let t0 = Instant::now();
    state.sync_preview_key(Some(req.key.clone()), t0);
    worker.request_immediate(req);

    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.current_preview().is_none() {
        worker.poll(&mut state);
        if Instant::now() >= deadline {
            panic!("preview worker timed out");
        }
        std::thread::yield_now();
    }

    let result = state.current_preview().expect("resolved preview");
    match &result.outcome {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(preview.effort.as_deref(), Some("low"));
            assert_eq!(preview.effort_baseline.as_deref(), Some("high"));
        }
        other => panic!("expected resolved preview, got {other:?}"),
    }

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        buf.contains("high      default"),
        "effort picker must show model default baseline from worker job:\n{buf}"
    );
}

#[test]
fn enter_revalidation_fresh_preview_launches_without_check() {
    use std::time::{Duration, Instant};

    use super::model::RevalidationDecision;

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("high"),
        )),
        resolved_at: t0,
    });

    let decision = state.request_launch(t0 + Duration::from_secs(29));
    match decision {
        RevalidationDecision::Launch(launch) => {
            assert_eq!(
                launch.single_args().unwrap(),
                &["agents", "launch", "brainstormer", "--model", "neon"]
            );
            assert!(!state.is_checking());
        }
        other => panic!("fresh preview must launch without a check, got {other:?}"),
    }

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "audit the cache");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    assert!(
        state.preview_request_needed().is_none(),
        "prompt edits must keep the fresh preview valid"
    );
    match state.request_launch(t0 + Duration::from_secs(2)) {
        RevalidationDecision::Launch(launch) => {
            assert_eq!(
                launch.single_args().unwrap(),
                &[
                    "agents",
                    "launch",
                    "brainstormer",
                    "--model",
                    "neon",
                    "--prompt",
                    "audit the cache",
                ]
            );
        }
        other => panic!("prompt edit on fresh preview must launch without a check, got {other:?}"),
    }
}

#[test]
fn enter_revalidation_stale_same_or_fewer_warnings_launches() {
    use std::time::{Duration, Instant};

    use jiff::SignedDuration;
    use rimz::agents::TierSkipReason;
    use rimz::agents::definition::PermissionMode;
    use rimz::harness::plan::LaunchFinalizeWarning;
    use rimz::ids::LoginKey;

    use super::model::{PreviewApplyOutcome, RevalidationDecision};
    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model astra");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);

    let login = "codex@rimio".parse::<LoginKey>().unwrap();
    let checked_a = fixtures::fixture_now()
        .checked_sub(SignedDuration::from_mins(5))
        .unwrap();
    let checked_b = fixtures::fixture_now()
        .checked_sub(SignedDuration::from_mins(1))
        .unwrap();
    let mode_warn = PreviewWarning::Finalize(LaunchFinalizeWarning::PermissionModeRemapped {
        profile: "brainstormer".to_owned(),
        agent: "codex",
        requested: PermissionMode::AutoApprove,
        effective: PermissionMode::Auto,
    });
    let mut initial = fixtures::minimal_resolution_preview("codex", Some("astra"), Some("high"));
    initial.warnings = vec![
        mode_warn.clone(),
        PreviewWarning::AccountUnavailable {
            login: login.clone(),
            reason: TierSkipReason::LoggedOut,
            checked_at: Some(checked_a),
        },
    ];
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(initial),
        resolved_at: t0,
    });

    let decision = state.request_launch(t0 + Duration::from_secs(30));
    let check_req = match decision {
        RevalidationDecision::Check(mut reqs) => reqs.pop().expect("check request"),
        other => panic!("30s-old preview must trigger check, got {other:?}"),
    };
    assert!(state.is_checking());
    let status = state.checking_status().expect("checking status");
    assert_eq!(status.footer_text(), "checking brainstormer on astra…");

    let mut rechecked = fixtures::minimal_resolution_preview("codex", Some("astra"), Some("high"));
    rechecked.warnings = vec![PreviewWarning::AccountUnavailable {
        login,
        reason: TierSkipReason::LoggedOut,
        checked_at: Some(checked_b),
    }];
    let outcome = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_req.key,
        seat: check_req.seat,
        outcome: PreviewOutcome::resolved(rechecked),
        resolved_at: t0 + Duration::from_secs(31),
    });
    assert!(
        matches!(outcome, PreviewApplyOutcome::Launch(_)),
        "same/fewer warnings (ignoring checked_at drift) must launch: {outcome:?}"
    );
    assert!(!state.is_checking());
}

#[test]
fn enter_revalidation_new_warning_stops_once_and_second_enter_launches() {
    use std::time::{Duration, Instant};

    use rimz::agents::TierSkipReason;
    use rimz::ids::LoginKey;

    use super::model::{PreviewApplyOutcome, RevalidationDecision};
    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        )),
        resolved_at: t0,
    });

    let check_req = match state.request_launch(t0 + Duration::from_secs(35)) {
        RevalidationDecision::Check(mut reqs) => reqs.pop().expect("check request"),
        other => panic!("stale preview must check, got {other:?}"),
    };
    let mut updated = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    updated.warnings.push(PreviewWarning::AccountUnavailable {
        login: "claude@hooloovoo".parse::<LoginKey>().unwrap(),
        reason: TierSkipReason::LoggedOut,
        checked_at: None,
    });
    let outcome = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_req.key,
        seat: check_req.seat,
        outcome: PreviewOutcome::resolved(updated),
        resolved_at: t0 + Duration::from_secs(36),
    });
    assert_eq!(outcome, PreviewApplyOutcome::Updated);
    assert!(!state.is_checking());
    let notice = state.active_notice().expect("new warning notice");
    assert_eq!(notice.tone, NoticeTone::Warn);
    assert_eq!(
        notice.text,
        "new since you looked: claude@hooloovoo is logged out"
    );
    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        rendered.contains("⚠ new since you looked: claude@hooloovoo is logged out"),
        "notice line missing:\n{rendered}"
    );
    assert!(
        rendered.contains("⏎ launch anyway"),
        "footer must offer ⏎ launch anyway:\n{rendered}"
    );

    let second = state.request_launch(t0 + Duration::from_secs(37));
    assert!(
        matches!(second, RevalidationDecision::Launch(_)),
        "second Enter must launch immediately: {second:?}"
    );
    assert_eq!(state.active_notice(), None);
}

#[test]
fn enter_revalidation_timeout_and_failure_launch() {
    use std::time::{Duration, Instant};

    use super::model::{PreviewApplyOutcome, RevalidationDecision, RevalidationTick};

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t0 = Instant::now();
    assert!(matches!(
        state.request_launch(t0),
        RevalidationDecision::Check(_)
    ));
    assert!(!matches!(
        state.tick_revalidation(t0 + Duration::from_millis(2999)),
        RevalidationTick::TimedOut(_)
    ));
    assert!(state.is_checking());
    let timed_out = state.tick_revalidation(t0 + Duration::from_secs(3));
    assert!(
        matches!(timed_out, RevalidationTick::TimedOut(_)),
        "3s check must time out and launch: {timed_out:?}"
    );
    assert!(!state.is_checking());

    let check_req = match state.request_launch(t0 + Duration::from_secs(4)) {
        RevalidationDecision::Check(mut reqs) => reqs.pop().expect("check request"),
        other => panic!("unresolved draft must check, got {other:?}"),
    };
    let outcome = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_req.key,
        seat: check_req.seat,
        outcome: PreviewOutcome::Failed {
            reason: "cache unreadable".to_owned(),
            detail: None,
        },
        resolved_at: t0 + Duration::from_secs(5),
    });
    assert!(
        matches!(outcome, PreviewApplyOutcome::Launch(_)),
        "failed check must still launch: {outcome:?}"
    );
}

#[test]
fn enter_revalidation_esc_cancels_keys_held_and_refusal_blocks() {
    use std::time::{Duration, Instant};

    use super::model::{PreviewApplyOutcome, RevalidationDecision};

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t0 = Instant::now();
    assert!(matches!(
        state.request_launch(t0),
        RevalidationDecision::Check(_)
    ));
    let query_before = state.query.clone();

    assert_eq!(
        state.handle_key(KeyCode::Char('x'), KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(state.query, query_before);
    assert!(state.is_checking());
    assert_eq!(
        state.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Close
    );

    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(!state.is_checking());
    assert!(!state.closed);

    let check_req = match state.request_launch(t0 + Duration::from_secs(1)) {
        RevalidationDecision::Check(mut reqs) => reqs.pop().expect("check request"),
        other => panic!("must check after cancel, got {other:?}"),
    };
    let outcome = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_req.key,
        seat: check_req.seat,
        outcome: PreviewOutcome::Refused("model refused by resolver".to_owned()),
        resolved_at: t0 + Duration::from_secs(2),
    });
    assert_eq!(outcome, PreviewApplyOutcome::Updated);
    assert!(!state.is_checking());
    assert!(state.selected_action().is_none());
    let notice = state.active_notice().expect("refusal notice");
    assert_eq!(notice.tone, NoticeTone::Alarm);
    assert_eq!(notice.text, "model refused by resolver");
}

#[test]
fn enter_revalidation_worker_runs_off_thread_even_for_same_key() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::model::RevalidationDecision;

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_worker = Arc::clone(&calls);
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |_req| {
        calls_worker.fetch_add(1, Ordering::SeqCst);
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("high"),
        ))
    });

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);
    assert!(worker.request_immediate(req));

    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.current_preview().is_none() {
        worker.poll(&mut state);
        assert!(Instant::now() < deadline, "first preview timed out");
        std::thread::yield_now();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let check_reqs = match state.request_launch(t0 + Duration::from_secs(31)) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("stale preview must re-check, got {other:?}"),
    };
    assert!(worker.request_immediate_batch(check_reqs));

    let mut launched = None;
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while launched.is_none() {
        let (_, maybe_launch) = worker.poll_checked(&mut state);
        if maybe_launch.is_some() {
            launched = maybe_launch;
            break;
        }
        assert!(Instant::now() < deadline2, "revalidation check timed out");
        std::thread::yield_now();
    }
    assert!(launched.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn preview_worker_stamps_resolved_at_on_worker_completion_not_poll_time() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::model::RevalidationDecision;

    let (done_tx, done_rx) = mpsc::channel();
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |_req| {
        let outcome = PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("high"),
        ));
        let _ = done_tx.send(Instant::now());
        outcome
    });

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model neon");
    let t_start = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t_start);
    assert!(worker.request_immediate(req));

    let t_done = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker completion");
    let t_collect = t_done + Duration::from_secs(35);
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while state.current_preview().is_none() {
        let _ = worker.poll_checked(&mut state);
        assert!(Instant::now() < wait_deadline, "preview did not arrive");
        std::thread::yield_now();
    }
    let t_after_poll = Instant::now();
    let stored = state.current_preview().expect("preview stored");
    assert!(
        stored.resolved_at >= t_done && stored.resolved_at <= t_after_poll,
        "resolved_at must record worker completion time, not poll time"
    );
    assert!(
        matches!(
            state.request_launch(t_collect),
            RevalidationDecision::Check(_)
        ),
        "preview completed 35s before collection must revalidate on Enter"
    );
}

#[test]
fn plan_view_folds_long_argv_values_and_summarizes_wrappers() {
    use super::plan::{fold_provider_argv, summarize_wrapper_via};

    let short = "a".repeat(80);
    let long = "x".repeat(3482);
    let folded = fold_provider_argv(&[
        "agy".to_owned(),
        "--model".to_owned(),
        "neon".to_owned(),
        "--exact".to_owned(),
        short.clone(),
        "--settings".to_owned(),
        long,
    ]);
    assert!(
        folded.contains(&short),
        "80-char arg stays intact: {folded}"
    );
    assert!(
        folded.contains("--settings {…3.4 KB}"),
        ">80-char arg must fold to size token: {folded}"
    );

    let provider = vec!["agy".to_owned(), "--model".to_owned(), "neon".to_owned()];
    assert_eq!(summarize_wrapper_via(&provider, &provider), None);

    let mut wrapped = vec![
        "systemd-run".to_owned(),
        "--user".to_owned(),
        "--scope".to_owned(),
        "--quiet".to_owned(),
        "--".to_owned(),
        "/usr/bin/bwrap".to_owned(),
        "--ro-bind".to_owned(),
        "/usr".to_owned(),
        "/usr".to_owned(),
        "--".to_owned(),
    ];
    wrapped.extend(provider.clone());
    assert_eq!(
        summarize_wrapper_via(&wrapped, &provider).as_deref(),
        Some("systemd-run --user --scope … (5 values), then bwrap (5 values)")
    );

    let mut bwrap_only = vec![
        "bwrap".to_owned(),
        "--ro-bind".to_owned(),
        "/usr".to_owned(),
        "/usr".to_owned(),
        "--".to_owned(),
    ];
    bwrap_only.extend(provider.clone());
    assert_eq!(
        summarize_wrapper_via(&bwrap_only, &provider).as_deref(),
        Some("bwrap (5 values)")
    );
}

#[test]
fn plan_view_opens_from_list_form_and_picker_scrolls_and_esc_returns() {
    use std::time::Instant;

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    assert_eq!(
        state.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenPlan
    );
    let t0 = Instant::now();
    let target = state.open_plan_view(t0).expect("plan target from list");
    assert_eq!(
        target.agent_explain_argv().expect("agent explain argv"),
        ["agents", "explain", "brainstormer"]
    );
    assert!(state.plan_view().is_some());

    let loading_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        loading_buf.contains("+ brain › plan"),
        "query line must show plan breadcrumb:\n{loading_buf}"
    );
    assert!(
        !loading_buf.contains('│'),
        "plan view must render at full width with no split separator:\n{loading_buf}"
    );
    assert!(
        loading_buf.contains("resolving the plan…"),
        "loading state must show resolving text:\n{loading_buf}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(state.plan_view().is_none());

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(state.field.is_some());
    assert_eq!(
        state.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenPlan
    );
    let _ = state.open_plan_view(t0).expect("plan target from picker");
    assert!(state.plan_view().is_some());
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(state.plan_view().is_none());
    assert!(state.field.is_some(), "Esc from plan returns to picker");
}

#[test]
fn plan_view_ctrl_o_from_picker_commits_choice_to_query_for_retry_and_failure() {
    use std::time::Instant;

    use super::model::RevalidationDecision;
    use super::plan::{ExplainPlan, ExplainPrompt};

    let sample_plan = ExplainPlan {
        isolation: "scoped".to_owned(),
        isolation_source: "machine policy".to_owned(),
        target: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        account: "claude@work".to_owned(),
        cwd: "/workspace/worktrees/engine-dedup".to_owned(),
        profile: None,
        overrides: vec!["--model sonnet".to_owned()],
        mode: Some("auto".to_owned()),
        model: Some("sonnet".to_owned()),
        effort: Some("high".to_owned()),
        effort_source: Some("profile brainstormer".to_owned()),
        fast: None,
        fast_source: None,
        code_mode: None,
        code_mode_source: None,
        auto_compact: None,
        auto_compact_source: None,
        budget: None,
        program: "claude".to_owned(),
        provider_argv: vec![
            "claude".to_owned(),
            "--model".to_owned(),
            "sonnet".to_owned(),
        ],
        argv: vec![
            "claude".to_owned(),
            "--model".to_owned(),
            "sonnet".to_owned(),
        ],
        prompt: ExplainPrompt::default(),
        sandbox: None,
        skill_links: None,
        warnings: Vec::new(),
    };

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain -w engine-dedup");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Model));
    press_text(&mut state, "sonnet");

    let t0 = Instant::now();
    assert_eq!(
        state.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenPlan
    );
    let target = state.open_plan_view(t0).expect("plan target from picker");
    assert!(
        target
            .agent_explain_argv()
            .expect("agent explain argv")
            .windows(2)
            .any(|pair| pair == ["--model", "sonnet"]),
        "plan explain argv must reflect highlighted choice: {:?}",
        target.agent_explain_argv()
    );
    assert!(
        state.query.contains("--model sonnet"),
        "opening plan from picker must commit the highlighted choice to query, got {:?}",
        state.query
    );

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(state.plan_view().is_none());
    assert!(
        state.field.is_some(),
        "Esc from plan still returns to picker"
    );

    let _ = state.open_plan_view(t0).expect("reopen plan");
    state.set_plan_loaded_for_test(sample_plan, t0);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let RevalidationDecision::Launch(pending) = state.request_launch(t0) else {
        panic!("fresh loaded plan must launch immediately");
    };
    state.begin_launch(pending.summary);
    state.finish_launch(LaunchChildOutcome::Refused {
        refusal: rimz::launcher::answer_channel::LaunchRefusal::WorkInProgress {
            name: "engine-dedup".to_owned(),
            facts: vec!["1 uncommitted file(s)".to_owned()],
            existing: vec![
                "agents".to_owned(),
                "launch".to_owned(),
                "brainstormer".to_owned(),
                "--model".to_owned(),
                "sonnet".to_owned(),
                "-w".to_owned(),
                "engine-dedup".to_owned(),
                "--existing".to_owned(),
            ],
            resume: None,
        },
    });
    assert!(state.launch_refused().is_some());
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let RevalidationDecision::Launch(retry) = state.request_launch(t0) else {
        panic!("RetryFresh must launch immediately");
    };
    let retry_args = retry.single_args().expect("retry single args");
    assert!(
        retry_args
            .windows(2)
            .any(|pair| pair == ["--model", "sonnet"])
            && retry_args.iter().any(|arg| arg == "--existing"),
        "RetryFresh must keep highlighted picker choice and add --existing, got {retry_args:?}"
    );

    let mut named = picker_test_state(None, FoldedHistory::default());
    press_text(&mut named, "brain");
    for _ in 0..8 {
        named.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        if named.active_form_field() == Some(FormField::Name) {
            break;
        }
    }
    assert_eq!(named.active_form_field(), Some(FormField::Name));
    press_text(&mut named, "scout");
    assert_eq!(
        named.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenPlan
    );
    let _ = named
        .open_plan_view(t0)
        .expect("plan target from name field");
    assert!(
        named.query.contains("-n scout"),
        "opening plan from name field must commit typed name to query, got {:?}",
        named.query
    );
}

#[test]
fn plan_view_absolutizes_relative_prompt_file_flags_against_project_root() {
    use std::time::Instant;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("main");
    let feat = dir.path().join("worktrees").join("feat");
    std::fs::create_dir_all(&root).expect("create root");
    std::fs::create_dir_all(&feat).expect("create feat");

    let mut setup = setup();
    setup.root = root.clone();
    setup.trees = Some(vec![Tree {
        name: "feat".to_owned(),
        path: feat.clone(),
        branch: "feat".to_owned(),
    }]);
    let mut state = PaletteState::new(Mode::New, None, "room").with_launch(setup);

    press_text(
        &mut state,
        "coder -w feat --system-prompt-file ./task.md --append-system-prompt-file=notes/extra.md --append-system-prompt-file /abs/keep.md -- --system-prompt-file ./after.md",
    );
    let t0 = Instant::now();
    let target = state.open_plan_view(t0).expect("plan target");
    assert_eq!(target.explain_cwd, feat);

    let expected_task = root.join("task.md").to_string_lossy().into_owned();
    let expected_extra = root.join("notes/extra.md").to_string_lossy().into_owned();
    let explain = target.agent_explain_argv().expect("agent explain argv");
    assert!(
        explain
            .windows(2)
            .any(|pair| pair == ["--system-prompt-file", expected_task.as_str()]),
        "explain argv must absolutize --system-prompt-file against project root: {explain:?}"
    );
    assert!(
        explain
            .windows(2)
            .any(|pair| pair == ["--append-system-prompt-file", expected_extra.as_str()]),
        "explain argv must absolutize --append-system-prompt-file against project root: {explain:?}"
    );
    assert!(
        explain
            .windows(2)
            .any(|pair| pair == ["--append-system-prompt-file", "/abs/keep.md"]),
        "explain argv must preserve absolute prompt-file paths: {explain:?}"
    );
    let passthrough = explain
        .iter()
        .position(|arg| arg == "--")
        .map(|idx| &explain[idx + 1..])
        .expect("explain passthrough args");
    assert_eq!(passthrough, ["--system-prompt-file", "./after.md"]);

    let launch_args = target.launch.single_args().expect("launch single args");
    assert!(
        launch_args
            .windows(2)
            .any(|pair| pair == ["--system-prompt-file", "./task.md"]),
        "the launch runs at the project root and keeps the path as typed: {launch_args:?}"
    );
    assert!(
        !launch_args
            .iter()
            .any(|arg| arg.contains(expected_task.as_str())),
        "plan launch argv must not be rewritten: {launch_args:?}"
    );

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.set_query("+coder -w feat --system-prompt-file=-dash.md".to_owned());
    let dash_target = state.open_plan_view(t0).expect("dash plan target");
    let expected_dash = format!("--system-prompt-file={}", root.join("-dash.md").display());
    assert!(
        dash_target
            .agent_explain_argv()
            .expect("dash explain argv")
            .iter()
            .any(|arg| arg == &expected_dash),
        "explain argv must absolutize --flag=value form too: {:?}",
        dash_target.agent_explain_argv()
    );
}

#[test]
fn plan_view_enter_counts_loaded_plan_as_fresh_and_revalidates_after_30s() {
    use std::time::{Duration, Instant};

    use super::model::RevalidationDecision;
    use super::plan::{ExplainPlan, ExplainPrompt};

    let sample_plan = ExplainPlan {
        isolation: "scoped".to_owned(),
        isolation_source: "machine policy".to_owned(),
        target: "brainstormer".to_owned(),
        kind: "claude".to_owned(),
        account: "claude@work".to_owned(),
        cwd: "/workspace/main".to_owned(),
        profile: None,
        overrides: Vec::new(),
        mode: Some("auto".to_owned()),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        effort_source: Some("profile brainstormer".to_owned()),
        fast: None,
        fast_source: None,
        code_mode: None,
        code_mode_source: None,
        auto_compact: None,
        auto_compact_source: None,
        budget: None,
        program: "claude".to_owned(),
        provider_argv: vec!["claude".to_owned(), "--model".to_owned(), "opus".to_owned()],
        argv: vec!["claude".to_owned(), "--model".to_owned(), "opus".to_owned()],
        prompt: ExplainPrompt::default(),
        sandbox: None,
        skill_links: None,
        warnings: Vec::new(),
    };

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    let t0 = Instant::now();
    let _ = state.open_plan_view(t0).expect("open plan");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue,
        "Enter while loading is inert"
    );
    assert!(
        state.selected_action().is_none(),
        "loading plan must expose no launch action"
    );
    assert!(
        matches!(state.request_launch(t0), RevalidationDecision::Blocked),
        "loading plan must block request_launch"
    );

    state.set_plan_error_for_test("boom".to_owned(), None);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate,
        "Enter on plan error must activate launch"
    );
    let err_action = state
        .selected_action()
        .expect("plan error must expose saved launch action");
    assert_eq!(err_action.effect, Effect::Launch);
    assert_eq!(err_action.args, vec!["agents", "launch", "brainstormer"]);
    let RevalidationDecision::Check(check_reqs) = state.request_launch(t0) else {
        panic!("plan error without fresh preview must trigger revalidation check");
    };
    let check_req = check_reqs.into_iter().next().expect("check request");
    assert!(
        matches!(
            state.apply_preview_result_checked(PreviewResult {
                key: check_req.key,
                seat: check_req.seat,
                outcome: PreviewOutcome::Failed {
                    reason: "still failing".to_owned(),
                    detail: None,
                },
                resolved_at: t0,
            }),
            PreviewApplyOutcome::Launch(_)
        ),
        "failed revalidation from plan error must still proceed to launch"
    );
    assert!(
        state.plan_view().is_none(),
        "launching from plan error must close the plan takeover"
    );

    let _ = state
        .open_plan_view(t0)
        .expect("reopen plan for loaded test");
    state.set_plan_loaded_for_test(sample_plan.clone(), t0);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    assert!(
        matches!(
            state.request_launch(t0 + Duration::from_secs(10)),
            RevalidationDecision::Launch(_)
        ),
        "plan loaded <30s ago must count as fresh even without preview worker result"
    );
    assert!(state.plan_view().is_none());

    let _ = state.open_plan_view(t0).expect("reopen plan");
    state.set_plan_loaded_for_test(sample_plan, t0);
    assert!(
        matches!(
            state.request_launch(t0 + Duration::from_secs(31)),
            RevalidationDecision::Check(_)
        ),
        "plan loaded >=30s ago must revalidate"
    );
}

#[test]
fn plan_view_renders_loading_error_and_loaded_sections() {
    use std::time::Instant;

    use super::plan::{
        ExplainMount, ExplainPlan, ExplainProfile, ExplainPrompt, ExplainPromptSource,
        ExplainSandbox, ExplainSkillLinks,
    };

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    let t0 = Instant::now();
    let _ = state.open_plan_view(t0).expect("open plan");

    let loading_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let loading_footer = loading_buf.lines().last().unwrap_or("");
    assert!(
        loading_buf.contains("resolving the plan…"),
        "loading text missing:\n{loading_buf}"
    );
    assert!(
        loading_footer.contains("$ rimz agents launch brainstormer"),
        "loading footer must show launch command:\n{loading_footer}"
    );
    assert!(
        loading_footer.contains("esc back")
            && !loading_footer.contains('⏎')
            && !loading_footer.contains("^o")
            && !loading_footer.contains('⇥'),
        "loading footer must show esc back only:\n{loading_footer}"
    );

    state.set_plan_error_for_test("unknown profile `nope`".to_owned(), None);
    let err_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let err_footer = err_buf.lines().last().unwrap_or("");
    assert!(
        err_buf.contains("✗ explain failed: unknown profile `nope`"),
        "error text missing:\n{err_buf}"
    );
    assert!(
        err_footer.contains("$ rimz agents launch brainstormer")
            && !err_footer.contains("agents explain"),
        "error footer must show launch command:\n{err_footer}"
    );
    assert!(
        err_footer.contains("⏎ launch  esc back") && !err_footer.contains("↑↓ scroll"),
        "error footer must show ⏎ launch and esc back:\n{err_footer}"
    );

    let plan = ExplainPlan {
        isolation: "scoped".to_owned(),
        isolation_source: "profile default brainstormer".to_owned(),
        target: "brainstormer".to_owned(),
        kind: "antigravity".to_owned(),
        account: "antigravity@psycho".to_owned(),
        cwd: "/workspace/main".to_owned(),
        profile: Some(ExplainProfile {
            name: "brainstormer".to_owned(),
            chain: vec!["brainstormer".to_owned(), "antigravity".to_owned()],
            role: None,
            team: None,
        }),
        overrides: vec!["--model neon".to_owned()],
        mode: Some("auto".to_owned()),
        model: Some("neon".to_owned()),
        effort: Some("high".to_owned()),
        effort_source: Some("profile".to_owned()),
        fast: None,
        fast_source: None,
        code_mode: None,
        code_mode_source: None,
        auto_compact: Some(358000),
        auto_compact_source: None,
        budget: None,
        program: "agy".to_owned(),
        provider_argv: vec![
            "agy".to_owned(),
            "--model".to_owned(),
            "neon".to_owned(),
            "--settings".to_owned(),
            "x".repeat(3482),
        ],
        argv: vec![
            "bwrap".to_owned(),
            "--ro-bind".to_owned(),
            "/usr".to_owned(),
            "/usr".to_owned(),
            "--".to_owned(),
            "agy".to_owned(),
            "--model".to_owned(),
            "neon".to_owned(),
            "--settings".to_owned(),
            "x".repeat(3482),
        ],
        prompt: ExplainPrompt {
            sources: vec![ExplainPromptSource { bytes: 6349 }],
            composed: None,
            reminder: Some("r".repeat(2970)),
            reminder_delivered: true,
        },
        sandbox: Some(ExplainSandbox {
            mounts: vec![
                ExplainMount {
                    kind: "bind".to_owned(),
                },
                ExplainMount {
                    kind: "ro-bind".to_owned(),
                },
            ],
        }),
        skill_links: Some(ExplainSkillLinks {
            actions: vec![serde_json::json!({"Link": {"name": "a", "target": "/tmp/a"}})],
        }),
        warnings: vec!["`brainstormer`: test warning line".to_owned()],
    };
    state.set_plan_loaded_for_test(plan, t0);
    let loaded_l = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let loaded_l_footer = loaded_l.lines().last().unwrap_or("");
    for needle in [
        "PLAN  brainstormer on neon · as `rimz agents explain brainstormer` resolves it now",
        "antigravity@psycho",
        "brainstormer ← antigravity",
        "WARNINGS  1",
        "⚠ `brainstormer`: test warning line",
        "COMMAND",
        "{…3.4 KB}",
        "bwrap (5 values)",
        "PROMPT  system prompt 6.2 KB · reminder 2.9 KB · no task prompt",
        "SANDBOX  scoped · 2 binds · 1 skill link",
        "where, name, open and prompt do not change a plan",
        "$ rimz agents launch brainstormer",
        "⏎ launch  esc back  ↑↓ scroll",
    ] {
        assert!(
            loaded_l.contains(needle),
            "100x30 plan view missing {needle:?}:\n{loaded_l}"
        );
    }
    assert!(
        !loaded_l_footer.contains("agents explain"),
        "loaded plan footer must not show explain command:\n{loaded_l_footer}"
    );

    let loaded_s = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let loaded_s_footer = loaded_s.lines().last().unwrap_or("");
    assert!(
        loaded_s.contains("PLAN  brainstormer on neon")
            && !loaded_s.contains("rimz agents explain"),
        "60x16 plan view header must keep short form with no explain command:\n{loaded_s}"
    );
    assert!(
        loaded_s_footer.contains("$ rimz agents launch brainstormer")
            && loaded_s_footer.contains("⏎ launch"),
        "60x16 plan view footer must show launch command and protect ⏎ launch:\n{loaded_s_footer}"
    );
    assert!(
        loaded_s.contains('↓'),
        "60x16 overflowing plan view must draw ↓ scroll indicator:\n{loaded_s}"
    );
    state.handle_key(KeyCode::Char('j'), KeyModifiers::NONE, 10);
    let scrolled_s =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        scrolled_s.contains('↑'),
        "scrolled 60x16 plan view must draw ↑ scroll indicator:\n{scrolled_s}"
    );
}

#[test]
fn plan_view_footer_fits_prompt_and_protects_enter_at_60x16() {
    use std::time::Instant;

    use super::plan::{ExplainPlan, ExplainPrompt};

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain --model astra");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "first line of the prompt");
    state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "second line hidden from footer");

    let t0 = Instant::now();
    let _ = state.open_plan_view(t0).expect("open plan with prompt");
    let loading_l =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let loading_footer = loading_l.lines().last().unwrap_or("");
    assert!(
        loading_footer.contains("$ rimz agents launch brainstormer --model astra --prompt")
            && loading_footer.contains("first line")
            && !loading_footer.contains("second line")
            && !loading_footer.contains("$'")
            && loading_footer.contains("esc back")
            && !loading_footer.contains('⏎'),
        "loading plan footer must fit multiline prompt like the form and show esc back only:\n{loading_footer}"
    );

    let plan = ExplainPlan {
        isolation: "host".to_owned(),
        isolation_source: "machine policy".to_owned(),
        target: "brainstormer".to_owned(),
        kind: "codex".to_owned(),
        account: "codex@default".to_owned(),
        cwd: "/workspace/main".to_owned(),
        profile: None,
        overrides: vec!["--model astra".to_owned()],
        mode: Some("auto".to_owned()),
        model: Some("astra".to_owned()),
        effort: Some("high".to_owned()),
        effort_source: Some("profile brainstormer".to_owned()),
        fast: None,
        fast_source: None,
        code_mode: None,
        code_mode_source: None,
        auto_compact: None,
        auto_compact_source: None,
        budget: None,
        program: "codex".to_owned(),
        provider_argv: vec!["codex".to_owned()],
        argv: vec!["codex".to_owned()],
        prompt: ExplainPrompt::default(),
        sandbox: None,
        skill_links: None,
        warnings: Vec::new(),
    };
    state.set_plan_loaded_for_test(plan, t0);
    let loaded_l = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        loaded_l.contains(
            "PLAN  brainstormer on astra · as `rimz agents explain brainstormer --model astra` resolves it now"
        ),
        "wide plan header must embed exact explain command:\n{loaded_l}"
    );
    let loaded_s = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let loaded_s_footer = loaded_s.lines().last().unwrap_or("");
    assert!(
        loaded_s_footer.contains("⏎ launch")
            && loaded_s_footer.contains("$ rimz agents launch")
            && !loaded_s_footer.contains("explain"),
        "60x16 plan footer must protect ⏎ launch and fit the launch command:\n{loaded_s_footer}"
    );
}

#[test]
fn plan_view_running_explain_child_round_trip() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::plan::{ExplainChildOutcome, ExplainPlan, RunningExplain};

    let poll_until_done = |child: &mut RunningExplain| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(outcome) = child.poll() {
                return outcome;
            }
            assert!(Instant::now() < deadline, "explain child timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let mut ok_cmd = Command::new("/bin/sh");
    ok_cmd.args([
        "-c",
        r#"printf '%s' '{"isolation":"host","isolation_source":"default","target":"brainstormer","kind":"claude","account":"claude@default","cwd":"/workspace/main","overrides":[],"program":"claude","provider_argv":["claude"],"argv":["claude"],"prompt":{"sources":[],"reminder_delivered":false},"warnings":[]}'"#,
    ]);
    let mut ok_child = RunningExplain::spawn_command(ok_cmd).expect("spawn ok explain");
    match poll_until_done(&mut ok_child) {
        ExplainChildOutcome::Loaded(plan) => {
            assert_eq!(plan.target, "brainstormer");
            assert_eq!(plan.kind, "claude");
        }
        other => panic!("expected Loaded, got {other:?}"),
    }

    let mut bad_json_cmd = Command::new("/bin/sh");
    bad_json_cmd.args(["-c", "printf 'not-json'"]);
    let mut bad_json_child = RunningExplain::spawn_command(bad_json_cmd).expect("spawn bad json");
    match poll_until_done(&mut bad_json_child) {
        ExplainChildOutcome::Failed { message, detail } => {
            assert!(
                message.starts_with("invalid explain JSON:"),
                "unexpected error: {message}"
            );
            assert_eq!(detail, None);
        }
        other => panic!("expected Failed on invalid JSON, got {other:?}"),
    }

    let mut fail_cmd = Command::new("/bin/sh");
    fail_cmd.args([
        "-c",
        "printf 'Error: unknown profile `nope`\\n' >&2; exit 1",
    ]);
    let mut fail_child = RunningExplain::spawn_command(fail_cmd).expect("spawn failing explain");
    match poll_until_done(&mut fail_child) {
        ExplainChildOutcome::Failed { message, detail } => {
            assert_eq!(message, "unknown profile `nope`");
            assert_eq!(detail, None);
        }
        other => panic!("expected Failed on non-zero exit, got {other:?}"),
    }

    let mut slow_cmd = Command::new("/bin/sh");
    slow_cmd.args(["-c", "exec sleep 30"]);
    let mut slow_child = RunningExplain::spawn_command(slow_cmd).expect("spawn slow explain");
    assert!(
        slow_child.poll().is_none(),
        "sleeping child must be pending"
    );
    drop(slow_child);

    let parsed: ExplainPlan = serde_json::from_str(include_str!("fixtures/plan_view_explain.json"))
        .expect("checked-in explain fixture JSON must deserialize");
    assert_eq!(parsed.target, "brainstormer");
}

fn capture_isolated_explain_plans(
    test_name: &str,
    setup_home: impl FnOnce(&std::path::Path),
    invocations: &[&[&str]],
) -> Option<Vec<super::plan::ExplainPlan>> {
    use std::io::Write as _;
    use std::process::Command;

    use clap::Parser as _;

    use super::plan::ExplainPlan;

    const WORKER_ENV: &str = "RIMZ_PALETTE_EXPLAIN_CAPTURE_WORKER";
    const PROJECT_ENV: &str = "RIMZ_PALETTE_EXPLAIN_PROJECT";
    const BEGIN_MARKER: &str = "___BEGIN_EXPLAIN_JSON___";
    const END_MARKER: &str = "___END_EXPLAIN_JSON___";

    if std::env::var_os(WORKER_ENV).is_some() {
        fixtures::assert_isolated_test_home();
        let rimz_home =
            std::path::PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
        let project =
            std::path::PathBuf::from(std::env::var_os(PROJECT_ENV).expect("isolated project"));
        setup_home(&rimz_home);
        std::env::set_current_dir(&project).expect("chdir to isolated project");
        for argv in invocations {
            let cli = crate::cli::Cli::try_parse_from(*argv).expect("parse explain cli args");
            let Some(crate::cli::Subcmd::Agents(args)) = cli.subcommand else {
                panic!("expected Agents subcommand");
            };
            let mut out = std::io::stdout().lock();
            writeln!(out, "{BEGIN_MARKER}").expect("write begin marker");
            out.flush().expect("flush begin marker");
            drop(out);
            crate::cli::agents_cmd::run(*args, &cli.global).expect("run agents explain --json");
            let mut out = std::io::stdout().lock();
            writeln!(out, "{END_MARKER}").expect("write end marker");
            out.flush().expect("flush end marker");
        }
        return None;
    }

    let tmp = tempfile::tempdir().expect("isolated explain capture tempdir");
    let rimz_home = tmp.path().join(".rimz");
    let project = tmp.path().join("rimz");
    let run_dir = tmp.path().join("run");
    let tmp_dir = tmp.path().join("tmp");
    for dir in [&rimz_home, &project, &run_dir, &tmp_dir] {
        std::fs::create_dir_all(dir).expect("create isolated explain dir");
    }
    let git_init = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&project)
        .status()
        .expect("git init isolated project");
    assert!(git_init.success(), "git init failed");

    let exe = std::env::current_exe().expect("test executable path");
    let mut cmd = Command::new(&exe);
    cmd.env_clear()
        .args(["--exact", test_name, "--nocapture"])
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", tmp.path())
        .env("RIMZ_HOME", &rimz_home)
        .env("XDG_RUNTIME_DIR", &run_dir)
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_DATA_HOME", tmp.path().join("data"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("TMPDIR", &tmp_dir)
        .env("SHELL", "/usr/bin/bash")
        .env("USER", "fixture")
        .env("LOGNAME", "fixture")
        .env("LANG", "C.UTF-8")
        .env("TERM", "xterm-256color")
        .env(PROJECT_ENV, &project)
        .env(WORKER_ENV, "1")
        .env("RIMZ_TEST_PALETTE_ISOLATED_HOME", "1");
    let output = cmd.output().expect("spawn isolated explain worker");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "isolated explain failed: status={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );

    let canonical_project = project.canonicalize().unwrap_or_else(|_| project.clone());
    let canonical_tmp = tmp
        .path()
        .canonicalize()
        .unwrap_or_else(|_| tmp.path().to_path_buf());
    let canonical_exe = exe.canonicalize().unwrap_or_else(|_| exe.clone());
    let resolved_ws = rimz::workspace::WorkspaceResolver::resolve_participant(&project, None)
        .expect("resolve isolated project workspace");

    let mut plans = Vec::with_capacity(invocations.len());
    let mut rest = stdout.as_ref();
    while let Some(pos) = rest.find(BEGIN_MARKER) {
        let after_begin = &rest[pos + BEGIN_MARKER.len()..];
        let end = after_begin
            .find(END_MARKER)
            .expect("end marker in worker stdout");
        let raw_json = after_begin[..end].trim();
        let normalized = raw_json
            .replace(&canonical_project.display().to_string(), "/workspace/rimz")
            .replace(&project.display().to_string(), "/workspace/rimz")
            .replace(&canonical_tmp.display().to_string(), "/home/fixture")
            .replace(&tmp.path().display().to_string(), "/home/fixture")
            .replace(&canonical_exe.display().to_string(), "/usr/local/bin/rimz")
            .replace(&exe.display().to_string(), "/usr/local/bin/rimz")
            .replace(&resolved_ws.session_name, "rimz-0000")
            .replace(resolved_ws.workspace_id.as_str(), "rimz-0000");
        let mut value: serde_json::Value =
            serde_json::from_str(&normalized).expect("captured explain output must be valid JSON");
        if let Some(obj) = value.as_object_mut() {
            obj.remove("env");
        }
        let plan: ExplainPlan = serde_json::from_value(value)
            .expect("normalized explain JSON must parse as ExplainPlan");
        plans.push(plan);
        rest = &after_begin[end + END_MARKER.len()..];
    }
    assert_eq!(plans.len(), invocations.len());
    Some(plans)
}

#[test]
fn plan_view_captured_explain_json_matches_isolated_home() {
    use super::plan::ExplainPlan;

    let test_name =
        std::any::type_name_of_val(&plan_view_captured_explain_json_matches_isolated_home)
            .split_once("::")
            .expect("crate prefix")
            .1;
    let Some(plans) = capture_isolated_explain_plans(
        test_name,
        |rimz_home| {
            let agents_dir = rimz_home.join("agents");
            std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");
            std::fs::write(
                rimz_home.join("config.toml"),
                "[agents]\nisolation = \"host\"\n\n[tiers]\nrouting = \"fallback\"\nintern = [\"luna\", \"haiku\"]\njunior = [\"sol\", \"sonnet\"]\nsenior = [\"opus\", \"astra\"]\nprincipal = [\"fable\"]\n",
            )
            .expect("write isolated config.toml");
            std::fs::write(
                agents_dir.join("brainstormer.md"),
                "---\ndescription: Brainstormer fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: auto-approve\n---\nTalk through the problem, arguing your own view until the user knows what they want and what to do next.\n",
            )
            .expect("write brainstormer.md");
        },
        &[&[
            "rimz",
            "agents",
            "explain",
            "brainstormer",
            "--model",
            "astra",
            "--json",
        ]],
    ) else {
        return;
    };

    let [live]: [ExplainPlan; 1] = plans.try_into().expect("one captured explain plan");
    let checked_in: ExplainPlan =
        serde_json::from_str(include_str!("fixtures/plan_view_explain.json"))
            .expect("checked-in fixtures/plan_view_explain.json must parse as ExplainPlan");
    assert_eq!(live, checked_in);
    assert!(!live.provider_argv.is_empty());
    assert!(!live.warnings.is_empty());
}

#[test]
fn plan_view_team_captured_explain_json_matches_isolated_home() {
    use super::plan::ExplainPlan;

    let test_name =
        std::any::type_name_of_val(&plan_view_team_captured_explain_json_matches_isolated_home)
            .split_once("::")
            .expect("crate prefix")
            .1;
    let Some(live) = capture_isolated_explain_plans(
        test_name,
        |rimz_home| {
            let agents_dir = rimz_home.join("agents");
            let teams_dir = rimz_home.join("teams");
            let acct_home = rimz_home.join("accounts/claude-hooloovoo");
            for dir in [&agents_dir, &teams_dir, &acct_home] {
                std::fs::create_dir_all(dir).expect("create isolated team explain dir");
            }
            std::fs::write(
                rimz_home.join("config.toml"),
                format!(
                    "[agents]\nisolation = \"host\"\n\n[tiers]\nrouting = \"fallback\"\nintern = [\"luna\", \"haiku\"]\njunior = [\"sol\", \"sonnet\"]\nsenior = [\"opus\", \"astra\"]\nprincipal = [\"fable\"]\n\n[accounts.claude.hooloovoo]\nhome = '{}'\n\n[accounts.use]\nclaude = \"hooloovoo\"\n",
                    acct_home.display()
                ),
            )
            .expect("write isolated config.toml");
            std::fs::write(
                agents_dir.join("coder.md"),
                "---\ndescription: Coder fixture.\nharness: claude\nmodel: fable\neffort: high\nmode: auto\n---\nImplement the change.\n",
            )
            .expect("write coder.md");
            std::fs::write(
                agents_dir.join("scout.md"),
                "---\ndescription: Scout fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: auto\n---\nExplore the codebase.\n",
            )
            .expect("write scout.md");
            std::fs::write(
                agents_dir.join("reviewer.md"),
                "---\ndescription: Reviewer fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: auto\n---\nReview the diff.\n",
            )
            .expect("write reviewer.md");
            std::fs::write(
                teams_dir.join("forge.md"),
                "---\ndescription: Forge fixture team.\nlayout: 'coder/scout,reviewer'\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: coder\n    owns: [Build]\n  - role: scout\n    profile: scout\n  - role: reviewer\n    profile: reviewer\n---\nForge team.\n",
            )
            .expect("write forge.md");
        },
        &[
            &["rimz", "agents", "explain", "forge.coder", "--json"],
            &["rimz", "agents", "explain", "forge.scout", "--json"],
            &["rimz", "agents", "explain", "forge.reviewer", "--json"],
        ],
    ) else {
        return;
    };

    let checked_in: Vec<ExplainPlan> =
        serde_json::from_str(include_str!("fixtures/plan_view_team_explain.json"))
            .expect("checked-in fixtures/plan_view_team_explain.json must parse");
    assert_eq!(live, checked_in);
    assert!(live.iter().all(|seat| !seat.provider_argv.is_empty()));
}

#[cfg(unix)]
#[test]
fn answer_channel_attaches_only_to_launch_child_and_not_non_launch_children() {
    let workspace = rimz::workspace::ResolvedWorkspace {
        workspace_id: rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/project")),
        session_name: "rimz-test".to_owned(),
        project_root: PathBuf::from("/project"),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Repo,
        worktree_root: PathBuf::from("/project"),
        worktree_branch: Some("main".to_owned()),
        mux_hint: None,
    };

    let non_launch = child_command(
        std::path::Path::new("/bin/sh"),
        &workspace,
        &["-c".to_owned(), "true".to_owned()],
    );
    let non_launch_envs: Vec<_> = non_launch.get_envs().collect();
    assert!(
        non_launch_envs.iter().any(|(key, val)| {
            *key == std::ffi::OsStr::new(rimz::launcher::answer_channel::LAUNCH_ANSWERS_ENV)
                && val.is_none()
        }),
        "child_command must explicitly remove RIMZ_LAUNCH_ANSWERS: {non_launch_envs:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let seen_env = dir.path().join("seen_env");
    let mut non_launch_probe = child_command(
        std::path::Path::new("/bin/sh"),
        &workspace,
        &[
            "-c".to_owned(),
            format!(
                "printf '%s' \"${{RIMZ_LAUNCH_ANSWERS:-unset}}\" > {:?}",
                seen_env
            ),
        ],
    );
    non_launch_probe.current_dir(dir.path());
    let status = non_launch_probe.status().expect("run non-launch probe");
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(&seen_env).unwrap(), "unset");

    let launch_marker = dir.path().join("launch_fd");
    let mut launch_probe = Command::new("/bin/sh");
    launch_probe.args([
        "-c",
        &format!(
            "if [ -n \"${{RIMZ_LAUNCH_ANSWERS:-}}\" ] && [ -S \"/proc/self/fd/$RIMZ_LAUNCH_ANSWERS\" ]; then \
               printf 'socket:%s' \"$RIMZ_LAUNCH_ANSWERS\" > {marker:?}; \
             else \
               printf 'missing:%s' \"${{RIMZ_LAUNCH_ANSWERS:-unset}}\" > {marker:?}; \
             fi",
            marker = launch_marker
        ),
    ]);
    let mut running =
        RunningLaunch::spawn_command(launch_probe, vec![]).expect("spawn launch probe");
    let deadline = Instant::now() + Duration::from_secs(5);
    while running.poll().is_none() {
        assert!(Instant::now() < deadline, "launch probe timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    let observed = std::fs::read_to_string(&launch_marker).unwrap();
    assert!(
        observed.starts_with("socket:"),
        "RunningLaunch must pass RIMZ_LAUNCH_ANSWERS with an open Unix socket fd, got {observed:?}"
    );
}

#[test]
fn exit_four_is_declined_and_exit_three_reads_as_ordinary_failure() {
    let declined_code = i32::from(rimz::launcher::LaunchOutcome::DECLINED_EXIT_CODE);
    assert_eq!(declined_code, 4);

    let mut state = launch_state(setup(), Some("/project"));
    let summary = state.current_launch_summary().expect("summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(declined_code),
        "rimz: warning: Launch aborted; nothing changed.\n".to_owned(),
    ));
    assert!(!state.closed, "exit 4 must keep the palette open");
    assert!(
        state.launch_failure().is_none(),
        "exit 4 must not enter LAUNCH FAILED"
    );
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "launch aborted; nothing changed".to_owned(),
        })
    );

    let dir = tempfile::tempdir().unwrap();
    let last_launch = dir.path().join("last-launch.json");
    let first = ["agents", "launch", "brainstormer"].map(str::to_owned);
    let second = ["agents", "launch", "reviewer"].map(str::to_owned);
    record_last_launch_if_succeeded(&last_launch, &first, &LaunchChildOutcome::Success);
    record_last_launch_if_succeeded(
        &last_launch,
        &second,
        &LaunchChildOutcome::from_exit(Some(declined_code), String::new()),
    );
    assert_eq!(
        read_last_launch(&last_launch).as_deref(),
        Some(first.as_slice()),
        "exit 4 must leave last-launch.json untouched"
    );

    let refusal_code = i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE);
    assert_eq!(refusal_code, 3);
    let mut exit3_state = launch_state(setup(), Some("/project"));
    let summary = exit3_state.current_launch_summary().expect("summary");
    exit3_state.begin_launch(summary);
    exit3_state.finish_launch(LaunchChildOutcome::from_exit(
        Some(refusal_code),
        "error: worktree `old-spike` is not RimZ-managed; rerun in a terminal to confirm entering it\n"
            .to_owned(),
    ));
    assert!(!exit3_state.closed);
    let failure = exit3_state
        .launch_failure()
        .expect("exit 3 must read as an ordinary launch failure");
    assert_eq!(failure.exit_code, Some(3));
    let notice = exit3_state.active_notice().expect("exit 3 failure notice");
    assert_eq!(notice.tone, NoticeTone::Alarm);
    assert!(notice.text.starts_with("launch failed:"), "{notice:?}");
    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut exit3_state,
        100,
        30,
        true,
    ));
    assert!(
        rendered.contains("LAUNCH FAILED · exit 3") && !rendered.contains("NEEDS AN ANSWER"),
        "exit 3 must render LAUNCH FAILED · exit 3, not NEEDS AN ANSWER:\n{rendered}"
    );
}

#[cfg(unix)]
#[test]
fn unmanaged_ask_never_proceeds_without_explicit_yes_key() {
    use rimz::launcher::Interaction;
    use rimz::launcher::answer_channel::{
        ChannelInteraction, ChildMessage, LaunchAsk, RecvStatus, pair,
    };

    struct SilentNotices;
    impl Interaction for SilentNotices {
        fn cross_repo(&mut self, _: &rimz::workspace::ResolvedWorkspace) -> anyhow::Result<bool> {
            Ok(false)
        }
        fn unmanaged_checkout(&mut self, _: &str, _: &std::path::Path) -> anyhow::Result<bool> {
            Ok(false)
        }
        fn notice(&mut self, _: rimz::launcher::Notice<'_>) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let recv_ask = |host: &mut rimz::launcher::answer_channel::AnswerHost| -> LaunchAsk {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match host.try_recv() {
                RecvStatus::Message(ChildMessage::Ask(ask)) => return ask,
                RecvStatus::Pending => {
                    assert!(Instant::now() < deadline, "timed out waiting for ask");
                    std::thread::sleep(Duration::from_millis(5));
                }
                other => panic!("expected Ask, got {other:?}"),
            }
        }
    };

    {
        let (mut host, channel) = pair().expect("socket pair");
        let handle = std::thread::spawn(move || {
            let mut interaction = ChannelInteraction::new(channel, SilentNotices);
            interaction
                .unmanaged_checkout("old-spike", std::path::Path::new("/workspace/old-spike"))
                .expect("unmanaged ask result")
        });
        let _ask = recv_ask(&mut host);
        drop(host);
        assert!(
            !handle.join().expect("join thread"),
            "dropping host must decline the ask"
        );
    }

    for (label, key_code, key_mods) in [
        ("n", KeyCode::Char('n'), KeyModifiers::NONE),
        ("esc", KeyCode::Esc, KeyModifiers::NONE),
        ("enter on default no", KeyCode::Enter, KeyModifiers::NONE),
        ("ctrl-c close", KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let (mut host, channel) = pair().expect("socket pair");
        let handle = std::thread::spawn(move || {
            let mut interaction = ChannelInteraction::new(channel, SilentNotices);
            interaction
                .unmanaged_checkout("old-spike", std::path::Path::new("/workspace/old-spike"))
                .expect("unmanaged ask result")
        });
        let ask = recv_ask(&mut host);
        let mut state = picker_test_state(None, FoldedHistory::default());
        type_text(&mut state, "brain -w old-spike");
        let args = state.selected_action().expect("launch action").args;
        let summary = state.current_launch_summary().expect("summary");
        state.begin_launch(summary);
        state.open_launch_ask(ask, &args);
        assert!(
            state.launch_ask().is_some(),
            "{label}: ask state must be open"
        );

        for (noise_code, noise_mods) in [
            (KeyCode::Char('a'), KeyModifiers::NONE),
            (KeyCode::Char(' '), KeyModifiers::NONE),
            (KeyCode::Char('Y'), KeyModifiers::SHIFT),
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::Backspace, KeyModifiers::NONE),
        ] {
            let outcome = state.handle_key(noise_code, noise_mods, 10);
            assert_eq!(
                outcome,
                KeyOutcome::Continue,
                "{label}: non-answer key {noise_code:?} must not answer"
            );
            assert!(
                state.launch_ask().is_some(),
                "{label}: non-answer key must keep ask open"
            );
        }

        let outcome = state.handle_key(key_code, key_mods, 10);
        match outcome {
            KeyOutcome::AnswerLaunch(false) => {
                host.send_answer(false).expect("send false");
            }
            KeyOutcome::Close => {
                drop(host);
            }
            other => panic!("{label}: expected decline or close, got {other:?}"),
        }
        assert!(
            !handle.join().expect("join thread"),
            "{label}: unmanaged ask must end in decline"
        );
    }
}

#[cfg(unix)]
#[test]
fn launch_ask_navigation_yes_no_and_rendering_at_large_and_small() {
    use rimz::launcher::answer_channel::{ChildMessage, LaunchAsk, RecvStatus, pair};

    let replay_ask = |state: &mut PaletteState, ask: LaunchAsk| {
        let args = state.selected_action().expect("launch action").args;
        let summary = state.current_launch_summary().expect("summary");
        state.begin_launch(summary);
        let (mut host, mut channel) = pair().expect("socket pair");
        let ask_for_thread = ask.clone();
        let writer = std::thread::spawn(move || {
            let _ = channel.ask(&ask_for_thread);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let received = loop {
            match host.try_recv() {
                RecvStatus::Message(ChildMessage::Ask(msg)) => break msg,
                RecvStatus::Pending => {
                    assert!(Instant::now() < deadline, "ask recv timeout");
                    std::thread::sleep(Duration::from_millis(5));
                }
                other => panic!("expected Ask, got {other:?}"),
            }
        };
        drop(host);
        let _ = writer.join();
        state.open_launch_ask(received, &args);
    };

    let mut state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut state, "brain -w old-spike");
    let unmanaged = LaunchAsk::UnmanagedCheckout {
        text: rimz::launcher::checkout::unmanaged_checkout_prompt(
            "old-spike",
            std::path::Path::new("/workspace/old-spike"),
        ),
        name: "old-spike".to_owned(),
        path: "/workspace/old-spike".to_owned(),
    };
    replay_ask(&mut state, unmanaged.clone());

    assert!(
        state
            .takeover()
            .is_some_and(|takeover| !takeover.is_full_width()),
        "LaunchAsk takeover must not be full width"
    );

    let large = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        large.contains("THE LAUNCH ASKS")
            && large.contains("Worktree `old-spike` at")
            && large.contains("▶  no, back to the form")
            && large.contains("yes, enter old-spike")
            && large.contains("brainstormer · claude")
            && large.contains("⚠ brainstormer is waiting on your answer; nothing has changed yet")
            && large.contains("$ rimz agents launch brainstormer -w old-spike")
            && large.contains("⏎ choose  y yes  n no")
            && !large.contains('█'),
        "large LaunchAsk frame wrong:\n{large}"
    );

    let small = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        small.contains("THE LAUNCH ASKS")
            && small.contains("▶  no, back to the form")
            && small.contains("yes, enter old-spike")
            && small.contains("⚠ waiting on your answer; nothing has changed yet")
            && !small.contains('│'),
        "small LaunchAsk frame wrong:\n{small}"
    );

    for (down_code, down_mods) in [
        (KeyCode::Down, KeyModifiers::NONE),
        (KeyCode::Char('j'), KeyModifiers::NONE),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
        (KeyCode::Char('n'), KeyModifiers::CONTROL),
    ] {
        state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
        assert_eq!(state.launch_ask().expect("ask").selected, 0);
        assert_eq!(
            state.handle_key(down_code, down_mods, 10),
            KeyOutcome::Continue
        );
        assert_eq!(state.launch_ask().expect("ask").selected, 1);
    }
    for (up_code, up_mods) in [
        (KeyCode::Up, KeyModifiers::NONE),
        (KeyCode::Char('k'), KeyModifiers::NONE),
        (KeyCode::Char('k'), KeyModifiers::CONTROL),
        (KeyCode::Char('p'), KeyModifiers::CONTROL),
    ] {
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
        assert_eq!(state.launch_ask().expect("ask").selected, 1);
        assert_eq!(state.handle_key(up_code, up_mods, 10), KeyOutcome::Continue);
        assert_eq!(state.launch_ask().expect("ask").selected, 0);
    }

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(true)
    );
    assert!(state.launch_ask().is_none());
    assert!(
        state.is_launching(),
        "accepting an ask must keep the launching spinner active"
    );
    let spinner_footer = footer_row(&mut state, 100, 30);
    assert!(
        spinner_footer.contains("launching brainstormer"),
        "spinner must return after yes: {spinner_footer:?}"
    );

    let mut yes_key_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut yes_key_state, "brain -w old-spike");
    replay_ask(&mut yes_key_state, unmanaged.clone());
    assert_eq!(
        yes_key_state.handle_key(KeyCode::Char('y'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(true)
    );
    assert!(yes_key_state.launch_ask().is_none());
    assert!(yes_key_state.is_launching());

    let mut no_key_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut no_key_state, "brain -w old-spike");
    replay_ask(&mut no_key_state, unmanaged);
    assert_eq!(
        no_key_state.handle_key(KeyCode::Char('n'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(false)
    );
    assert!(no_key_state.launch_ask().is_none());
    assert!(!no_key_state.is_launching());
    assert_eq!(
        no_key_state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "launch aborted; nothing changed".to_owned(),
        })
    );

    let mut cross_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut cross_state, "brain -w docs-pass");
    replay_ask(
        &mut cross_state,
        LaunchAsk::CrossRepo {
            text: "The room root (/project) and current Git root (/other) differ.".to_owned(),
            room_root: "/project".to_owned(),
            git_root: "/other".to_owned(),
        },
    );
    let cross_rendered = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut cross_state,
        100,
        30,
        true,
    ));
    assert!(
        cross_rendered.contains("THE LAUNCH ASKS")
            && cross_rendered.contains("yes, create it at the Git root"),
        "cross-repo ask must show git-root yes row:\n{cross_rendered}"
    );
}

#[test]
fn launch_ask_guards_y_against_bursts_settle_window_and_y_leading_paste() {
    use rimz::launcher::answer_channel::LaunchAsk;

    let open_ask_at = |opened_at: Instant| {
        let mut state = picker_test_state(None, FoldedHistory::default());
        type_text(&mut state, "brain -w old-spike");
        let summary = state.current_launch_summary().expect("summary");
        let args = state.selected_action().expect("action").args;
        state.begin_launch(summary);
        state.open_launch_ask_at(
            LaunchAsk::UnmanagedCheckout {
                text: "old-spike is not managed by RimZ.\nEnter it anyway?".to_owned(),
                name: "old-spike".to_owned(),
                path: "/workspace/old-spike".to_owned(),
            },
            &args,
            Some(opened_at),
        );
        state
    };

    let t0 = Instant::now();
    let after_settle = t0 + ASK_SETTLE_WINDOW + Duration::from_millis(50);

    let mut burst_my = open_ask_at(t0);
    assert_eq!(
        burst_my.handle_key_at(
            KeyCode::Char('m'),
            KeyModifiers::NONE,
            10,
            Some(after_settle)
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        burst_my.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(after_settle + Duration::from_millis(2)),
        ),
        KeyOutcome::Continue,
        "y inside a key burst must not accept"
    );
    assert!(burst_my.launch_ask().is_some());
    assert!(!burst_my.tick_launch_ask(after_settle + Duration::from_millis(50)));
    assert!(burst_my.launch_ask().is_some());

    let mut early_y = open_ask_at(t0);
    assert_eq!(
        early_y.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(t0 + ASK_SETTLE_WINDOW - Duration::from_millis(1)),
        ),
        KeyOutcome::Continue,
        "y inside the settle window must not accept"
    );
    assert!(early_y.launch_ask().is_some());
    assert!(!early_y.tick_launch_ask(after_settle));
    assert!(early_y.launch_ask().is_some());

    let mut early_enter_yes = open_ask_at(t0);
    assert_eq!(
        early_enter_yes.handle_key_at(
            KeyCode::Down,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(40)),
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        early_enter_yes.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(80)),
        ),
        KeyOutcome::Continue,
        "Enter on yes inside the settle window must not accept"
    );
    assert!(early_enter_yes.launch_ask().is_some());
    assert_eq!(
        early_enter_yes.handle_key_at(
            KeyCode::Char('n'),
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(90)),
        ),
        KeyOutcome::AnswerLaunch(false),
        "n inside the settle window must still decline immediately"
    );

    let mut y_paste = open_ask_at(t0);
    assert_eq!(
        y_paste.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(after_settle)
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        y_paste.handle_key_at(
            KeyCode::Char('e'),
            KeyModifiers::NONE,
            10,
            Some(after_settle + Duration::from_millis(2)),
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        y_paste.handle_key_at(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
            10,
            Some(after_settle + Duration::from_millis(4)),
        ),
        KeyOutcome::Continue
    );
    assert!(!y_paste.tick_launch_ask(after_settle + Duration::from_millis(50)));
    assert!(
        y_paste.launch_ask().is_some(),
        "paste starting with y must leave the ask open"
    );

    let mut y_enter_paste = open_ask_at(t0);
    assert_eq!(
        y_enter_paste.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(after_settle)
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        y_enter_paste.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(after_settle + Duration::from_millis(2)),
        ),
        KeyOutcome::Continue
    );
    assert!(!y_enter_paste.tick_launch_ask(after_settle + Duration::from_millis(50)));
    assert!(
        y_enter_paste.launch_ask().is_some(),
        "paste of y followed by Enter must leave the ask open"
    );

    let mut lone_y = open_ask_at(t0);
    assert_eq!(
        lone_y.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(after_settle)
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        lone_y.launch_ask_deadline(after_settle),
        Some(PASTE_BURST_WINDOW)
    );
    assert!(!lone_y.tick_launch_ask(after_settle + PASTE_BURST_WINDOW - Duration::from_millis(1)));
    assert!(lone_y.launch_ask().is_some());
    assert!(
        lone_y.tick_launch_ask(after_settle + PASTE_BURST_WINDOW),
        "lone y after settle window must accept once the burst interval passes"
    );
    assert!(lone_y.launch_ask().is_none());
    assert!(lone_y.is_launching());

    let mut y_then_n = open_ask_at(t0);
    assert_eq!(
        y_then_n.handle_key_at(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            10,
            Some(after_settle)
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        y_then_n.handle_key_at(
            KeyCode::Char('n'),
            KeyModifiers::NONE,
            10,
            Some(after_settle + Duration::from_millis(3)),
        ),
        KeyOutcome::AnswerLaunch(false)
    );
    assert!(!y_then_n.tick_launch_ask(after_settle + Duration::from_millis(50)));
}

#[cfg(unix)]
#[test]
fn work_in_progress_refusal_vs_plain_exit_one_and_actions() {
    use rimz::launcher::answer_channel::LaunchRefusal;

    let mut plain_fail = picker_test_state(None, FoldedHistory::default());
    type_text(&mut plain_fail, "brain -w stage-file");
    let summary = plain_fail.current_launch_summary().expect("summary");
    plain_fail.begin_launch(summary);
    plain_fail.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        "error: boom\n".to_owned(),
        None,
    ));
    assert!(plain_fail.launch_failure().is_some());
    assert!(plain_fail.launch_refused().is_none());

    let refusal_no_resume = fixtures::replay_channel_refusal(LaunchRefusal::WorkInProgress {
        name: "stage-file".to_owned(),
        facts: vec![
            "worktree `stage-file`: created 7d ago".to_owned(),
            "last agent activity: 7d ago".to_owned(),
            "2 uncommitted file(s); not landed (3 commits ahead of main)".to_owned(),
        ],
        existing: vec![
            "rimz".to_owned(),
            "agents".to_owned(),
            "brainstormer".to_owned(),
            "-w".to_owned(),
            "stage-file".to_owned(),
            "--existing".to_owned(),
        ],
        resume: None,
    });

    let mut state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut state, "brain -w stage-file");
    let summary = state.current_launch_summary().expect("summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        "error: worktree `stage-file` has work in progress\n".to_owned(),
        Some(refusal_no_resume.clone()),
    ));

    assert!(state.launch_failure().is_none());
    assert!(state.launch_refused().is_some());
    assert!(
        state
            .takeover()
            .is_some_and(|takeover| !takeover.is_full_width())
    );
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: "stage-file has work in progress; the launch refused".to_owned(),
        })
    );

    let back_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        back_frame.contains("THE LAUNCH REFUSED")
            && back_frame.contains("worktree `stage-file` has work in progress.")
            && back_frame.contains("created 7d ago")
            && back_frame.contains("▶  back to the form")
            && back_frame.contains("launch fresh in stage-file anyway")
            && back_frame.contains("--existing")
            && back_frame.contains("nothing to run")
            && back_frame.contains("⏎ back  esc back")
            && back_frame.contains("brainstormer · claude"),
        "refused frame on back row wrong:\n{back_frame}"
    );

    let mut esc_state = state.clone();
    assert_eq!(
        esc_state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(esc_state.launch_refused().is_none());

    let mut back_enter = state.clone();
    assert_eq!(
        back_enter.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(back_enter.launch_refused().is_none());

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let retry_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        retry_frame.contains("$ rimz agents launch brainstormer -w stage-file --existing")
            && retry_frame.contains("⏎ launch fresh  esc back"),
        "refused frame on retry row wrong:\n{retry_frame}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    assert!(state.launch_refused().is_none());
    assert_eq!(state.query, "+brain -w stage-file --existing");
    let action = state.selected_action().expect("retry action");
    assert!(
        action.args.iter().any(|arg| arg == "--existing"),
        "retry action must carry --existing: {:?}",
        action.args
    );

    assert_eq!(
        add_existing_to_query("brain -w stage-file", "stage-file"),
        "brain -w stage-file --existing"
    );
    assert_eq!(
        add_existing_to_query("brain -w stage-file --from-trunk --bg", "stage-file"),
        "brain -w stage-file --existing --bg"
    );
    assert_eq!(
        add_existing_to_query("brain --model opus", "stage-file"),
        "brain --model opus -w stage-file --existing"
    );
    assert_eq!(
        add_existing_to_query("brain -w stage-file --existing", "stage-file"),
        "brain -w stage-file --existing"
    );
    assert_eq!(
        add_existing_to_query("brain -w stage-file -- --existing", "stage-file"),
        "brain -w stage-file --existing -- --existing"
    );
    assert_eq!(
        add_existing_to_query("", "stage-file"),
        "-w stage-file --existing"
    );

    let team_refusal = fixtures::replay_channel_refusal(LaunchRefusal::WorkInProgress {
        name: "stage-file".to_owned(),
        facts: vec!["created 7d ago".to_owned()],
        existing: vec![
            "rimz".to_owned(),
            "teams".to_owned(),
            "forge#stage-file".to_owned(),
            "--existing".to_owned(),
        ],
        resume: Some(vec![
            "rimz".to_owned(),
            "teams".to_owned(),
            "resume".to_owned(),
            "forge#stage-file".to_owned(),
        ]),
    });
    let mut team_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut team_state, "brain -w stage-file");
    let summary = team_state.current_launch_summary().expect("summary");
    team_state.begin_launch(summary);
    team_state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(team_refusal),
    ));
    team_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let team_frame = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut team_state,
        100,
        30,
        true,
    ));
    assert!(
        team_frame.contains("▶  resume forge#stage-file")
            && team_frame.contains("teams resume")
            && team_frame.contains("$ rimz teams resume forge#stage-file")
            && team_frame.contains("⏎ resume  esc back"),
        "team resume refusal frame wrong:\n{team_frame}"
    );
    match team_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10) {
        KeyOutcome::ResumeLaunch(pending) => {
            assert_eq!(
                pending.single_args().unwrap(),
                &[
                    "teams".to_owned(),
                    "resume".to_owned(),
                    "forge#stage-file".to_owned()
                ]
            );
        }
        other => panic!("expected ResumeLaunch, got {other:?}"),
    }
    assert!(team_state.launch_refused().is_none());

    let agent_refusal = fixtures::replay_channel_refusal(LaunchRefusal::WorkInProgress {
        name: "stage-file".to_owned(),
        facts: vec!["created 7d ago".to_owned()],
        existing: vec![
            "rimz".to_owned(),
            "agents".to_owned(),
            "brainstormer".to_owned(),
            "-w".to_owned(),
            "stage-file".to_owned(),
            "--existing".to_owned(),
        ],
        resume: Some(vec![
            "rimz".to_owned(),
            "agents".to_owned(),
            "brainstormer".to_owned(),
            "-w".to_owned(),
            "stage-file".to_owned(),
            "--continue".to_owned(),
        ]),
    });
    let mut agent_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut agent_state, "brain -w stage-file");
    let summary = agent_state.current_launch_summary().expect("summary");
    agent_state.begin_launch(summary);
    agent_state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(agent_refusal),
    ));
    agent_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let agent_frame = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut agent_state,
        100,
        30,
        true,
    ));
    assert!(
        agent_frame.contains("▶  resume brainstormer")
            && agent_frame.contains("--continue")
            && agent_frame.contains("$ rimz agents brainstormer -w stage-file --continue"),
        "agent resume refusal frame wrong:\n{agent_frame}"
    );
    match agent_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10) {
        KeyOutcome::ResumeLaunch(pending) => {
            assert_eq!(
                pending.single_args().unwrap(),
                &[
                    "agents".to_owned(),
                    "brainstormer".to_owned(),
                    "-w".to_owned(),
                    "stage-file".to_owned(),
                    "--continue".to_owned(),
                ]
            );
        }
        other => panic!("expected ResumeLaunch, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn loop_driver_poll_launch_handles_ask_decline_refusal_and_resume_repeat_rule() {
    use rimz::launcher::answer_channel::{ChildMessage, LaunchAsk, LaunchRefusal};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let ask_json = serde_json::to_string(&ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
        text: "Worktree `old-spike` is not RimZ-managed.".to_owned(),
        name: "old-spike".to_owned(),
        path: "/workspace/old-spike".to_owned(),
    }))
    .unwrap();

    let spawn_ask_script = || {
        let mut cmd = Command::new("/bin/sh");
        cmd.env("ASK_JSON", &ask_json).args([
            "-c",
            "fd=$RIMZ_LAUNCH_ANSWERS; \
             printf '%s\\n' \"$ASK_JSON\" >&\"$fd\"; \
             IFS= read -r reply <&\"$fd\"; \
             case \"$reply\" in *true*) exit 0 ;; *) exit 4 ;; esac",
        ]);
        cmd
    };

    let mut driver = LoopDriver::new(false, Instant::now());
    let mut state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut state, "brain -w old-spike");
    let args = state.selected_action().expect("action").args;
    let summary = state.current_launch_summary().expect("summary");
    state.begin_launch(summary);
    let mut running =
        Some(RunningLaunch::spawn_command(spawn_ask_script(), args.clone()).expect("spawn ask"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.launch_ask().is_none() {
        assert!(Instant::now() < deadline, "timed out waiting for ask");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        state.handle_key(KeyCode::Char('n'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(false)
    );
    if let Some(child) = running.as_mut() {
        child.mark_declining();
        child.send_answer(false).expect("send false");
    }
    while running.is_some() {
        assert!(Instant::now() < deadline, "declined child timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state.closed);
    assert!(read_last_launch(&last_launch).is_none());
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "launch aborted; nothing changed".to_owned(),
        })
    );

    let summary = state.current_launch_summary().expect("summary");
    state.begin_launch(summary);
    let mut running =
        Some(RunningLaunch::spawn_command(spawn_ask_script(), args.clone()).expect("spawn ask"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.launch_ask().is_none() {
        assert!(Instant::now() < deadline, "timed out waiting for ask 2");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        state.handle_key(KeyCode::Char('y'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(true)
    );
    if let Some(child) = running.as_mut() {
        child.send_answer(true).expect("send true");
    }
    while running.is_some() {
        assert!(Instant::now() < deadline, "accepted child timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(state.closed);
    assert_eq!(
        read_last_launch(&last_launch).as_deref(),
        Some(args.as_slice())
    );

    let resume_last = tmp.path().join("resume-last.json");
    let mut resume_state = picker_test_state(None, FoldedHistory::default());
    let summary = resume_state.current_launch_summary().expect("summary");
    resume_state.begin_launch(summary);
    let mut resume_cmd = Command::new("/bin/sh");
    resume_cmd.args(["-c", "exit 0"]);
    let mut resume_running = Some(
        RunningLaunch::spawn_command_with_record(
            resume_cmd,
            vec!["teams".into(), "resume".into(), "forge#stage-file".into()],
            false,
        )
        .expect("spawn resume"),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while resume_running.is_some() {
        assert!(Instant::now() < deadline, "resume child timed out");
        driver.poll_launch(&mut resume_running, &resume_last, &mut resume_state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(resume_state.closed, "resume exit 0 must close palette");
    assert!(
        read_last_launch(&resume_last).is_none(),
        "resume run must not write last-launch.json"
    );

    let refusal_json =
        serde_json::to_string(&ChildMessage::Refused(LaunchRefusal::WorkInProgress {
            name: "stage-file".to_owned(),
            facts: vec!["created 7d ago".to_owned()],
            existing: vec![
                "rimz".to_owned(),
                "agents".to_owned(),
                "brainstormer".to_owned(),
                "-w".to_owned(),
                "stage-file".to_owned(),
                "--existing".to_owned(),
            ],
            resume: None,
        }))
        .unwrap();
    let mut refused_state = picker_test_state(None, FoldedHistory::default());
    let summary = refused_state.current_launch_summary().expect("summary");
    refused_state.begin_launch(summary);
    let mut refused_cmd = Command::new("/bin/sh");
    refused_cmd.env("REFUSAL_JSON", &refusal_json).args([
        "-c",
        "fd=$RIMZ_LAUNCH_ANSWERS; printf '%s\\n' \"$REFUSAL_JSON\" >&\"$fd\"; exit 1",
    ]);
    let mut refused_running =
        Some(RunningLaunch::spawn_command(refused_cmd, args).expect("spawn refused child"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while refused_running.is_some() {
        assert!(Instant::now() < deadline, "refused child timed out");
        driver.poll_launch(&mut refused_running, &resume_last, &mut refused_state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!refused_state.closed);
    assert!(refused_state.launch_refused().is_some());
    assert!(refused_state.launch_failure().is_none());
}

#[test]
fn preview_unset_mode_and_fast_show_faint_default_source() {
    use std::time::Instant;

    use ratatui::style::Color;
    use rimz::agents::definition::PermissionMode;
    use rimz::config::ThemeConfig;
    use rimz::harness::spec::TuningSource;
    use rimz::theme::Palette;

    use crate::cli::agents_cmd::draft::{PreviewFast, PreviewFastState, PreviewMode};
    use crate::cli::render::tui_color;

    let config = ThemeConfig::default();
    let palette = Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let faint = tui_color(palette.faint);
    let muted = tui_color(palette.muted);
    assert_ne!(faint, muted);

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    let req = state.preview_request_needed().expect("req");
    let mut preview = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    preview.mode = Some(PreviewMode {
        requested: PermissionMode::AutoApprove,
        effective: PermissionMode::AutoApprove,
        source: None,
    });
    preview.fast = Some(PreviewFast {
        state: PreviewFastState::Off,
        source: None,
    });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: Instant::now(),
    });

    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("draft");
    let mode_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.label() == "mode")
        .expect("mode row");
    assert_eq!(mode_row.mark.as_deref(), Some("default"));
    assert!(mode_row.mark_faint);
    let fast_row = draft
        .form
        .rows
        .iter()
        .find(|row| row.label() == "fast")
        .expect("fast row");
    assert_eq!(fast_row.mark.as_deref(), Some("default"));
    assert!(fast_row.mark_faint);

    for (width, height) in [(80u16, 24u16), (100u16, 30u16)] {
        let colour = fixtures::render_state_buffer(&mut state, width, height, false);
        let text = fixtures::buffer_text(&colour);
        for (label, value) in [("mode", "auto-approve"), ("fast", "off")] {
            let y = (0..height)
                .find(|&row| {
                    let line: String = (0..width).map(|x| colour[(x, row)].symbol()).collect();
                    line.contains(label) && line.contains(value)
                })
                .unwrap_or_else(|| panic!("missing {label} row at {width}x{height}:\n{text}"));
            let line: String = (0..width).map(|x| colour[(x, y)].symbol()).collect();
            let byte_idx = line.rfind("default").unwrap_or_else(|| {
                panic!("{label} row must show default at {width}x{height}: {line:?}")
            });
            let mark_x = line[..byte_idx].chars().count() as u16;
            assert_eq!(
                colour[(mark_x, y)].fg,
                faint,
                "{label} default mark must use faint at {width}x{height}"
            );
        }

        let plain = fixtures::render_state_buffer(&mut state, width, height, true);
        assert!(
            plain
                .content
                .iter()
                .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset)
        );
    }

    let mut preview_on = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    preview_on.fast = Some(PreviewFast {
        state: PreviewFastState::On,
        source: None,
    });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(preview_on),
        resolved_at: Instant::now(),
    });
    let entries = state.entries();
    let draft_on = state.resolve_new_draft(&entries).expect("draft_on");
    let fast_on = draft_on
        .form
        .rows
        .iter()
        .find(|row| row.label() == "fast")
        .expect("fast row");
    assert_eq!(fast_on.mark.as_deref(), Some("default"));
    assert!(fast_on.mark_faint);

    let mut preview_unsup =
        fixtures::minimal_resolution_preview("antigravity", Some("neon"), Some("high"));
    preview_unsup.mode = Some(PreviewMode {
        requested: PermissionMode::Auto,
        effective: PermissionMode::Auto,
        source: Some(TuningSource::Profile("brainstormer".to_owned())),
    });
    preview_unsup.fast = Some(PreviewFast {
        state: PreviewFastState::Unsupported,
        source: None,
    });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(preview_unsup),
        resolved_at: Instant::now(),
    });
    let entries = state.entries();
    let draft_unsup = state.resolve_new_draft(&entries).expect("draft_unsup");
    let mode_cfg = draft_unsup
        .form
        .rows
        .iter()
        .find(|row| row.label() == "mode")
        .expect("mode row");
    assert_eq!(mode_cfg.mark.as_deref(), Some("profile"));
    assert!(!mode_cfg.mark_faint);
    let fast_unsup = draft_unsup
        .form
        .rows
        .iter()
        .find(|row| row.label() == "fast")
        .expect("fast row");
    assert_eq!(fast_unsup.mark, None);
    assert!(!fast_unsup.mark_faint);

    let colour_cfg = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let mode_y = (0..30u16)
        .find(|&row| {
            let line: String = (0..100u16).map(|x| colour_cfg[(x, row)].symbol()).collect();
            line.contains("mode") && line.contains("auto")
        })
        .expect("configured mode row");
    let mode_line: String = (0..100u16)
        .map(|x| colour_cfg[(x, mode_y)].symbol())
        .collect();
    let prof_x = mode_line[..mode_line.rfind("profile").expect("profile mark")]
        .chars()
        .count() as u16;
    assert_eq!(colour_cfg[(prof_x, mode_y)].fg, muted);
}

#[test]
fn preview_error_keeps_still_launches_tail_at_60_cols_and_shows_detail() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::plan::{ExplainChildOutcome, RunningExplain};

    let mut long_err = picker_test_state(None, FoldedHistory::default());
    press_text(&mut long_err, "brain");
    let req = long_err.preview_request_needed().expect("req");
    long_err.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::Failed {
            reason: "account cache unreadable because the shared cache path failed decoding with an unexpected token"
                .to_owned(),
            detail: None,
        },
        resolved_at: Instant::now(),
    });
    let narrow = fixtures::buffer_text(&fixtures::render_state_buffer(&mut long_err, 60, 16, true));
    let narrow_notice = narrow.lines().nth(14).expect("row 14 notice").trim_end();
    assert!(
        narrow_notice.contains("⚠ preview failed:")
            && narrow_notice.contains('…')
            && narrow_notice.ends_with(" · ⏎ still launches"),
        "60-col preview error notice must truncate reason and keep tail:\n{narrow}"
    );
    let wide_no_detail =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut long_err, 100, 30, true));
    assert!(
        !wide_no_detail.contains("PREVIEW FAILED"),
        "preview error without detail must not draw empty PREVIEW FAILED block:\n{wide_no_detail}"
    );
    assert!(
        !wide_no_detail.contains("^o plan"),
        "preview error footer must keep omitting ^o plan:\n{wide_no_detail}"
    );

    let mut err_state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut err_state, "brain");
    let req_err = err_state.preview_request_needed().expect("req_err");
    err_state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_err.key,
        seat: None,
        outcome: PreviewOutcome::Failed {
            reason: "account cache unreadable".to_owned(),
            detail: Some(
                "parsing account cache `run/rimz/shared/accounts.json`: key must be a string at line 1 column 2"
                    .to_owned(),
            ),
        },
        resolved_at: Instant::now(),
    });
    let wide = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut err_state,
        100,
        30,
        true,
    ));
    let wide_notice = wide.lines().nth(28).expect("row 28 notice");
    assert!(
        wide_notice.contains("⚠ preview failed: account cache unreadable · ⏎ still launches"),
        "100-col preview_error notice must use middle dot and short reason:\n{wide}"
    );
    assert!(
        wide.contains("PREVIEW FAILED")
            && wide.contains("run/rimz/shared/accounts.json")
            && wide.contains("must be a string"),
        "100-col preview_error details pane must show PREVIEW FAILED and cache path detail:\n{wide}"
    );

    let t0 = Instant::now();
    assert!(
        err_state.open_plan_view(t0).is_some(),
        "plan view must open from preview-error state"
    );
    err_state.set_plan_error_for_test("account cache unreadable".to_owned(), None);
    let plan_err_buf = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut err_state,
        100,
        30,
        true,
    ));
    assert!(
        plan_err_buf.contains("✗ explain failed: account cache unreadable")
            && plan_err_buf.contains("run/rimz/shared/accounts.json"),
        "plan view error state opened from preview error must show failure detail:\n{plan_err_buf}"
    );

    let mut multi_cmd = Command::new("/bin/sh");
    multi_cmd.args([
        "-c",
        "printf 'Error: account cache unreadable\\n\\nCaused by:\\n    0: parsing account cache /tmp/accounts.json\\n    1: key must be a string\\n' >&2; exit 1",
    ]);
    let mut child = RunningExplain::spawn_command(multi_cmd).expect("spawn multi-line explain");
    let deadline = Instant::now() + Duration::from_secs(5);
    let outcome = loop {
        if let Some(outcome) = child.poll() {
            break outcome;
        }
        assert!(Instant::now() < deadline, "explain child timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(outcome, ExplainChildOutcome::Failed { .. }));
    let mut plan_state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut plan_state, "brain");
    let _ = plan_state.open_plan_view(t0).expect("open plan");
    assert!(plan_state.apply_explain_outcome(outcome, t0));
    let multi_buf = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut plan_state,
        100,
        30,
        true,
    ));
    assert!(
        multi_buf.contains("✗ explain failed: account cache unreadable")
            && multi_buf.contains("/tmp/accounts.json")
            && multi_buf.contains("key must be a string"),
        "plan view error state must render multi-line explain stderr detail:\n{multi_buf}"
    );
}

#[test]
fn preview_worker_uses_injected_clock_for_account_ttl_and_rate_limit_reset() {
    const CASE_ENV: &str = "RIMZ_PALETTE_WORKER_INJECTED_CLOCK";
    let test_name = "cli::palette::tests::preview_worker_uses_injected_clock_for_account_ttl_and_rate_limit_reset";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use jiff::SignedDuration;
    use rimz::agents::account::{
        AccountProbeError, AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache,
        RecordedLogin,
    };
    use rimz::agents::{AgentRateLimits, RateLimitWindow, RateLimitWindowScope, TierSkipReason};
    use rimz::config::MachineConfig;
    use rimz::harness::plan::CachedAccountStatus;
    use rimz::ids::{AgentKind, LoginKey, WorkspaceId};
    use rimz::{RuntimePaths, StatePaths};

    let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
    let agents_dir = rimz_home.join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("brainstormer.md"),
        "---\ndescription: Brainstormer.\nharness: claude\nmodel: opus\neffort: high\n---\nBody.\n",
    )
    .unwrap();
    let mut machine: MachineConfig =
        toml::from_str("[tiers]\nsenior = ['opus', 'astra']\n").expect("machine config");
    machine.agents.profiles.0.insert(
        "brainstormer".to_owned(),
        toml::from_str(
            "agent = 'claude'\nmodel = 'opus'\neffort = 'high'\ndescription = 'Brainstormer.'",
        )
        .unwrap(),
    );
    let machine = Arc::new(machine);

    let dir = tempfile::tempdir().unwrap();
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime_paths = RuntimePaths::under(ws.clone(), dir.path()).unwrap();
    let state_paths = StatePaths::under(ws, dir.path()).unwrap();
    runtime_paths.ensure_dirs().unwrap();

    let base_now = fixtures::fixture_now();
    let probed_at = base_now
        .checked_sub(SignedDuration::from_mins(3))
        .expect("probed timestamp");
    let probed_ms = u64::try_from(probed_at.as_millisecond()).expect("non-negative ms");
    let codex_default = LoginKey::default_for(AgentKind::new_unchecked("codex"));
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime_paths.shared_accounts_path(),
        &AccountsCache {
            logins: [(
                codex_default,
                ProviderRecord {
                    probed_at_ms: probed_ms,
                    ok: false,
                    consecutive_failures: 1,
                    probe_error: Some(AccountProbeError::SpawnFailed),
                    login: Some(RecordedLogin::LoggedOut),
                    login_at_ms: Some(probed_ms),
                    ..Default::default()
                },
            )]
            .into(),
        },
    )
    .unwrap();

    let reset_at = base_now
        .checked_add(SignedDuration::from_hours(1))
        .expect("reset timestamp");
    let claude_default = LoginKey::default_for(AgentKind::new_unchecked("claude"));
    rimz::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime_paths),
        &RateLimitsCache {
            entries: [(
                claude_default.into(),
                RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![RateLimitWindow {
                            scope: Some(RateLimitWindowScope {
                                id: "model:opus".to_owned(),
                                label: "opus".to_owned(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(reset_at),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();

    let run_worker = |query: &str, now: jiff::Timestamp| -> super::new_draft::PreviewOutcome {
        let mut worker = super::new_draft::PreviewWorker::new();
        worker.set_env(Arc::new(super::new_draft::PreviewEnv {
            machine: Arc::clone(&machine),
            project_root: dir.path().to_path_buf(),
            repo_root: Some(dir.path().to_path_buf()),
            runtime_paths: runtime_paths.clone(),
            state_paths: state_paths.clone(),
            now: Some(now),
        }));
        let mut state = picker_test_state(None, FoldedHistory::default());
        press_text(&mut state, query);
        let req = state.preview_request_needed().expect("req");
        let t0 = Instant::now();
        state.sync_preview_key(Some(req.key.clone()), t0);
        worker.request_immediate(req);
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() || state.current_preview().is_none() {
            worker.poll(&mut state);
            assert!(Instant::now() < deadline, "preview worker timed out");
            std::thread::yield_now();
        }
        state
            .current_preview()
            .expect("resolved preview")
            .outcome
            .clone()
    };

    let within_ttl = run_worker("brain --model astra --account default", base_now);
    match within_ttl {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(
                preview.account.as_ref().map(|a| &a.status),
                Some(&CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut)),
                "worker inside 10m TTL must read failed-probe LoggedOut via PreviewEnv.now"
            );
        }
        other => panic!("expected resolved preview inside TTL, got {other:?}"),
    }

    let past_ttl = run_worker(
        "brain --model astra --account default",
        base_now
            .checked_add(SignedDuration::from_mins(15))
            .expect("past TTL"),
    );
    match past_ttl {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(
                preview.account.as_ref().map(|a| &a.status),
                Some(&CachedAccountStatus::Unknown),
                "worker past 10m TTL must expire failed-probe LoggedOut via PreviewEnv.now"
            );
        }
        other => panic!("expected resolved preview past TTL, got {other:?}"),
    }

    let before_reset = run_worker(
        "brain --tier senior",
        reset_at
            .checked_sub(SignedDuration::from_mins(10))
            .expect("before reset"),
    );
    match before_reset {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(
                preview.model.as_deref(),
                Some("astra"),
                "worker before resets_at must route past exhausted opus"
            );
        }
        other => panic!("expected resolved preview before reset, got {other:?}"),
    }

    let after_reset = run_worker(
        "brain --tier senior",
        reset_at
            .checked_add(SignedDuration::from_mins(10))
            .expect("after reset"),
    );
    match after_reset {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(
                preview.model.as_deref(),
                Some("opus"),
                "worker after resets_at must keep opus"
            );
        }
        other => panic!("expected resolved preview after reset, got {other:?}"),
    }
}

#[test]
fn preview_account_logged_out_fixture_is_time_dependent_and_stable_under_fixed_clock() {
    const CASE_ENV: &str = "RIMZ_PALETTE_FIXTURE_LOGGED_OUT_CLOCK";
    let test_name = "cli::palette::tests::preview_account_logged_out_fixture_is_time_dependent_and_stable_under_fixed_clock";
    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    use jiff::SignedDuration;

    let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
    let render_at = |now: jiff::Timestamp| -> String {
        let history_dir = rimz_home.join("launch-history");
        if history_dir.exists() {
            std::fs::remove_dir_all(&history_dir).expect("clear isolated launch history");
        }
        let mut state = fixtures::build_preview_account_logged_out_at(now);
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true))
    };

    let base_now = fixtures::fixture_now();
    let first_text = render_at(base_now);
    let second_text = render_at(base_now);
    assert_eq!(
        first_text, second_text,
        "preview_account_logged_out must be deterministic under the fixed clock"
    );
    assert!(
        first_text.contains("codex@default ⚠")
            && first_text.contains("codex@default is logged out")
            && first_text.contains("3m ago"),
        "fixture at base clock must render checked-3m-ago logged-out warning:\n{first_text}"
    );

    let later_within_ttl = base_now
        .checked_add(SignedDuration::from_mins(4))
        .expect("later within TTL");
    let shifted_text = render_at(later_within_ttl);
    assert!(
        shifted_text.contains("7m ago") && !shifted_text.contains("3m ago"),
        "fixture checked-age text must advance with the injected clock:\n{shifted_text}"
    );

    let past_ttl = base_now
        .checked_add(SignedDuration::from_mins(15))
        .expect("past TTL");
    let expired_text = render_at(past_ttl);
    assert!(
        !expired_text.contains("codex@default ⚠")
            && !expired_text.contains("codex@default is logged out"),
        "fixture evaluated past 10m TTL must drop failed-probe logged-out warning:\n{expired_text}"
    );
}

#[test]
fn prompt_editor_multiline_keys_empty_hints_and_footer_cut() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener, FoldedHistory::default());
    type_text(&mut state, "brain");
    assert_eq!(
        state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );

    let empty_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let lines: Vec<&str> = empty_frame.lines().collect();
    assert!(
        lines[1].contains("+ brain › prompt") && !lines[1].contains("› prompt:"),
        "prompt editor input line must read `+ brain › prompt`: {:?}",
        lines[1]
    );
    assert!(
        empty_frame.contains("Type the task for brainstormer.")
            && empty_frame.contains("⏎ launches · ^j or alt-⏎ adds a line")
            && empty_frame.contains(": edit in "),
        "empty prompt editor must render the three muted lines:\n{empty_frame}"
    );
    assert!(
        lines[29].contains("^j newline") && lines[29].contains("^g editor"),
        "prompt editor footer must advertise ^j newline and ^g editor: {:?}",
        lines[29]
    );

    press_text(&mut state, "first line");
    assert_eq!(
        state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    press_text(&mut state, "second line");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::ALT, 10),
        KeyOutcome::Continue
    );
    press_text(&mut state, "third line");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );
    press_text(&mut state, "fourth dropme");
    assert_eq!(
        state.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('a'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    press_text(&mut state, "0 ");
    assert_eq!(
        state.handle_key(KeyCode::Char('e'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    press_text(&mut state, "end");

    let large = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        large.contains("4 lines · "),
        "large prompt editor must show line and char counts:\n{large}"
    );
    let large_footer = large.lines().last().expect("footer");
    assert!(
        state.footer_command().0.contains("--prompt 'first line…'")
            && large_footer.contains("--prompt 'first ")
            && large_footer.contains("…'")
            && !large_footer.contains("$'"),
        "multi-line prompt footer must cut at first line without $'...': {large_footer:?}"
    );

    let narrow = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        narrow.contains("4 lines") && !narrow.contains("4 lines · "),
        "narrow prompt editor header must show line count only:\n{narrow}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(
        input_row(&mut state, 100, 30).contains("› model:"),
        "Tab from prompt editor must move to model"
    );
    assert_eq!(
        state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );
    assert!(
        input_row(&mut state, 100, 30).contains("› prompt"),
        "Shift-Tab from model must return to prompt editor"
    );
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(state.input_mode, InputMode::Navigating);
    let action = state
        .selected_action()
        .expect("launchable action after Esc");
    let prompt_val = action
        .args
        .windows(2)
        .find_map(|pair| (pair[0] == "--prompt").then_some(pair[1].as_str()));
    assert_eq!(
        prompt_val,
        Some("first line\nsecond line\nthird line\n0 fourth end")
    );

    assert_eq!(
        state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate,
        "bare Enter in prompt editor must launch"
    );
    let decision = state.request_launch(Instant::now());
    let args = match decision {
        RevalidationDecision::Launch(pending) => pending.single_args().unwrap().to_vec(),
        RevalidationDecision::Check(_) => state
            .fail_revalidation_to_launch()
            .expect("pending launch after check")
            .single_args()
            .unwrap()
            .to_vec(),
        RevalidationDecision::Blocked => panic!("valid multi-line prompt must not block launch"),
    };
    assert!(
        args.iter()
            .any(|a| a == "first line\nsecond line\nthird line\n0 fourth end"),
        "request_launch must carry the full multi-line prompt: {args:?}"
    );
}

#[test]
fn prompt_editor_caps_at_120_kib_and_blocks_enter() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));

    let exact_text = "a".repeat(120 * 1024);
    let mut exact = picker_test_state(opener.clone(), FoldedHistory::default());
    exact.set_query(format!("+brain --prompt {exact_text}"));
    assert!(
        exact.selected_action().is_some(),
        "prompt at exact 120 KiB must be allowed"
    );
    assert_eq!(
        exact.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        exact.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate,
        "Enter at exact 120 KiB must launch"
    );

    let over_text = "a".repeat(120 * 1024 + 1);
    let mut over = picker_test_state(opener, FoldedHistory::default());
    over.set_query(format!("+brain --prompt {over_text}"));
    assert_eq!(
        over.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );
    let notice = over.active_notice().expect("over-cap alarm notice");
    assert_eq!(notice.tone, NoticeTone::Alarm);
    assert_eq!(notice.text, "the prompt is 121 KB; the limit is 120 KB");
    assert_eq!(
        over.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue,
        "Enter over 120 KiB must stay blocked in the editor"
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut over, 100, 30, true));
    assert!(
        frame.contains("✗ the prompt is 121 KB; the limit is 120 KB")
            && frame.contains("121 KB ✗")
            && frame.contains("shorten the prompt"),
        "over-cap frame must show alarm notice, row mark, and hint:\n{frame}"
    );
}

#[test]
fn prompt_editor_uses_zellij_chord_hint_on_zellij_native_keymap() {
    const CASE_ENV: &str = "RIMZ_PALETTE_ZELLIJ_CHORD_HINT_CASE";
    let test_name =
        std::any::type_name_of_val(&prompt_editor_uses_zellij_chord_hint_on_zellij_native_keymap)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let mut zellij_setup = setup();
    zellij_setup.use_zellij_editor_chord = true;
    let mut state = launch_state(zellij_setup, None);
    assert_eq!(
        state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("^x ^e: edit in nvim") && frame.contains("^x ^e editor"),
        "Zellij native-style keymap must advertise ^x ^e in hint and footer:\n{frame}"
    );
    assert!(
        !frame.contains("^g editor") && !frame.contains("^g: edit in"),
        "Zellij native-style keymap must not advertise ^g:\n{frame}"
    );

    let mut native_cfg = MachineConfig::default();
    native_cfg.room.style = rimz::config::RoomStyle::Native;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(tmp.path());
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), tmp.path()).unwrap();
    let state_paths = rimz::StatePaths::under(workspace_id, tmp.path()).unwrap();
    let zellij_native = launch_setup(
        &native_cfg,
        &rimz::config::AgentSpecSources::default(),
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Zellij,
        Some(fixtures::fixture_now()),
    );
    assert!(zellij_native.use_zellij_editor_chord);
    let tmux_native = launch_setup(
        &native_cfg,
        &rimz::config::AgentSpecSources::default(),
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Tmux,
        Some(fixtures::fixture_now()),
    );
    assert!(!tmux_native.use_zellij_editor_chord);

    let mut rimz_cfg = MachineConfig::default();
    rimz_cfg.room.style = rimz::config::RoomStyle::Rimz;
    let zellij_rimz = launch_setup(
        &rimz_cfg,
        &rimz::config::AgentSpecSources::default(),
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Zellij,
        Some(fixtures::fixture_now()),
    );
    assert!(!zellij_rimz.use_zellij_editor_chord);
}

#[test]
fn bracketed_paste_in_editor_sanitizes_and_never_launches() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut state = picker_test_state(opener, FoldedHistory::default());
    type_text(&mut state, "brain");
    assert_eq!(
        state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10),
        KeyOutcome::Continue
    );

    let mut driver = LoopDriver::new(false, Instant::now());
    let outcome = driver.apply_event(
        Some(Event::Paste(
            "\x1b[31mhello\r\nworld\rline3\x07\t!\n".to_owned(),
        )),
        &mut state,
    );
    assert_eq!(outcome, None, "bracketed paste must never launch");
    let editor = state.prompt_editor().expect("prompt editor stays open");
    assert_eq!(editor.area.text(), "hello\nworld\nline3\t!\n");
    assert_eq!(state.query, "+brain");
}

#[test]
fn bracketed_paste_into_query_handles_continuations_trailing_newline_and_multiline() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let mut driver = LoopDriver::new(false, Instant::now());

    let mut single = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut single, "brain ");
    assert_eq!(
        driver.apply_event(Some(Event::Paste("--model neon\n".to_owned())), &mut single),
        None
    );
    assert!(single.prompt_editor().is_none());
    assert_eq!(single.query, "+brain --model neon");

    let mut cont = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut cont, "brain ");
    assert_eq!(
        driver.apply_event(
            Some(Event::Paste("--model \\\nneon\n".to_owned())),
            &mut cont
        ),
        None
    );
    assert!(cont.prompt_editor().is_none());
    assert_eq!(cont.query, "+brain --model neon");

    let mut multi = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut multi, "brain");
    assert_eq!(
        driver.apply_event(
            Some(Event::Paste("line one\nline two\nline three\n".to_owned())),
            &mut multi
        ),
        None
    );
    assert_eq!(multi.query, "+brain");
    let editor = multi
        .prompt_editor()
        .expect("multi-line paste opens editor");
    assert_eq!(editor.area.text(), "line one\nline two\nline three");
    let notice = multi.active_notice().expect("paste notice");
    assert_eq!(notice.tone, NoticeTone::Muted);
    assert_eq!(notice.text, "pasted 3 lines into the prompt");

    let mut existing = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut existing, "brain --prompt 'existing task'");
    let saved_query = existing.query.clone();
    assert_eq!(
        driver.apply_event(
            Some(Event::Paste("line one\nline two".to_owned())),
            &mut existing
        ),
        None
    );
    assert_eq!(existing.query, saved_query);
    let editor = existing
        .prompt_editor()
        .expect("multi-line paste with existing prompt opens editor");
    assert_eq!(editor.area.text(), "existing task\n\nline one\nline two");
    let notice = existing.active_notice().expect("paste notice");
    assert_eq!(notice.text, "pasted 2 lines into the prompt");

    let mut name_field = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut name_field, "brain");
    name_field.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    name_field.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(
        driver.apply_event(
            Some(Event::Paste("my\nagent\r\nname".to_owned())),
            &mut name_field
        ),
        None
    );
    assert_eq!(
        name_field.field.as_ref().expect("name field").text,
        "my agent name"
    );

    let mut picker_field = picker_test_state(opener, FoldedHistory::default());
    type_text(&mut picker_field, "brain");
    picker_field.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        driver.apply_event(Some(Event::Paste("ne\non".to_owned())), &mut picker_field),
        None
    );
    assert_eq!(
        picker_field.field.as_ref().expect("model picker").text,
        "ne on"
    );
}

#[test]
fn paste_burst_guard_handles_both_sides_of_8ms_window() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%2"));
    let t0 = Instant::now();

    let mut editor_state = picker_test_state(opener.clone(), FoldedHistory::default());
    type_text(&mut editor_state, "brain");
    editor_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(
        editor_state.handle_key_at(KeyCode::Char('a'), KeyModifiers::NONE, 10, Some(t0)),
        KeyOutcome::Continue
    );
    assert_eq!(
        editor_state.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(7))
        ),
        KeyOutcome::Continue,
        "Enter 7 ms after previous key in editor must insert newline, not launch"
    );
    assert_eq!(
        editor_state.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(15))
        ),
        KeyOutcome::Continue,
        "Enter at exact 8 ms boundary in editor must still count as burst newline"
    );
    assert_eq!(
        editor_state
            .prompt_editor()
            .expect("editor open")
            .area
            .text(),
        "a\n\n"
    );
    assert_eq!(
        editor_state.handle_key_at(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(40))
        ),
        KeyOutcome::Continue
    );
    assert_eq!(
        editor_state.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(t0 + Duration::from_millis(49))
        ),
        KeyOutcome::Activate,
        "Enter 9 ms after previous key in editor must launch"
    );

    let mut list_state = picker_test_state(opener.clone(), FoldedHistory::default());
    let mut ts = t0;
    for ch in "brain".chars() {
        ts += Duration::from_millis(30);
        assert_eq!(
            list_state.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, Some(ts)),
            KeyOutcome::Continue
        );
    }
    ts += Duration::from_millis(50);
    for (idx, item) in "first line\nsecond line\nthird".chars().enumerate() {
        if idx > 0 {
            ts += Duration::from_millis(2);
        }
        let code = if item == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(item)
        };
        assert_eq!(
            list_state.handle_key_at(code, KeyModifiers::NONE, 10, Some(ts)),
            KeyOutcome::Continue,
            "burst paste into list must never launch"
        );
    }
    assert_eq!(
        list_state.query, "+brain",
        "burst paste into New list must restore the query"
    );
    assert_eq!(
        list_state
            .prompt_editor()
            .expect("burst paste into list opens editor")
            .area
            .text(),
        "first line\nsecond line\nthird"
    );
    let notice = list_state.active_notice().expect("burst paste notice");
    assert_eq!(notice.tone, NoticeTone::Muted);
    assert_eq!(notice.text, "pasted 3 lines into the prompt");

    let mut slow_list = picker_test_state(opener, FoldedHistory::default());
    let mut slow_ts = t0;
    for ch in "brain".chars() {
        slow_ts += Duration::from_millis(30);
        slow_list.handle_key_at(KeyCode::Char(ch), KeyModifiers::NONE, 10, Some(slow_ts));
    }
    assert_eq!(
        slow_list.handle_key_at(
            KeyCode::Enter,
            KeyModifiers::NONE,
            10,
            Some(slow_ts + Duration::from_millis(9))
        ),
        KeyOutcome::Activate,
        "Enter 9 ms after typing in list must launch normally"
    );
}

#[test]
fn prompt_history_walk_preserves_unsent_draft_and_cycles_entries() {
    use rimz::prompt_history::PromptEntry;

    let now = fixtures::fixture_now();
    let mut s = setup();
    s.prompt_history_enabled = true;
    s.prompt_history = vec![
        PromptEntry {
            at: now
                .checked_sub(jiff::SignedDuration::from_hours(2))
                .unwrap(),
            text: "newest task".to_owned(),
            to: "coder".to_owned(),
        },
        PromptEntry {
            at: now
                .checked_sub(jiff::SignedDuration::from_hours(24))
                .unwrap(),
            text: "older line one\nolder line two".to_owned(),
            to: "ux".to_owned(),
        },
    ];
    let mut state = launch_state(s, None);
    type_text(&mut state, "cod");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "draft in progress");

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "newest task"
    );

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "older line one\nolder line two"
    );

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "older line one\nolder line two",
        "Up past oldest entry must stay on oldest"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "newest task"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "draft in progress",
        "Down past newest entry must restore unsent draft"
    );

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "newest task"
    );
    state.handle_key(KeyCode::Char('!'), KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "newest task!"
    );
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "newest task!",
        "editing a recalled entry must exit history walk"
    );

    let mut disabled = setup();
    disabled.prompt_history_enabled = false;
    disabled.prompt_history = vec![PromptEntry {
        at: now,
        text: "should not recall".to_owned(),
        to: "coder".to_owned(),
    }];
    let mut disabled_state = launch_state(disabled, None);
    type_text(&mut disabled_state, "cod");
    disabled_state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut disabled_state, "local");
    disabled_state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        disabled_state.prompt_editor().expect("editor").area.text(),
        "local"
    );
    disabled_state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    assert!(
        disabled_state.prompt_editor().is_some(),
        "Ctrl-r with prompt_history disabled must not leave editor"
    );
}

#[test]
fn prompt_history_list_filters_whole_text_uses_forgets_and_esc_restores() {
    const CASE_ENV: &str = "RIMZ_TEST_PROMPT_HISTORY_LIST";
    let test_name = concat!(
        module_path!(),
        "::prompt_history_list_filters_whole_text_uses_forgets_and_esc_restores"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let now = fixtures::fixture_now();
    let oldest = "Pick up the handoff for the stage-file worktree.\nCheck the second line for special-needle.";
    let middle = "Read the handoff report at /home/eddie/notes/ux.md";
    let newest = "Read the handoff at ~/.rimz/notes/handoff/20261209/engine-dedup.md and take the plan from section 3.\nGate before you hand off.\n\nReport the PR number.";
    rimz::prompt_history::record(
        oldest,
        "forge",
        now.checked_sub(jiff::SignedDuration::from_hours(144))
            .unwrap(),
    )
    .unwrap();
    rimz::prompt_history::record(
        middle,
        "ux",
        now.checked_sub(jiff::SignedDuration::from_hours(24))
            .unwrap(),
    )
    .unwrap();
    rimz::prompt_history::record(
        newest,
        "coder",
        now.checked_sub(jiff::SignedDuration::from_hours(2))
            .unwrap(),
    )
    .unwrap();

    let mut s = setup();
    s.now = Some(now);
    s.prompt_history_enabled = true;
    s.prompt_history = rimz::prompt_history::load().unwrap();
    let mut state = launch_state(s, None);
    type_text(&mut state, "cod");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "unsent draft");

    assert_eq!(
        state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert!(
        state.prompt_editor().is_none(),
        "Ctrl-r must switch takeover to history list"
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("+ cod › prompt › history: █")
            && frame.contains("PROMPT HISTORY")
            && frame.contains("→ coder · 2h ago · 4 lines")
            && frame.contains("Report the PR number.")
            && frame.contains("⏎ use")
            && frame.contains("^x forget")
            && frame.contains("esc back"),
        "history list frame must match layout:\n{frame}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state
            .prompt_editor()
            .expect("Esc returns to editor")
            .area
            .text(),
        "unsent draft"
    );

    state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "special-needle");
    let filtered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        filtered.contains("→ forge · 6d ago · 2 lines")
            && filtered.contains("Check the second line for")
            && filtered.contains("special-needle."),
        "filter must match substring anywhere in multi-line text:\n{filtered}"
    );

    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    let mut driver = LoopDriver::new(false, Instant::now());
    assert_eq!(
        driver.apply_event(Some(Event::Paste("handoff\nreport".to_owned())), &mut state),
        None
    );
    let pasted = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        pasted.contains("→ ux · 1d ago · 1 line"),
        "paste in history filter must flatten newlines to spaces:\n{pasted}"
    );

    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    let on_disk = rimz::prompt_history::load().unwrap();
    assert_eq!(on_disk.len(), 2, "Ctrl-x must forget entry on disk");
    assert!(on_disk.iter().all(|entry| entry.text != middle));

    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue,
        "Enter in history list must use entry without launching"
    );
    assert_eq!(
        state
            .prompt_editor()
            .expect("Enter returns to editor")
            .area
            .text(),
        oldest
    );
}

#[test]
fn prompt_history_walk_does_not_panic_after_forgetting_entries() {
    const CASE_ENV: &str = "RIMZ_TEST_PROMPT_HISTORY_FORGET_WALK";
    let test_name = concat!(
        module_path!(),
        "::prompt_history_walk_does_not_panic_after_forgetting_entries"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let now = fixtures::fixture_now();
    rimz::prompt_history::record(
        "oldest task",
        "coder",
        now.checked_sub(jiff::SignedDuration::from_hours(3))
            .unwrap(),
    )
    .unwrap();
    rimz::prompt_history::record(
        "middle task",
        "coder",
        now.checked_sub(jiff::SignedDuration::from_hours(2))
            .unwrap(),
    )
    .unwrap();
    rimz::prompt_history::record(
        "newest task",
        "coder",
        now.checked_sub(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    )
    .unwrap();

    let mut s = setup();
    s.now = Some(now);
    s.prompt_history_enabled = true;
    s.prompt_history = rimz::prompt_history::load().unwrap();
    let mut state = launch_state(s, None);
    type_text(&mut state, "cod");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "unsent draft");

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "oldest task"
    );

    state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "unsent draft",
        "Down after forgetting newer entries must step back to the unsent draft without panicking"
    );

    rimz::prompt_history::record(
        "second oldest",
        "coder",
        now.checked_sub(jiff::SignedDuration::from_mins(30))
            .unwrap(),
    )
    .unwrap();
    rimz::prompt_history::record(
        "fresh newest",
        "coder",
        now.checked_sub(jiff::SignedDuration::from_mins(10))
            .unwrap(),
    )
    .unwrap();
    let mut s2 = setup();
    s2.now = Some(now);
    s2.prompt_history_enabled = true;
    s2.prompt_history = rimz::prompt_history::load().unwrap();
    let mut state2 = launch_state(s2, None);
    type_text(&mut state2, "cod");
    state2.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state2, "keep me");
    state2.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    state2.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state2.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state2.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state2.prompt_editor().expect("editor").area.text(),
        "fresh newest"
    );
    state2.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state2.prompt_editor().expect("editor").area.text(),
        "keep me"
    );

    state2.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    state2.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state2.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state2.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state2.prompt_editor().expect("editor").area.text(),
        "keep me",
        "Down after forgetting every history entry must still restore the unsent draft"
    );
}

#[test]
fn prompt_history_forget_current_entry_does_not_skip_next_older_on_up() {
    const CASE_ENV: &str = "RIMZ_TEST_PROMPT_HISTORY_FORGET_CURRENT_UP";
    let test_name = concat!(
        module_path!(),
        "::prompt_history_forget_current_entry_does_not_skip_next_older_on_up"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let now = fixtures::fixture_now();
    for (idx, text) in ["entry 1", "entry 2", "entry 3", "entry 4"]
        .into_iter()
        .enumerate()
    {
        rimz::prompt_history::record(
            text,
            "coder",
            now.checked_sub(jiff::SignedDuration::from_hours(4 - idx as i64))
                .unwrap(),
        )
        .unwrap();
    }

    let mut s = setup();
    s.now = Some(now);
    s.prompt_history_enabled = true;
    s.prompt_history = rimz::prompt_history::load().unwrap();
    let mut state = launch_state(s, None);
    type_text(&mut state, "cod");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "unsent draft");

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "entry 3"
    );

    state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "entry 2",
        "Up after forgetting the currently walked entry must land on the next older entry"
    );

    state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "entry 4",
        "Down after forgetting the currently walked entry must step to the next newer entry"
    );
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "unsent draft"
    );

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "entry 4"
    );
    state.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    assert_eq!(
        state.prompt_editor().expect("editor").area.text(),
        "entry 1",
        "Up after forgetting the newest walked entry must land on the remaining older entry"
    );
}

#[test]
fn prompt_history_records_only_on_exit_zero_and_respects_off_switch() {
    const CASE_ENV: &str = "RIMZ_TEST_PROMPT_HISTORY_RECORD";
    let test_name = concat!(
        module_path!(),
        "::prompt_history_records_only_on_exit_zero_and_respects_off_switch"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let now = fixtures::fixture_now();
    let args: Vec<String> = [
        "agents",
        "launch",
        "brainstormer",
        "--model",
        "neon",
        "--prompt",
        "Investigate the flaky test",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    record_prompt_history_if_succeeded(&args, &LaunchChildOutcome::Declined, now);
    record_prompt_history_if_succeeded(
        &args,
        &LaunchChildOutcome::Failed {
            exit_code: Some(1),
            stderr: "boom".to_owned(),
        },
        now,
    );
    record_prompt_history_if_succeeded(
        &args,
        &LaunchChildOutcome::SpawnError("enoent".to_owned()),
        now,
    );
    let config_path = rimz::disk::paths::rimz_home().join("config.toml");
    std::fs::write(&config_path, "[palette]\nprompt_history = false\n").unwrap();
    record_prompt_history_if_succeeded(&args, &LaunchChildOutcome::Success, now);
    std::fs::remove_file(&config_path).unwrap();
    assert!(
        rimz::prompt_history::load().unwrap().is_empty(),
        "declined, failed, spawn-error, and disabled launches must record nothing"
    );

    let no_prompt: Vec<String> = ["agents", "launch", "brainstormer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    record_prompt_history_if_succeeded(&no_prompt, &LaunchChildOutcome::Success, now);
    assert!(rimz::prompt_history::load().unwrap().is_empty());

    let huge = "x".repeat(rimz::prompt_history::MAX_PROMPT_BYTES + 1);
    let huge_args = vec![
        "agents".to_owned(),
        "launch".to_owned(),
        "brainstormer".to_owned(),
        "--prompt".to_owned(),
        huge,
    ];
    record_prompt_history_if_succeeded(&huge_args, &LaunchChildOutcome::Success, now);
    assert!(
        rimz::prompt_history::load().unwrap().is_empty(),
        "prompts over 64 KiB must not be recorded"
    );

    record_prompt_history_if_succeeded(&args, &LaunchChildOutcome::Success, now);
    let later = now.checked_add(jiff::SignedDuration::from_mins(5)).unwrap();
    record_prompt_history_if_succeeded(&args, &LaunchChildOutcome::Success, later);
    let entries = rimz::prompt_history::load().unwrap();
    assert_eq!(entries.len(), 1, "repeat must dedupe to one entry");
    assert_eq!(entries[0].to, "brainstormer");
    assert_eq!(entries[0].text, "Investigate the flaky test");
    assert_eq!(entries[0].at, later);
}

#[test]
fn prompt_history_off_switch_deletes_file_once_and_reads_nothing() {
    const CASE_ENV: &str = "RIMZ_TEST_PROMPT_HISTORY_OFF";
    let test_name = concat!(
        module_path!(),
        "::prompt_history_off_switch_deletes_file_once_and_reads_nothing"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let now = fixtures::fixture_now();
    rimz::prompt_history::record("sensitive task", "coder", now).unwrap();
    let path = rimz::disk::paths::prompt_history_path_under(&rimz::disk::paths::rimz_home());
    assert!(path.exists());

    let tmp = tempfile::tempdir().unwrap();
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(tmp.path());
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), tmp.path()).unwrap();
    let state_paths = rimz::StatePaths::under(workspace_id, tmp.path()).unwrap();
    let sources = rimz::config::AgentSpecSources::default();

    let enabled_cfg = MachineConfig::default();
    let loaded = launch_setup(
        &enabled_cfg,
        &sources,
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Tmux,
        Some(now),
    );
    assert!(loaded.prompt_history_enabled);
    assert!(loaded.prompt_history_notice.is_none());
    assert_eq!(loaded.prompt_history.len(), 1);
    assert_eq!(loaded.prompt_history[0].text, "sensitive task");

    let mut disabled_cfg = MachineConfig::default();
    disabled_cfg.palette.prompt_history = false;
    let first_off = launch_setup(
        &disabled_cfg,
        &sources,
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Tmux,
        Some(now),
    );
    assert!(!path.exists(), "off switch must delete prompts.jsonl");
    assert!(!first_off.prompt_history_enabled);
    assert!(first_off.prompt_history.is_empty());
    assert_eq!(
        first_off.prompt_history_notice,
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "prompt history is off; deleted prompts.jsonl".to_owned(),
        })
    );
    let state = launch_state(first_off, None);
    let notice = state.active_notice().expect("deleted notice on first open");
    assert_eq!(notice.tone, NoticeTone::Muted);
    assert_eq!(notice.text, "prompt history is off; deleted prompts.jsonl");

    let second_off = launch_setup(
        &disabled_cfg,
        &sources,
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Tmux,
        Some(now),
    );
    assert!(second_off.prompt_history_notice.is_none());
    assert!(second_off.prompt_history.is_empty());
    let second_state = launch_state(second_off, None);
    assert!(
        second_state.active_notice().is_none(),
        "second open with file already gone must show no notice"
    );
}

#[cfg(unix)]
#[test]
fn prompt_history_off_switch_deletes_at_open_in_every_mode_surfaces_errors_and_rechecks_on_record()
{
    const CASE_ENV: &str = "RIMZ_TEST_PROMPT_HISTORY_OPEN_ALL_MODES";
    let test_name = concat!(
        module_path!(),
        "::prompt_history_off_switch_deletes_at_open_in_every_mode_surfaces_errors_and_rechecks_on_record"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let rimz_home = rimz::disk::paths::rimz_home();
    let config_path = rimz_home.join("config.toml");
    let path = rimz::disk::paths::prompt_history_path_under(&rimz_home);
    let dir = path.parent().expect("history parent");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(&config_path, "[palette]\nprompt_history = false\n").unwrap();

    for mode in [
        SeedMode::Cards,
        SeedMode::Commands,
        SeedMode::Worktrees,
        SeedMode::New,
    ] {
        std::fs::write(&path, "{\"at\":100,\"text\":\"secret\",\"to\":\"coder\"}\n").unwrap();
        let mut opened = open_palette_state(mode, None, "room");
        assert!(
            !path.exists(),
            "mode {mode:?}: opening palette with prompt_history = false must delete prompts.jsonl"
        );
        let notice = opened
            .active_notice()
            .unwrap_or_else(|| panic!("mode {mode:?}: expected deletion notice"));
        assert_eq!(notice.tone, NoticeTone::Muted);
        assert_eq!(notice.text, "prompt history is off; deleted prompts.jsonl");

        opened.handle_key(KeyCode::Char('x'), KeyModifiers::NONE, 10);
        assert!(
            opened.active_notice().is_none(),
            "mode {mode:?}: deletion notice must clear on edit"
        );

        let second = open_palette_state(mode, None, "room");
        assert!(
            second.active_notice().is_none(),
            "mode {mode:?}: second open with file already gone must show no notice"
        );
    }

    std::fs::create_dir(&path).unwrap();
    let err_state = open_palette_state(SeedMode::Cards, None, "room");
    let err_notice = err_state
        .active_notice()
        .expect("delete error must surface as a notice at open");
    assert_eq!(err_notice.tone, NoticeTone::Alarm);
    assert!(
        err_notice.text.contains("could not delete prompts.jsonl"),
        "unexpected delete error notice: {}",
        err_notice.text
    );

    let tmp = tempfile::tempdir().unwrap();
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(tmp.path());
    let runtime = rimz::RuntimePaths::under(workspace_id.clone(), tmp.path()).unwrap();
    let state_paths = rimz::StatePaths::under(workspace_id, tmp.path()).unwrap();
    let sources = rimz::config::AgentSpecSources::default();
    let now = fixtures::fixture_now();
    let mut disabled_cfg = MachineConfig::default();
    disabled_cfg.palette.prompt_history = false;
    let err_setup = launch_setup(
        &disabled_cfg,
        &sources,
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Tmux,
        Some(now),
    );
    let err_launch_state = launch_state(err_setup, None);
    let setup_err_notice = err_launch_state
        .active_notice()
        .expect("launch_setup delete error must surface as a notice");
    assert_eq!(setup_err_notice.tone, NoticeTone::Alarm);
    assert!(
        setup_err_notice
            .text
            .contains("could not delete prompts.jsonl"),
        "unexpected launch_setup delete error notice: {}",
        setup_err_notice.text
    );
    std::fs::remove_dir(&path).unwrap();

    std::fs::write(&config_path, "[palette]\nprompt_history = true\n").unwrap();
    let enabled_cfg = MachineConfig::default();
    let cached_enabled = launch_setup(
        &enabled_cfg,
        &sources,
        tmp.path(),
        &runtime,
        &state_paths,
        MuxName::Tmux,
        Some(now),
    );
    assert!(cached_enabled.prompt_history_enabled);
    let mut already_open = launch_state(cached_enabled, None);
    let args: Vec<String> = [
        "agents",
        "launch",
        "brainstormer",
        "--prompt",
        "must not be written after off",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    std::fs::write(&config_path, "[palette]\nprompt_history = false\n").unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let mut driver = LoopDriver::new(false, Instant::now());
    let mut running =
        Some(RunningLaunch::spawn_command(Command::new("true"), args).expect("spawn true launch"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while running.is_some() {
        assert!(Instant::now() < deadline, "launch child did not exit");
        driver.poll_launch(&mut running, &last_launch, &mut already_open);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !path.exists(),
        "already-open palette must recheck prompt_history and not write prompts.jsonl after config flipped to false"
    );
}

#[test]
fn prompt_editor_external_editor_keys_and_outcome_table_with_fake_editor() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let mut state = launch_state(setup(), None);
    type_text(&mut state, "cod");
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "initial draft");

    assert_eq!(
        state.handle_key(KeyCode::Char('g'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenExternalEditor,
        "Ctrl-g must request external editor"
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue,
        "Ctrl-x alone must arm chord without opening editor"
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('e'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenExternalEditor,
        "Ctrl-x Ctrl-e must request external editor"
    );

    assert_eq!(
        state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Home, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('e'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue,
        "after Ctrl-x is cancelled by another key, Ctrl-e must move to line end instead of opening editor"
    );
    assert_eq!(
        state.prompt_editor().unwrap().area.cursor(),
        "initial draft".len()
    );

    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("room");
    std::fs::create_dir_all(&cwd).unwrap();
    let workspace_id = rimz::ids::WorkspaceId::from_project_root(&cwd);
    let runtime = rimz::RuntimePaths::under(workspace_id, tmp.path()).unwrap();

    let seen_path = tmp.path().join("seen.txt");
    let seen_cwd = tmp.path().join("cwd.txt");
    let ok_editor = tmp.path().join("fake-ed");
    std::fs::write(
        &ok_editor,
        format!(
            "#!/bin/sh\ncp \"$1\" '{}'\npwd > '{}'\nprintf 'line 1\\nline 2\\n\\nline 4\\nline 5\\n' > \"$1\"\n",
            seen_path.display(),
            seen_cwd.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ok_editor, std::fs::Permissions::from_mode(0o700)).unwrap();

    let initial = state.prompt_editor_text().expect("editor text");
    assert_eq!(initial, "initial draft");
    let ok_outcome = rimz::utils::env::with_frame(
        BTreeMap::from([("VISUAL".to_owned(), ok_editor.display().to_string())]),
        cwd.clone(),
        || rimz::tui::editor::edit_text(&initial, &cwd, &runtime),
    );
    state.apply_external_editor_outcome(ok_outcome);

    assert_eq!(
        std::fs::read_to_string(&seen_path).unwrap(),
        "initial draft"
    );
    assert_eq!(
        std::path::PathBuf::from(std::fs::read_to_string(&seen_cwd).unwrap().trim()),
        cwd
    );
    assert!(!state.closed, "returning from editor must never launch");
    let ed = state.prompt_editor().expect("focus stays in editor");
    assert_eq!(ed.area.text(), "line 1\nline 2\n\nline 4\nline 5");
    assert!(ed.touched);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "prompt from fake-ed: 5 lines".to_owned(),
        })
    );
    assert_eq!(
        std::fs::read_dir(runtime.prompt_dir()).unwrap().count(),
        0,
        "temp file must be deleted after exit 0"
    );

    let fail_editor = tmp.path().join("fail-ed");
    std::fs::write(
        &fail_editor,
        "#!/bin/sh\nprintf 'discarded\\n' > \"$1\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&fail_editor, std::fs::Permissions::from_mode(0o700)).unwrap();

    let before_fail = state.prompt_editor_text().expect("editor text");
    let fail_outcome = rimz::utils::env::with_frame(
        BTreeMap::from([("VISUAL".to_owned(), fail_editor.display().to_string())]),
        cwd.clone(),
        || rimz::tui::editor::edit_text(&before_fail, &cwd, &runtime),
    );
    state.apply_external_editor_outcome(fail_outcome);
    assert_eq!(
        state.prompt_editor().unwrap().area.text(),
        before_fail,
        "non-zero exit must leave prompt unchanged"
    );
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "fail-ed exited 1; the prompt is unchanged".to_owned(),
        })
    );
    assert_eq!(
        std::fs::read_dir(runtime.prompt_dir()).unwrap().count(),
        0,
        "temp file must be deleted after non-zero exit"
    );

    let missing_editor = tmp.path().join("missing-ed");
    let err_outcome = rimz::utils::env::with_frame(
        BTreeMap::from([("VISUAL".to_owned(), missing_editor.display().to_string())]),
        cwd.clone(),
        || rimz::tui::editor::edit_text(&before_fail, &cwd, &runtime),
    );
    state.apply_external_editor_outcome(err_outcome);
    assert_eq!(
        state.prompt_editor().unwrap().area.text(),
        before_fail,
        "spawn failure must leave prompt unchanged"
    );
    let err_notice = state.active_notice().expect("alarm notice on spawn error");
    assert_eq!(err_notice.tone, NoticeTone::Alarm);
    assert!(
        err_notice.text.starts_with("could not start missing-ed: "),
        "unexpected spawn error notice: {:?}",
        err_notice.text
    );
    assert_eq!(
        std::fs::read_dir(runtime.prompt_dir()).unwrap().count(),
        0,
        "temp file must be deleted after spawn failure"
    );
}

#[test]
fn prompt_edits_keep_preview_key_stable() {
    let mut state = launch_state(setup(), None);
    type_text(&mut state, "cod");
    let before = state
        .preview_request_needed()
        .expect("ready draft has preview key");

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    state.handle_paste("First paragraph.\n\nSecond paragraph.");

    let after = state
        .preview_request_needed()
        .expect("prompt edit keeps preview key");
    assert_eq!(
        before.key, after.key,
        "prompt edits must not invalidate the cached preview key"
    );
    assert!(
        !after.query.contains("--prompt"),
        "preview request query must omit --prompt: {:?}",
        after.query
    );
}

fn actions_test_card(
    id: &str,
    pane_num: u32,
    label: &str,
    worktree: &str,
    place: CardPlace,
    cohort: Option<CardCohort>,
) -> Candidate {
    let checkout = match &place {
        CardPlace::Unknown => None,
        CardPlace::RoomCheckout { path, .. }
        | CardPlace::Worktree { path, .. }
        | CardPlace::OtherCheckout { path } => Some(path.clone()),
    };
    let team = cohort.as_ref().map(|c| c.team.clone());
    Candidate {
        id: id.to_owned(),
        pane: Some(pane(pane_num)),
        target: format!("{label}#{worktree}"),
        agent: true,
        compact: true,
        label: label.to_owned(),
        name: String::new(),
        role: cohort
            .as_ref()
            .map(|_| label.trim_start_matches('@').to_owned()),
        kind: "claude".to_owned(),
        status: "running".to_owned(),
        description: "work on palette".to_owned(),
        row_description: "work on palette".to_owned(),
        worktree: worktree.to_owned(),
        branch: worktree.to_owned(),
        pr: None,
        group_key: format!("channel:{worktree}"),
        checkout,
        place,
        cohort,
        team,
        status_head: status_head_from_str(true, "running"),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(pane_num as usize),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        unloaded: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: true,
    }
}

#[test]
fn actions_tab_opens_for_card_and_esc_preserves_selection() {
    let cards = vec![
        actions_test_card(
            "c1",
            1,
            "@first",
            "root",
            CardPlace::RoomCheckout {
                name: "main".to_owned(),
                path: PathBuf::from("/workspace/main"),
            },
            None,
        ),
        actions_test_card(
            "c2",
            2,
            "@coder",
            "palette-seams",
            CardPlace::Worktree {
                name: "palette-seams".to_owned(),
                path: PathBuf::from("/workspace/worktrees/palette-seams"),
            },
            Some(CardCohort {
                team: "forge".to_owned(),
                lane: Some("palette-seams".to_owned()),
                live_roles: vec!["coder".to_owned(), "scout".to_owned()],
                live_ordinals: vec![0, 1],
                live_count: 2,
            }),
        ),
    ];
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(cards.clone(), true);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(state.selected, 1);

    let footer_typing = footer_row(&mut state, 100, 30);
    assert!(
        footer_typing.contains("⇥ actions"),
        "Agents typing footer must advertise ⇥ actions: {footer_typing:?}"
    );

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let actions = state
        .card_actions()
        .expect("Tab in Agents mode must open CardActions");
    assert_eq!(actions.input_label(), "@coder");
    assert_eq!(actions.selected, 0);

    let frame_text =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame_text.contains("@coder › actions"),
        "input line must show breadcrumb:\n{frame_text}"
    );
    assert!(
        frame_text.contains("ACTIONS for @coder"),
        "list header must name card:\n{frame_text}"
    );
    assert!(
        frame_text.contains("checking seats…"),
        "before team load completes, Continue row must show checking seats…:\n{frame_text}"
    );

    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(state.card_actions().is_none(), "Esc must close CardActions");
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(state.selected, 1, "Esc must keep card selection unchanged");

    let mut scoped = PaletteState::new(Mode::Cards, None, "rimz-7552");
    scoped.refresh(cards, true);
    scoped.set_query("#palette-seams".to_owned());
    scoped.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        scoped
            .card_actions()
            .expect("Tab in # worktree scope must open CardActions")
            .input_label(),
        "@coder"
    );

    let mut empty = PaletteState::new(Mode::Cards, None, "rimz-7552");
    empty.refresh(Vec::new(), true);
    empty.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        empty.card_actions().is_none(),
        "Tab with no matching card must not open CardActions"
    );
}

#[test]
fn actions_new_agent_here_seeds_each_checkout_form_with_cursor_before_seed() {
    let mut s = setup();
    s.root = PathBuf::from("/workspace/main");
    s.trees = Some(vec![Tree {
        name: "palette-seams".to_owned(),
        path: PathBuf::from("/workspace/worktrees/palette-seams"),
        branch: "palette-seams".to_owned(),
    }]);

    let worktree_card = actions_test_card(
        "c-wt",
        1,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        None,
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552").with_launch(s.clone());
    state.refresh(vec![worktree_card], true);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(state.mode(), Mode::New);
    assert!(state.card_actions().is_none());
    assert_eq!(state.query, "+ -w palette-seams");
    assert_eq!(state.cursor, 1);
    type_text(&mut state, "cod");
    assert_eq!(
        state.query, "+cod -w palette-seams",
        "typing after seeding must filter profiles before the seeded flag"
    );

    let other_card = actions_test_card(
        "c-other",
        2,
        "@ext",
        "other-repo",
        CardPlace::OtherCheckout {
            path: PathBuf::from("/tmp/other repo"),
        },
        None,
    );
    let mut other_state = PaletteState::new(Mode::Cards, None, "rimz-7552").with_launch(s.clone());
    other_state.refresh(vec![other_card], true);
    other_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    other_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    other_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(other_state.mode(), Mode::New);
    assert_eq!(other_state.query, "+ --cwd '/tmp/other repo'");
    assert_eq!(other_state.cursor, 1);

    let opener_wt = actions_test_card(
        "c-opener",
        3,
        "@opener",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        None,
    );
    let root_card = actions_test_card(
        "c-root",
        4,
        "@witty-lens",
        "root",
        CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: PathBuf::from("/workspace/main"),
        },
        None,
    );
    let mut root_state = PaletteState::new(Mode::Cards, Some(pane(3)), "rimz-7552").with_launch(s);
    root_state.refresh(vec![opener_wt, root_card], true);
    root_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    root_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    root_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    root_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(root_state.mode(), Mode::New);
    assert_eq!(root_state.query, "+");
    assert_eq!(root_state.cursor, 1);
    let action = root_state
        .selected_action()
        .expect("seeded room checkout must yield a launch action");
    assert!(
        !action.args.iter().any(|arg| arg == "-w"),
        "seeding New from a room-checkout card while opened in a worktree must launch in room checkout, not opener worktree: {:?}",
        action.args
    );
}

#[test]
fn actions_muted_rows_show_verbatim_notices_and_run_nothing() {
    let cases: Vec<(&str, Candidate, Option<TeamSeatLoadOutcome>, usize, &str)> = vec![
        (
            "all-live",
            actions_test_card(
                "c2",
                2,
                "@coder",
                "palette-seams",
                CardPlace::Worktree {
                    name: "palette-seams".to_owned(),
                    path: PathBuf::from("/workspace/worktrees/palette-seams"),
                },
                Some(CardCohort {
                    team: "forge".to_owned(),
                    lane: Some("palette-seams".to_owned()),
                    live_roles: vec![
                        "coder".to_owned(),
                        "scout".to_owned(),
                        "reviewer".to_owned(),
                    ],
                    live_ordinals: vec![0, 1, 2],
                    live_count: 3,
                }),
            ),
            Some(TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
                "coder".to_owned(),
                "scout".to_owned(),
                "reviewer".to_owned(),
            ]))),
            2,
            "every forge#palette-seams seat is live; nothing to reopen",
        ),
        (
            "lane-not-worktree",
            actions_test_card(
                "c3",
                3,
                "@coder",
                "forge",
                CardPlace::RoomCheckout {
                    name: "main".to_owned(),
                    path: PathBuf::from("/workspace/main"),
                },
                Some(CardCohort {
                    team: "forge".to_owned(),
                    lane: Some("forge".to_owned()),
                    live_roles: vec!["coder".to_owned()],
                    live_ordinals: vec![0],
                    live_count: 1,
                }),
            ),
            Some(TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
                "coder".to_owned(),
                "scout".to_owned(),
                "reviewer".to_owned(),
            ]))),
            2,
            "forge#forge runs in the room checkout; Continue needs a worktree lane",
        ),
        (
            "lane-other-checkout",
            actions_test_card(
                "c3b",
                30,
                "@coder",
                "forge",
                CardPlace::OtherCheckout {
                    path: PathBuf::from("/tmp/other"),
                },
                Some(CardCohort {
                    team: "forge".to_owned(),
                    lane: Some("forge".to_owned()),
                    live_roles: vec!["coder".to_owned()],
                    live_ordinals: vec![0],
                    live_count: 1,
                }),
            ),
            Some(TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
                "coder".to_owned(),
                "scout".to_owned(),
            ]))),
            2,
            "forge#forge's lane is not a worktree; Continue needs a worktree lane",
        ),
        (
            "no-roles",
            actions_test_card(
                "c5",
                5,
                "@coder",
                "palette-seams",
                CardPlace::Worktree {
                    name: "palette-seams".to_owned(),
                    path: PathBuf::from("/workspace/worktrees/palette-seams"),
                },
                Some(CardCohort {
                    team: "forge".to_owned(),
                    lane: Some("palette-seams".to_owned()),
                    live_roles: Vec::new(),
                    live_ordinals: vec![0],
                    live_count: 1,
                }),
            ),
            Some(TeamSeatLoadOutcome::Loaded(TeamSeats::Cells(vec![
                "claude".to_owned(),
                "codex".to_owned(),
            ]))),
            2,
            "forge#palette-seams has no named roles; Continue reopens seats by role",
        ),
        (
            "checkout-not-published",
            actions_test_card("c4", 4, "@x", "external", CardPlace::Unknown, None),
            None,
            1,
            "@x's checkout is not known; launch from New",
        ),
    ];

    for (label, card, seat_load, row_idx, expected_notice) in cases {
        let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
        state.refresh(vec![card], true);
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        if let Some(outcome) = seat_load {
            assert!(
                state.apply_team_seat_load("forge", outcome),
                "{label}: team seat load must update actions state"
            );
        }
        for _ in 0..row_idx {
            state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
        }
        let footer = state.footer_display();
        assert_eq!(footer.text, "nothing to run", "{label}: muted row footer");
        assert!(
            !footer.enabled,
            "{label}: muted row footer must be disabled"
        );
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
            KeyOutcome::Continue,
            "{label}: Enter on muted row must run nothing"
        );
        assert!(
            state.card_actions().is_some(),
            "{label}: Enter on muted row must stay in CardActions"
        );
        let notice = state
            .active_notice()
            .unwrap_or_else(|| panic!("{label}: expected alarm notice"));
        assert_eq!(notice.tone, NoticeTone::Alarm, "{label}: notice tone");
        assert_eq!(notice.text, expected_notice, "{label}: verbatim notice");
        let frame =
            fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
        assert!(
            !frame.contains("teams resume"),
            "{label}: muted row must not suggest teams resume:\n{frame}"
        );
    }
}

#[test]
fn actions_continue_builds_exact_argv_and_leaves_repeat_record_untouched() {
    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned(), "scout".to_owned()],
            live_ordinals: vec![0, 1],
            live_count: 2,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card], true);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);

    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue,
        "Continue must not launch while seats are still loading"
    );

    assert!(state.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
            "reviewer".to_owned(),
        ]))
    ));
    let footer = state.footer_display();
    assert_eq!(
        footer.text,
        "$ rimz agents forge.reviewer --continue -w palette-seams --bg"
    );
    assert_eq!(footer.muted_suffix, None);
    assert!(footer.enabled);

    let outcome = state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(pending) = outcome else {
        panic!("expected ResumeLaunch for Continue, got {outcome:?}");
    };
    let steps = pending
        .continue_steps()
        .expect("Continue must yield ContinueSeats plan");
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].seat, "forge.reviewer");
    let mut hint_resume = crate::cli::agents_cmd::resume_command(
        "",
        Some(("forge", "reviewer")),
        Some("palette-seams"),
    );
    hint_resume.push("--bg".to_owned());
    assert_eq!(steps[0].resume_args, hint_resume);
    assert_eq!(
        steps[0].fresh_args,
        Some(vec![
            "agents".to_owned(),
            "forge.reviewer".to_owned(),
            "-w".to_owned(),
            "palette-seams".to_owned(),
            "--existing".to_owned(),
            "--bg".to_owned(),
        ])
    );

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let prior = vec!["agents".to_owned(), "launch".to_owned(), "coder".to_owned()];
    record_last_launch_if_succeeded(&last_launch, &prior, &LaunchChildOutcome::Success);

    state.begin_launch(pending.summary);
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(pending.plan, false, |_| {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "exit 0"]);
            cmd
        })
        .unwrap(),
    );
    let t0 = std::time::Instant::now();
    let mut driver = LoopDriver::new(false, t0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while running.is_some() && std::time::Instant::now() < deadline {
        driver.poll_launch_at(&mut running, &last_launch, &mut state, Some(t0));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(running.is_none());
    assert!(
        !state.closed && state.is_waiting_continue_focus(),
        "clean Continue must wait for the reopened seat's pane to publish before closing"
    );
    let reviewer = actions_test_card(
        "c3",
        3,
        "@reviewer",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec![
                "coder".to_owned(),
                "scout".to_owned(),
                "reviewer".to_owned(),
            ],
            live_ordinals: vec![0, 1, 2],
            live_count: 3,
        }),
    );
    state.refresh(vec![reviewer], true);
    let mut focused = Vec::new();
    driver.poll_continue_focus(
        t0 + std::time::Duration::from_millis(50),
        &mut state,
        |action| {
            focused.push(action.args.clone());
            ChildOutcome::Success
        },
    );
    assert_eq!(
        focused,
        vec![vec![
            "pane".to_owned(),
            "focus".to_owned(),
            pane(3).to_string()
        ]]
    );
    assert!(
        state.closed,
        "successful Continue must focus the reopened pane and close palette"
    );
    assert_eq!(
        read_last_launch(&last_launch).unwrap(),
        prior,
        "Continue must leave the repeat record untouched"
    );
}

#[test]
fn actions_continue_yields_per_seat_steps_in_definition_order_and_plus_more_footer() {
    let make_state = |live_roles: Vec<&str>| {
        let card = actions_test_card(
            "c2",
            2,
            "@coder",
            "palette-seams",
            CardPlace::Worktree {
                name: "palette-seams".to_owned(),
                path: PathBuf::from("/workspace/worktrees/palette-seams"),
            },
            Some(CardCohort {
                team: "forge".to_owned(),
                lane: Some("palette-seams".to_owned()),
                live_roles: live_roles.into_iter().map(str::to_owned).collect(),
                live_ordinals: vec![0],
                live_count: 1,
            }),
        );
        let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
        state.refresh(vec![card], true);
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
        assert!(state.apply_team_seat_load(
            "forge",
            TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
                "coder".to_owned(),
                "scout".to_owned(),
                "reviewer".to_owned(),
            ]))
        ));
        state
    };

    let mut state = make_state(vec!["coder"]);
    let footer = state.footer_display();
    assert_eq!(
        footer.text,
        "$ rimz agents forge.scout --continue -w palette-seams --bg"
    );
    assert_eq!(footer.muted_suffix.as_deref(), Some("+1 more"));
    assert!(footer.enabled);

    let config = ThemeConfig::default();
    let palette = rimz::theme::Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let accent = crate::cli::render::tui_color(palette.accent);
    let muted = crate::cli::render::tui_color(palette.muted);
    let buf_l = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let footer_row: String = (0..buf_l.area.width)
        .map(|x| buf_l[(x, 29)].symbol())
        .collect();
    let cmd_col = footer_row
        .find("$ rimz agents forge.scout --continue -w palette-seams")
        .expect("large footer must show first seat continue command");
    let more_col = footer_row
        .find("  +1 more")
        .expect("large footer must show +1 more suffix");
    assert!(
        footer_row.contains("⏎ continue  esc back"),
        "large footer must keep hints: {footer_row:?}"
    );
    let cmd_x = footer_row[..cmd_col].chars().count() as u16;
    let more_x = footer_row[..more_col + 2].chars().count() as u16;
    assert_eq!(buf_l[(cmd_x, 29)].fg, accent);
    assert_eq!(buf_l[(more_x, 29)].fg, muted);

    let buf_s = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let narrow_footer: String = (0..buf_s.area.width)
        .map(|x| buf_s[(x, 15)].symbol())
        .collect();
    assert!(
        narrow_footer.contains("+1 more") && narrow_footer.contains("⏎ continue"),
        "narrow footer must keep +1 more and ⏎ continue: {narrow_footer:?}"
    );

    let frame_l = fixtures::buffer_text(&buf_l);
    assert!(
        frame_l.contains("saved")
            && frame_l.contains("fresh")
            && frame_l.contains("background tab")
            && frame_l.contains("Live seats")
            && frame_l.contains("no prompt"),
        "Continue details must explain resume/fresh/tab/live/no-prompt:\n{frame_l}"
    );

    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("expected ResumeLaunch");
    };
    let steps = pending.continue_steps().expect("expected ContinueSeats");
    assert_eq!(steps.len(), 2);
    for (step, role) in steps.iter().zip(["scout", "reviewer"]) {
        assert_eq!(step.seat, format!("forge.{role}"));
        let mut hint_resume = crate::cli::agents_cmd::resume_command(
            "",
            Some(("forge", role)),
            Some("palette-seams"),
        );
        hint_resume.push("--bg".to_owned());
        assert_eq!(step.resume_args, hint_resume);
        assert_eq!(
            step.fresh_args,
            Some(vec![
                "agents".to_owned(),
                format!("forge.{role}"),
                "-w".to_owned(),
                "palette-seams".to_owned(),
                "--existing".to_owned(),
                "--bg".to_owned(),
            ])
        );
    }

    let mut leader_closed = make_state(vec!["reviewer"]);
    let KeyOutcome::ResumeLaunch(leader_pending) =
        leader_closed.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("expected ResumeLaunch");
    };
    let leader_seats: Vec<&str> = leader_pending
        .continue_steps()
        .expect("expected ContinueSeats")
        .iter()
        .map(|step| step.seat.as_str())
        .collect();
    assert_eq!(leader_seats, vec!["forge.coder", "forge.scout"]);
}

#[test]
fn continue_launch_runs_second_seat_only_after_first_exits_zero_and_closes_when_all_resume() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("invocations.log");
    let started1 = tmp.path().join("started1");
    let release1 = tmp.path().join("release1");
    let last_launch = tmp.path().join("last-launch.json");
    let prior = vec!["agents".to_owned(), "launch".to_owned(), "coder".to_owned()];
    record_last_launch_if_succeeded(&last_launch, &prior, &LaunchChildOutcome::Success);

    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card], true);
    let steps = vec![
        ContinueSeatStep::new("forge", "scout", "palette-seams"),
        ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
    ];
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_for_builder = log_path.clone();
    let started1_for_builder = started1.clone();
    let release1_for_builder = release1.clone();
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(steps)),
            true,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_for_builder)
                    .env("ARGS_LINE", &joined)
                    .env("STARTED1", &started1_for_builder)
                    .env("RELEASE1", &release1_for_builder);
                if joined.contains("forge.scout") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         : > \"$STARTED1\"; \
                         while [ ! -f \"$RELEASE1\" ]; do sleep 0.01; done; \
                         exit 0",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; exit 0",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn continue sequence"),
    );

    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !started1.exists() {
        assert!(Instant::now() < deadline, "seat 1 never started");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..8 {
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(running.is_some(), "must stay running while seat 1 is live");
    assert!(state.is_launching());
    assert_eq!(
        std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["agents forge.scout --continue -w palette-seams --bg"],
        "seat 2 must not start before seat 1 exits 0"
    );

    std::fs::write(&release1, b"go").unwrap();
    let t0 = Instant::now();
    while running.is_some() {
        assert!(Instant::now() < deadline, "continue sequence timed out");
        driver.poll_launch_at(&mut running, &last_launch, &mut state, Some(t0));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !state.closed && state.is_waiting_continue_focus(),
        "clean Continue must wait to focus the first reopened seat's pane"
    );
    let scout = actions_test_card(
        "c5",
        5,
        "@scout",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned(), "scout".to_owned()],
            live_ordinals: vec![0, 1],
            live_count: 2,
        }),
    );
    state.refresh(vec![scout], true);
    let mut focused = Vec::new();
    driver.poll_continue_focus(t0 + Duration::from_millis(50), &mut state, |action| {
        focused.push(action.args.clone());
        ChildOutcome::Success
    });
    assert_eq!(
        focused,
        vec![vec![
            "pane".to_owned(),
            "focus".to_owned(),
            pane(5).to_string()
        ]]
    );
    assert!(
        state.closed,
        "all seats resuming must focus and close palette"
    );
    assert_eq!(
        std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "agents forge.scout --continue -w palette-seams --bg",
            "agents forge.reviewer --continue -w palette-seams --bg",
        ]
    );
    assert_eq!(
        read_last_launch(&last_launch).unwrap(),
        prior,
        "Continue must never overwrite last-launch.json"
    );
}

#[test]
fn continue_launch_records_fresh_start_when_continue_exits_zero_with_fresh_receipt() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("invocations.log");
    let last_launch = tmp.path().join("last-launch.json");
    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_for_builder = log_path.clone();
    let mut running = RunningLaunch::spawn_plan_with_builder(
        LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![ContinueSeatStep::new(
            "forge",
            "scout",
            "palette-seams",
        )])),
        false,
        move |args| {
            let mut cmd = Command::new("/bin/sh");
            let joined = args.join(" ");
            cmd.env("LOG_PATH", &log_for_builder)
                .env("ARGS_LINE", &joined)
                .args([
                    "-c",
                    r#"printf '%s\n' "$ARGS_LINE" >> "$LOG_PATH" && printf 'resuming forge.scout in #palette-seams\nstarted fresh scout (palette-seams)\n\nCheck: rimz teams show forge#palette-seams\nReach: rimz message @scout#palette-seams '\''<text>'\''\n'"#,
                ]);
            cmd
        },
    )
    .expect("spawn exit-0 fresh receipt");

    let deadline = Instant::now() + Duration::from_secs(10);
    let outcome = loop {
        assert!(Instant::now() < deadline, "exit-0 fresh child timed out");
        if let Some(LaunchPollEvent::Exited(outcome)) = running.poll() {
            break outcome;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        outcome,
        LaunchChildOutcome::ContinueOutcome(Box::new(ContinueReport {
            team: "forge".to_owned(),
            lane: "palette-seams".to_owned(),
            opener_label: "@coder".to_owned(),
            seats: vec![ContinueSeatOutcome {
                team: "forge".to_owned(),
                role: "scout".to_owned(),
                lane: "palette-seams".to_owned(),
                seat: "forge.scout".to_owned(),
                kind: SeatOutcomeKind::StartedFresh {
                    reason: ContinueReason::from_fresh_receipt(),
                },
            }],
            stop: ContinueStopKind::Completed,
        }))
    );
    assert_eq!(
        std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["agents forge.scout --continue -w palette-seams --bg"],
        "exit-0 fresh seed must not run the fallback fresh command"
    );

    let mut driver = LoopDriver::new(false, Instant::now());
    let mut slot = None;
    state.finish_launch(outcome);
    driver.poll_launch(&mut slot, &last_launch, &mut state);
    assert!(!state.closed, "fresh seed must keep palette open");
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "forge.scout started fresh: saved session missing".to_owned(),
        })
    );
}

#[test]
fn continue_launch_returns_success_when_continue_exits_zero_with_resumed_receipt() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("invocations.log");
    let log_for_builder = log_path.clone();
    let mut running = RunningLaunch::spawn_plan_with_builder(
        LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![ContinueSeatStep::new(
            "forge",
            "scout",
            "palette-seams",
        )])),
        false,
        move |args| {
            let mut cmd = Command::new("/bin/sh");
            let joined = args.join(" ");
            cmd.env("LOG_PATH", &log_for_builder)
                .env("ARGS_LINE", &joined)
                .args([
                    "-c",
                    r#"printf '%s\n' "$ARGS_LINE" >> "$LOG_PATH" && printf 'resuming forge.scout in #palette-seams\nresumed claude:swift-otter (sess-1)\n\nCheck: rimz teams show forge#palette-seams\nReach: rimz message @scout#palette-seams '\''<text>'\''\n'"#,
                ]);
            cmd
        },
    )
    .expect("spawn exit-0 resumed receipt");

    let deadline = Instant::now() + Duration::from_secs(10);
    let outcome = loop {
        assert!(Instant::now() < deadline, "exit-0 resumed child timed out");
        if let Some(LaunchPollEvent::Exited(outcome)) = running.poll() {
            break outcome;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        outcome,
        LaunchChildOutcome::ContinueClean(Box::new(ContinueReport {
            team: "forge".to_owned(),
            lane: "palette-seams".to_owned(),
            opener_label: "@coder".to_owned(),
            seats: vec![ContinueSeatOutcome {
                team: "forge".to_owned(),
                role: "scout".to_owned(),
                lane: "palette-seams".to_owned(),
                seat: "forge.scout".to_owned(),
                kind: SeatOutcomeKind::Resumed,
            }],
            stop: ContinueStopKind::Completed,
        }))
    );
    assert_eq!(
        std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["agents forge.scout --continue -w palette-seams --bg"]
    );
}

#[test]
fn continue_launch_falls_back_to_fresh_after_failed_continue_and_stays_open_with_warning() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let prior = vec!["agents".to_owned(), "launch".to_owned(), "coder".to_owned()];
    record_last_launch_if_succeeded(&last_launch, &prior, &LaunchChildOutcome::Success);

    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );

    let log_one = tmp.path().join("one.log");
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card.clone()], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_one_b = log_one.clone();
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![ContinueSeatStep::new(
                "forge",
                "reviewer",
                "palette-seams",
            )])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_one_b).env("ARGS_LINE", &joined);
                if args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'rimz: warning: stale index\\n  ignored detail\\nerror: nothing to resume for `forge.reviewer`\\n  launch without --continue\\n' >&2; \
                         exit 1",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; exit 0",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn single fresh fallback"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while running.is_some() {
        assert!(Instant::now() < deadline, "fresh fallback timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !state.closed,
        "fresh fallback must keep palette open on Agents list"
    );
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "forge.reviewer started fresh: no saved session".to_owned(),
        })
    );
    assert_eq!(
        std::fs::read_to_string(&log_one)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "agents forge.reviewer --continue -w palette-seams --bg",
            "agents forge.reviewer -w palette-seams --existing --bg",
        ]
    );
    assert_eq!(read_last_launch(&last_launch).unwrap(), prior);

    let log_two = tmp.path().join("two.log");
    let mut multi = PaletteState::new(Mode::Cards, None, "rimz-7552");
    multi.refresh(vec![card], true);
    multi.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_two_b = log_two.clone();
    let mut running_multi = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_two_b).env("ARGS_LINE", &joined);
                if args.iter().any(|a| a == "--continue") {
                    let msg = if joined.contains("forge.scout") {
                        "error: nothing to resume for scout"
                    } else {
                        "error: transcript missing for reviewer"
                    };
                    cmd.env("ERR_LINE", msg).args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf '%s\\n' \"$ERR_LINE\" >&2; exit 1",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; exit 0",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn multi fresh fallback"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while running_multi.is_some() {
        assert!(Instant::now() < deadline, "multi fresh fallback timed out");
        driver.poll_launch(&mut running_multi, &last_launch, &mut multi);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!multi.closed);
    assert_eq!(multi.mode(), Mode::Cards);
    assert_eq!(
        multi.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "2 seats started fresh".to_owned(),
        })
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut multi, 100, 30, true));
    let left_flat = frame
        .lines()
        .filter_map(|line| line.split_once('│').map(|(lhs, _)| lhs.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    let details_flat = frame
        .lines()
        .filter_map(|line| line.split_once('│').map(|(_, rhs)| rhs.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        left_flat.contains("STARTED FRESH")
            && left_flat.contains("forge#palette-seams")
            && left_flat.contains("⚠ forge.scout")
            && left_flat.contains("started fresh: no saved session")
            && left_flat.contains("⚠ forge.reviewer")
            && left_flat.contains("started fresh: transcript")
            && !details_flat.contains("STARTED FRESH")
            && details_flat.contains("nothing to resume for scout"),
        "wide multi fresh frame must render selectable B3 STARTED FRESH takeover and seat details:\n{frame}"
    );
    multi.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let second_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut multi, 100, 30, true));
    let second_details = second_frame
        .lines()
        .filter_map(|line| line.split_once('│').map(|(_, rhs)| rhs.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        second_details.contains("@reviewer")
            && second_details.contains("transcript missing for reviewer"),
        "moving selection to reviewer must update details pane with full reason:\n{second_frame}"
    );
    multi.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    let narrow = fixtures::buffer_text(&fixtures::render_state_buffer(&mut multi, 60, 16, true));
    let narrow_body = narrow
        .lines()
        .skip(2)
        .take(12)
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    let narrow_footer = narrow.lines().nth(15).expect("narrow footer");
    assert!(
        narrow_body.contains("STARTED FRESH")
            && narrow_body.contains("⚠ forge.scout")
            && narrow_body.contains("started fresh: no saved session")
            && narrow_body.contains("⚠ forge.reviewer")
            && narrow_body.contains("started fresh: transcript")
            && narrow_footer.contains("esc back")
            && narrow_footer.contains("⏎ go to pane")
            && narrow_footer.contains("↑↓ move"),
        "narrow 60x16 multi fresh frame must show both seat lines, classified reasons, and keys:\n{narrow}"
    );
    assert_eq!(
        std::fs::read_to_string(&log_two)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "agents forge.scout --continue -w palette-seams --bg",
            "agents forge.scout -w palette-seams --existing --bg",
            "agents forge.reviewer --continue -w palette-seams --bg",
            "agents forge.reviewer -w palette-seams --existing --bg",
        ]
    );
}

#[test]
fn started_fresh_takeover_scrolls_overflow_and_returns_to_agents_on_esc_and_enter() {
    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        None,
    );
    let report = ContinueReport {
        team: "forge".to_owned(),
        lane: "palette-seams".to_owned(),
        opener_label: "@coder".to_owned(),
        seats: (1..=14)
            .map(|idx| ContinueSeatOutcome {
                team: "forge".to_owned(),
                role: format!("seat{idx}"),
                lane: "palette-seams".to_owned(),
                seat: format!("forge.seat{idx}"),
                kind: SeatOutcomeKind::StartedFresh {
                    reason: ContinueReason {
                        short: format!("reason {idx}"),
                        detail: format!(
                            "no resumable session recorded on seat {idx} in worktree palette-seams"
                        ),
                    },
                },
            })
            .collect(),
        stop: ContinueStopKind::Completed,
    };

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card.clone()], true);
    state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(
        report.clone(),
    )));

    let top = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        top.contains("STARTED FRESH")
            && top.contains("forge.seat1")
            && top.contains("started fresh: reason 1")
            && !top.contains("forge.seat14")
            && top.contains('↓'),
        "overflow takeover must show top seat and down scroll indicator:\n{top}"
    );

    for _ in 0..20 {
        assert_eq!(
            state.handle_key(KeyCode::Down, KeyModifiers::NONE, 12),
            KeyOutcome::Continue
        );
    }
    let bottom = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let bottom_body = bottom
        .lines()
        .skip(2)
        .take(12)
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        bottom_body.contains("forge.seat14")
            && bottom_body.contains("started fresh: reason 14")
            && bottom.contains('↑'),
        "moving selection down must reveal the last seat and show up scroll indicator:\n{bottom}"
    );
    let bottom_wide =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let bottom_details = bottom_wide
        .lines()
        .filter_map(|line| line.split_once('│').map(|(_, rhs)| rhs.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        bottom_details.contains("recorded on seat 14 in worktree palette-seams"),
        "wide details pane must show selected seat's full detail:\n{bottom_wide}"
    );

    for _ in 0..20 {
        assert_eq!(
            state.handle_key(KeyCode::Up, KeyModifiers::NONE, 12),
            KeyOutcome::Continue
        );
    }
    let back_top = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        back_top.contains("STARTED FRESH") && back_top.contains("forge.seat1"),
        "moving back up must return to the header and first seat:\n{back_top}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 12),
        KeyOutcome::Continue
    );
    assert!(!state.closed);
    let after_esc = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        !after_esc.contains("STARTED FRESH") && after_esc.contains("@coder"),
        "Esc must return to the Agents list:\n{after_esc}"
    );

    state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(
        report.clone(),
    )));
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 12),
        KeyOutcome::Continue
    );
    assert!(!state.closed);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "@seat1 is starting; try again in a moment".to_owned(),
        })
    );

    let seat1 = actions_test_card(
        "c9",
        9,
        "@seat1",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned(), "seat1".to_owned()],
            live_ordinals: vec![0, 1],
            live_count: 2,
        }),
    );
    state.refresh(vec![card, seat1], true);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 12),
        KeyOutcome::Activate
    );
    let mut focused = Vec::new();
    state.activate(|action| {
        focused.push(action.args.clone());
        ChildOutcome::Success
    });
    assert_eq!(
        focused,
        vec![vec![
            "pane".to_owned(),
            "focus".to_owned(),
            pane(9).to_string()
        ]]
    );
    assert!(state.closed);

    state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(report)));
    assert_eq!(
        state.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL, 12),
        KeyOutcome::Close
    );
}

#[test]
fn continue_launch_stops_on_failed_fresh_naming_seat_unattempted_count_and_prior_fresh_seats() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );

    let log_a = tmp.path().join("stop_a.log");
    let mut state_a = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state_a.refresh(vec![card.clone()], true);
    state_a.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_a_b = log_a.clone();
    let mut running_a = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_a_b).env("ARGS_LINE", &joined);
                if args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: nothing to resume\\n' >&2; exit 1",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: worktree locked\\n  held by pid 9\\n' >&2; exit 1",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn stop-on-fresh-failure"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while running_a.is_some() {
        assert!(Instant::now() < deadline, "case A timed out");
        driver.poll_launch(&mut running_a, &last_launch, &mut state_a);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state_a.closed);
    assert_eq!(
        std::fs::read_to_string(&log_a)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "agents forge.scout --continue -w palette-seams --bg",
            "agents forge.scout -w palette-seams --existing --bg",
        ],
        "remaining seats must not be attempted after fresh failure"
    );
    let notice_a = state_a.active_notice().expect("alarm notice expected");
    assert_eq!(notice_a.tone, NoticeTone::Alarm);
    assert!(
        notice_a.text.contains("forge.scout")
            && notice_a.text.contains("1 seat not attempted")
            && notice_a.text.contains("worktree locked"),
        "failure notice must name seat, unattempted count, and last error: {:?}",
        notice_a.text
    );
    let frame_a =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state_a, 100, 30, true));
    assert!(
        frame_a.contains("LAUNCH FAILED · exit 1")
            && frame_a.contains("forge.scout")
            && frame_a.contains("1 seat not attempted")
            && frame_a.contains("worktree locked"),
        "failure frame must render LAUNCH FAILED details:\n{frame_a}"
    );

    let log_b = tmp.path().join("stop_b.log");
    let mut state_b = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state_b.refresh(vec![card], true);
    state_b.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_b_b = log_b.clone();
    let mut running_b = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "coder", "palette-seams"),
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_b_b).env("ARGS_LINE", &joined);
                if joined.contains("forge.coder") && args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: nothing to resume for coder\\n' >&2; exit 1",
                    ]);
                } else if joined.contains("forge.coder") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; exit 0",
                    ]);
                } else if args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: nothing to resume for scout\\n' >&2; exit 1",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: tmux session gone\\n' >&2; exit 1",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn fresh-then-failure"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while running_b.is_some() {
        assert!(Instant::now() < deadline, "case B timed out");
        driver.poll_launch(&mut running_b, &last_launch, &mut state_b);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state_b.closed);
    assert_eq!(
        std::fs::read_to_string(&log_b)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "agents forge.coder --continue -w palette-seams --bg",
            "agents forge.coder -w palette-seams --existing --bg",
            "agents forge.scout --continue -w palette-seams --bg",
            "agents forge.scout -w palette-seams --existing --bg",
        ],
        "reviewer must not be attempted after scout failed"
    );
    let notice_b = state_b.active_notice().expect("alarm notice expected");
    assert_eq!(notice_b.tone, NoticeTone::Alarm);
    assert!(
        notice_b.text.contains("forge.scout")
            && notice_b.text.contains("1 seat not attempted")
            && notice_b.text.contains("tmux session gone"),
        "unexpected case B notice: {:?}",
        notice_b.text
    );
    let frame_b =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state_b, 100, 30, true));
    let left_b_flat = frame_b
        .lines()
        .filter_map(|line| line.split_once('│').map(|(lhs, _)| lhs.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    let details_b_flat = frame_b
        .lines()
        .filter_map(|line| line.split_once('│').map(|(_, rhs)| rhs.trim()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        details_b_flat.contains("LAUNCH FAILED · exit 1")
            && details_b_flat.contains("tmux session gone")
            && !details_b_flat.contains("STARTED FRESH")
            && left_b_flat.contains("STARTED FRESH")
            && left_b_flat.contains("⚠ forge.coder")
            && left_b_flat.contains("started fresh: no saved session"),
        "failure after prior fresh seat must show LAUNCH FAILED in details and STARTED FRESH takeover:\n{frame_b}"
    );
    let narrow_b =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state_b, 60, 16, true));
    let narrow_b_body = narrow_b
        .lines()
        .skip(2)
        .take(12)
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        narrow_b_body.contains("STARTED FRESH")
            && narrow_b_body.contains("⚠ forge.coder")
            && narrow_b_body.contains("started fresh: no saved session"),
        "narrow failure after prior fresh seat must show STARTED FRESH takeover:\n{narrow_b}"
    );
}

#[test]
fn continue_launch_does_not_run_fresh_or_remaining_seats_after_declined_question() {
    use rimz::launcher::answer_channel::{ChildMessage, LaunchAsk};
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let ask_json = serde_json::to_string(&ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
        name: "palette-seams".to_owned(),
        path: "/workspace/worktrees/palette-seams".to_owned(),
        text: "worktree is unmanaged".to_owned(),
    }))
    .unwrap();
    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );

    let log_a = tmp.path().join("decline_a.log");
    let mut state_a = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state_a.refresh(vec![card.clone()], true);
    state_a.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_a_b = log_a.clone();
    let ask_a = ask_json.clone();
    let mut running_a = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/bash");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_a_b)
                    .env("ARGS_LINE", &joined)
                    .env("ASK_JSON", &ask_a)
                    .args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         fd=$RIMZ_LAUNCH_ANSWERS; \
                         printf '%s\\n' \"$ASK_JSON\" >&\"$fd\"; \
                         IFS= read -r reply <&\"$fd\"; \
                         case \"$reply\" in *true*) exit 0 ;; *) exit 4 ;; esac",
                    ]);
                cmd
            },
        )
        .expect("spawn decline A"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while state_a.launch_ask().is_none() {
        assert!(
            running_a.is_some(),
            "decline A exited before asking: {:?}",
            state_a.active_notice()
        );
        assert!(Instant::now() < deadline, "ask A never arrived");
        driver.poll_launch(&mut running_a, &last_launch, &mut state_a);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        state_a.handle_key(KeyCode::Char('n'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(false)
    );
    if let Some(child) = running_a.as_mut() {
        child.mark_declining();
        child.send_answer(false).expect("send false");
    }
    while running_a.is_some() {
        assert!(Instant::now() < deadline, "decline A child timed out");
        driver.poll_launch(&mut running_a, &last_launch, &mut state_a);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state_a.closed);
    assert_eq!(
        state_a.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "launch aborted at forge.scout; nothing changed".to_owned(),
        })
    );
    assert_eq!(
        std::fs::read_to_string(&log_a)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["agents forge.scout --continue -w palette-seams --bg"],
        "declining a question must not run fresh fallback or remaining seats"
    );

    let log_b = tmp.path().join("decline_b.log");
    let mut state_b = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state_b.refresh(vec![card], true);
    state_b.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_b_b = log_b.clone();
    let ask_b = ask_json;
    let mut running_b = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/bash");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_b_b)
                    .env("ARGS_LINE", &joined)
                    .env("ASK_JSON", &ask_b);
                if joined.contains("forge.scout") && args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: nothing to resume for scout\\n' >&2; exit 1",
                    ]);
                } else if joined.contains("forge.scout") {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; exit 0",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         fd=$RIMZ_LAUNCH_ANSWERS; \
                         printf '%s\\n' \"$ASK_JSON\" >&\"$fd\"; \
                         IFS= read -r reply <&\"$fd\"; \
                         case \"$reply\" in *true*) exit 0 ;; *) exit 4 ;; esac",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn decline B"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while state_b.launch_ask().is_none() {
        assert!(
            running_b.is_some(),
            "decline B exited before asking: {:?}",
            state_b.active_notice()
        );
        assert!(Instant::now() < deadline, "ask B never arrived");
        driver.poll_launch(&mut running_b, &last_launch, &mut state_b);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        state_b.handle_key(KeyCode::Char('n'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(false)
    );
    assert!(
        state_b.is_launching(),
        "declining a Continue ask must keep launching until the child exits"
    );
    assert_eq!(
        state_b.active_notice(),
        None,
        "declining a Continue ask must not prematurely show launch aborted; nothing changed"
    );
    assert_eq!(
        state_b.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue,
        "Esc right after declining a Continue ask must not close the palette"
    );
    if let Some(child) = running_b.as_mut() {
        child.mark_declining();
        child.send_answer(false).expect("send false");
    }
    while running_b.is_some() {
        assert!(Instant::now() < deadline, "decline B child timed out");
        driver.poll_launch(&mut running_b, &last_launch, &mut state_b);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state_b.closed);
    assert_eq!(
        std::fs::read_to_string(&log_b)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "agents forge.scout --continue -w palette-seams --bg",
            "agents forge.scout -w palette-seams --existing --bg",
            "agents forge.reviewer --continue -w palette-seams --bg",
        ],
        "declining seat 2 must not run seat 2 fresh fallback"
    );
    let notice_b = state_b.active_notice().expect("warn notice expected");
    assert_eq!(notice_b.tone, NoticeTone::Warn);
    assert!(
        notice_b.text.contains("launch aborted at forge.reviewer")
            && notice_b
                .text
                .contains("forge.scout started fresh: no saved session"),
        "declining after prior fresh seat must keep announcing it: {:?}",
        notice_b.text
    );
    let narrow_decline =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state_b, 60, 16, true));
    let narrow_decline_body = narrow_decline
        .lines()
        .skip(2)
        .take(12)
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        narrow_decline_body.contains("STARTED FRESH")
            && narrow_decline_body.contains("⚠ forge.scout")
            && narrow_decline_body.contains("started fresh: no saved session")
            && narrow_decline_body.contains("– forge.reviewer")
            && narrow_decline_body.contains("not reopened: you answered no"),
        "declining after prior fresh seat must open STARTED FRESH takeover:\n{narrow_decline}"
    );
}

#[test]
fn actions_continue_handles_failure_decline_and_refusal_in_cards_mode() {
    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card], true);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "reviewer".to_owned(),
        ])),
    );
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("expected ResumeLaunch");
    };
    state.begin_launch(pending.summary);
    state.finish_launch(LaunchChildOutcome::Failed {
        exit_code: Some(1),
        stderr: "error: worktree locked\n".to_owned(),
    });
    assert!(!state.closed);
    let fail_notice = state
        .active_notice()
        .expect("failed Continue in Cards mode must surface alarm notice");
    assert_eq!(fail_notice.tone, NoticeTone::Alarm);
    assert!(
        fail_notice.text.contains("worktree locked"),
        "unexpected failure notice: {:?}",
        fail_notice.text
    );

    let refusal = rimz::launcher::answer_channel::LaunchRefusal::WorkInProgress {
        name: "palette-seams".to_owned(),
        facts: vec!["1 uncommitted file(s)".to_owned()],
        existing: vec![
            "teams".to_owned(),
            "launch".to_owned(),
            "forge".to_owned(),
            "-w".to_owned(),
            "palette-seams".to_owned(),
            "--existing".to_owned(),
        ],
        resume: None,
    };
    state.finish_launch(LaunchChildOutcome::Refused { refusal });
    assert!(state.launch_refused().is_some());
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let retry_outcome = state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(retry) = retry_outcome else {
        panic!(
            "retry on Continue refusal in Cards mode must run existing argv without switching query, got {retry_outcome:?}"
        );
    };
    assert_eq!(
        retry.single_args().unwrap(),
        &[
            "teams",
            "launch",
            "forge",
            "-w",
            "palette-seams",
            "--existing"
        ]
    );
    assert_eq!(state.mode(), Mode::Cards);
}

#[test]
fn continue_reason_classifier_maps_every_producer_shape_without_cli_advice() {
    let cases = [
        (
            "nothing to resume for `forge.reviewer` in worktree `palette-seams`; launch without `--continue`",
            "no saved session",
            "nothing to resume for `forge.reviewer` in worktree `palette-seams`",
        ),
        (
            "nothing to resume for `triob.scout` in worktree `lively-pilot`; resumable here: triob.reviewer — retry with `rimz agents triob.reviewer --continue`",
            "no saved session",
            "nothing to resume for `triob.scout` in worktree `lively-pilot`",
        ),
        (
            "cannot continue `forge.reviewer` in worktree `palette-seams`; forge.reviewer has no resumable session; use `rimz agents forge.reviewer --resume` to choose a provider session, or `rimz agents forge.reviewer` to launch fresh",
            "its last session cannot be resumed",
            "cannot continue `forge.reviewer` in worktree `palette-seams`: forge.reviewer has no resumable session",
        ),
        (
            "cannot resume `forge.reviewer` in worktree `palette-seams`; still live: @reviewer; close them first or drop `--continue`",
            "seat is still live",
            "cannot resume `forge.reviewer` in worktree `palette-seams`: still live: @reviewer",
        ),
        (
            "cannot verify whether `forge.reviewer` in worktree `palette-seams` members are stopped from a private PID namespace: @reviewer; run from the host room or drop `--continue`",
            "cannot verify seat state",
            "cannot verify whether `forge.reviewer` in worktree `palette-seams` members are stopped from a private PID namespace: @reviewer",
        ),
        (
            "@reviewer's session belongs to claude account `work`, which is not configured (configured: default); re-declare it with `rimz accounts add claude work`, or start a fresh session without it",
            "@reviewer's session belongs to claude account `work`, which is not configured (configured: default)",
            "@reviewer's session belongs to claude account `work`, which is not configured (configured: default)",
        ),
        (
            "@reviewer's session belongs to codex account `work`, and `default` keeps its history apart, so the session cannot resume there; pass an account that shares `work`'s history, or `work` itself",
            "@reviewer's session belongs to codex account `work`, and `default` keeps its history apart, so the session cannot resume there",
            "@reviewer's session belongs to codex account `work`, and `default` keeps its history apart, so the session cannot resume there",
        ),
        (
            "transcript corrupt on disk; run `rimz doctor` for details",
            "transcript corrupt on disk",
            "transcript corrupt on disk",
        ),
    ];

    for (raw, expected_short, expected_detail) in cases {
        let classified = classify_continue_reason(raw);
        assert_eq!(classified.short, expected_short, "short for {raw:?}");
        assert_eq!(classified.detail, expected_detail, "detail for {raw:?}");
        assert!(
            !classified.short.contains("rimz ")
                && !classified.short.contains("--continue")
                && !classified.short.contains("--resume")
                && !classified.detail.contains("rimz ")
                && !classified.detail.contains("--continue")
                && !classified.detail.contains("--resume"),
            "classified output must never carry CLI advice or commands: {classified:?}"
        );
    }

    let fresh_receipt = ContinueReason::from_fresh_receipt();
    assert_eq!(fresh_receipt.short, "saved session missing");
    assert_eq!(fresh_receipt.detail, "its saved session is missing");
}

#[test]
fn agents_mode_ask_and_refusal_say_back_to_the_list() {
    use rimz::launcher::answer_channel::{LaunchAsk, LaunchRefusal};

    let card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        None,
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_resume(
            "forge.scout".to_owned(),
            "#palette-seams".to_owned(),
        ),
    );
    state.open_launch_ask(
        LaunchAsk::UnmanagedCheckout {
            name: "palette-seams".to_owned(),
            path: "/workspace/worktrees/palette-seams".to_owned(),
            text: "worktree is unmanaged".to_owned(),
        },
        &[
            "agents".to_owned(),
            "forge.scout".to_owned(),
            "-w".to_owned(),
            "palette-seams".to_owned(),
        ],
    );
    let ask_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        ask_frame.contains("no, back to the list") && !ask_frame.contains("back to the form"),
        "Agents-mode ask must say back to the list:\n{ask_frame}"
    );

    state.finish_launch(LaunchChildOutcome::Refused {
        refusal: LaunchRefusal::WorkInProgress {
            name: "palette-seams".to_owned(),
            facts: vec!["1 uncommitted file(s)".to_owned()],
            existing: vec![
                "agents".to_owned(),
                "forge.scout".to_owned(),
                "-w".to_owned(),
                "palette-seams".to_owned(),
                "--existing".to_owned(),
            ],
            resume: None,
        },
    });
    let refused_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        refused_frame.contains("back to the list") && !refused_frame.contains("back to the form"),
        "Agents-mode refusal must say back to the list:\n{refused_frame}"
    );
}

#[test]
fn continue_launch_records_was_live_when_existing_fallback_is_already_running() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let coder = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![coder], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                if joined.contains("forge.scout") && args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf 'error: nothing to resume for `forge.scout`\\n' >&2; exit 1",
                    ]);
                } else if joined.contains("forge.scout") {
                    cmd.args([
                        "-c",
                        "printf 'forge#palette-seams is already running\\n' >&2; exit 0",
                    ]);
                } else if args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf 'error: nothing to resume for `forge.reviewer`\\n' >&2; exit 1",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "printf 'launched 1 agent in #palette-seams\\n'; exit 0",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn probe Q5 fallback"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while running.is_some() {
        assert!(Instant::now() < deadline, "probe Q5 run timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state.closed);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "forge.reviewer started fresh: no saved session".to_owned(),
        })
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("✓ forge.scout")
            && frame.contains("was live")
            && frame.contains("⚠ forge.reviewer")
            && frame.contains("started fresh: no saved session"),
        "already-running fallback must render as was live, not started fresh:\n{frame}"
    );
}

#[test]
fn continue_decline_after_earlier_resumed_seat_keeps_resumed_outcome_and_truthful_ask() {
    use rimz::launcher::answer_channel::{ChildMessage, LaunchAsk};
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let ask_json = serde_json::to_string(&ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
        name: "palette-seams".to_owned(),
        path: "/workspace/worktrees/palette-seams".to_owned(),
        text: "worktree is unmanaged".to_owned(),
    }))
    .unwrap();
    let coder = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![coder], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/bash");
                let joined = args.join(" ");
                cmd.env("ASK_JSON", &ask_json);
                if joined.contains("forge.scout") {
                    cmd.args([
                        "-c",
                        "printf 'resumed claude:swift-otter (sess-1)\\n'; exit 0",
                    ]);
                } else {
                    cmd.args([
                        "-c",
                        "fd=$RIMZ_LAUNCH_ANSWERS; \
                         printf '%s\\n' \"$ASK_JSON\" >&\"$fd\"; \
                         IFS= read -r reply <&\"$fd\"; \
                         case \"$reply\" in *true*) exit 0 ;; *) exit 4 ;; esac",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn decline after resumed seat"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.launch_ask().is_none() {
        assert!(running.is_some(), "child exited before asking");
        assert!(Instant::now() < deadline, "ask never arrived");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }

    let ask_wide = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        ask_wide.contains("no, stop here (forge.reviewer stays closed)")
            && ask_wide
                .contains("forge.reviewer is waiting on your answer; forge.scout already started")
            && !ask_wide.contains("nothing has changed yet")
            && !ask_wide.contains("back to the form"),
        "mid-Continue ask after resumed seat must name resumed seat and stop-here row:\n{ask_wide}"
    );
    let ask_narrow =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        ask_narrow.contains("forge.scout already started")
            && !ask_narrow.contains("nothing has changed yet"),
        "narrow mid-Continue ask must never fall back to nothing has changed yet:\n{ask_narrow}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Char('n'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(false)
    );
    if let Some(child) = running.as_mut() {
        child.mark_declining();
        child.send_answer(false).expect("send false");
    }
    while running.is_some() {
        assert!(Instant::now() < deadline, "declining child timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state.closed);
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Muted,
            text: "launch aborted at forge.reviewer; forge.scout resumed".to_owned(),
        })
    );
    let after = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        after.contains("✓ forge.scout")
            && after.contains("resumed")
            && after.contains("– forge.reviewer")
            && after.contains("not reopened: you answered no"),
        "decline after resumed seat must keep resumed seat and declined seat in outcome view:\n{after}"
    );
}

#[test]
fn continue_mid_run_refusal_after_earlier_fresh_seat_preserves_outcomes_and_uses_list_wording() {
    use rimz::launcher::answer_channel::{ChildMessage, LaunchRefusal};
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let refusal_json =
        serde_json::to_string(&ChildMessage::Refused(LaunchRefusal::WorkInProgress {
            name: "palette-seams".to_owned(),
            facts: vec!["1 uncommitted file(s)".to_owned()],
            existing: vec![
                "agents".to_owned(),
                "forge.reviewer".to_owned(),
                "-w".to_owned(),
                "palette-seams".to_owned(),
                "--existing".to_owned(),
                "--bg".to_owned(),
            ],
            resume: None,
        }))
        .unwrap();
    let coder = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![coder], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams"),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/bash");
                let joined = args.join(" ");
                cmd.env("REFUSAL_JSON", &refusal_json);
                if joined.contains("forge.scout") && args.iter().any(|a| a == "--continue") {
                    cmd.args([
                        "-c",
                        "printf 'error: nothing to resume for `forge.scout`\\n' >&2; exit 1",
                    ]);
                } else if joined.contains("forge.scout") {
                    cmd.args(["-c", "printf 'launched 1 agent in #palette-seams\\n'; exit 0"]);
                } else {
                    cmd.args([
                        "-c",
                        "fd=$RIMZ_LAUNCH_ANSWERS; printf '%s\\n' \"$REFUSAL_JSON\" >&\"$fd\"; exit 1",
                    ]);
                }
                cmd
            },
        )
        .expect("spawn refusal after fresh seat"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while running.is_some() {
        assert!(Instant::now() < deadline, "refusal run timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(state.launch_refused().is_some());
    let refused_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        refused_frame.contains("back to the list")
            && !refused_frame.contains("back to the form")
            && refused_frame.contains("forge.scout already started"),
        "mid-Continue refusal must use back to the list and announce earlier fresh seat:\n{refused_frame}"
    );
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    let outcome_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        outcome_frame.contains("STARTED FRESH")
            && outcome_frame.contains("⚠ forge.scout")
            && outcome_frame.contains("started fresh: no saved session")
            && outcome_frame.contains("– forge.reviewer")
            && outcome_frame.contains("not reopened: launch refused"),
        "backing out of mid-Continue refusal must keep earlier fresh start in outcome view:\n{outcome_frame}"
    );
}

#[test]
fn continue_clean_waits_for_published_pane_then_focuses_and_opens_outcome_on_timeout() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let last_launch = tmp.path().join("last-launch.json");
    let wt_place = || CardPlace::Worktree {
        name: "palette-seams".to_owned(),
        path: PathBuf::from("/workspace/worktrees/palette-seams"),
    };
    let coder = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        wt_place(),
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut scout = actions_test_card(
        "c5",
        5,
        "@major-lagoon",
        "palette-seams",
        wt_place(),
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned(), "scout".to_owned()],
            live_ordinals: vec![0, 1],
            live_count: 2,
        }),
    );
    scout.role = Some("scout".to_owned());

    let spawn_clean = || {
        Some(
            RunningLaunch::spawn_plan_with_builder(
                LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                    ContinueSeatStep::new("forge", "scout", "palette-seams"),
                    ContinueSeatStep::new("forge", "reviewer", "palette-seams"),
                ])),
                false,
                |_| {
                    let mut cmd = Command::new("/bin/sh");
                    cmd.args([
                        "-c",
                        "printf 'resumed claude:swift-otter (sess-1)\\n'; exit 0",
                    ]);
                    cmd
                },
            )
            .expect("spawn clean continue"),
        )
    };

    let t0 = Instant::now();
    let mut wait_state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    wait_state.refresh(vec![coder.clone()], true);
    wait_state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let mut running = spawn_clean();
    let mut driver = LoopDriver::new(false, t0);
    let deadline = Instant::now() + Duration::from_secs(10);
    while running.is_some() {
        assert!(Instant::now() < deadline, "clean continue timed out");
        driver.poll_launch_at(&mut running, &last_launch, &mut wait_state, Some(t0));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !wait_state.closed,
        "clean Continue must wait for the first reopened seat's pane to publish before closing"
    );
    let mut focused: Vec<Vec<String>> = Vec::new();
    driver.poll_continue_focus(t0 + Duration::from_millis(200), &mut wait_state, |action| {
        focused.push(action.args.clone());
        ChildOutcome::Success
    });
    assert!(focused.is_empty());
    assert!(!wait_state.closed);

    wait_state.refresh(vec![coder.clone(), scout.clone()], true);
    driver.poll_continue_focus(t0 + Duration::from_millis(250), &mut wait_state, |action| {
        focused.push(action.args.clone());
        ChildOutcome::Success
    });
    assert_eq!(
        focused,
        vec![vec![
            "pane".to_owned(),
            "focus".to_owned(),
            pane(5).to_string()
        ]]
    );
    assert!(
        wait_state.closed,
        "clean Continue must close after focusing the first reopened seat's published pane id"
    );

    let mut timeout_state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    timeout_state.refresh(vec![coder.clone()], true);
    timeout_state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let mut running_t = spawn_clean();
    let mut driver_t = LoopDriver::new(false, t0);
    while running_t.is_some() {
        assert!(Instant::now() < deadline, "timeout continue timed out");
        driver_t.poll_launch_at(&mut running_t, &last_launch, &mut timeout_state, Some(t0));
        std::thread::sleep(Duration::from_millis(5));
    }
    driver_t.poll_continue_focus(t0 + Duration::from_millis(2000), &mut timeout_state, |_| {
        panic!("must not focus before seat is published")
    });
    assert!(!timeout_state.closed);
    let before_pub = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut timeout_state,
        100,
        30,
        true,
    ));
    assert!(
        before_pub.contains("✓ forge.scout")
            && before_pub.contains("resumed")
            && !before_pub.contains("REOPENED")
            && !before_pub.contains("STARTED FRESH"),
        "publish timeout must open outcome view without REOPENED or STARTED FRESH:\n{before_pub}"
    );
    assert_eq!(
        timeout_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(
        timeout_state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Warn,
            text: "@scout is starting; try again in a moment".to_owned(),
        })
    );

    timeout_state.refresh(vec![coder, scout], true);
    let after_pub = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut timeout_state,
        100,
        30,
        true,
    ));
    assert!(
        after_pub.contains(&format!("$ rimz pane focus {}", pane(5)))
            && after_pub.contains("where")
            && after_pub.contains("team"),
        "once published, outcome view must show focus command and where/team details:\n{after_pub}"
    );
    assert_eq!(
        timeout_state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let mut focused_after = Vec::new();
    timeout_state.activate(|action| {
        focused_after.push(action.args.clone());
        ChildOutcome::Success
    });
    assert_eq!(
        focused_after,
        vec![vec![
            "pane".to_owned(),
            "focus".to_owned(),
            pane(5).to_string()
        ]]
    );
    assert!(timeout_state.closed);
}

#[test]
fn continue_seat_step_without_fallback_stops_on_continue_failure() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("no_fallback.log");
    let last_launch = tmp.path().join("last-launch.json");
    let coder = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![coder], true);
    state.begin_launch(
        crate::cli::palette::new_draft::LaunchingSummary::for_continue(
            "forge".to_owned(),
            "palette-seams".to_owned(),
        ),
    );
    let log_for_builder = log_path.clone();
    let mut running = Some(
        RunningLaunch::spawn_plan_with_builder(
            LaunchPlan::continue_seats(ContinuePlan::from_steps(vec![
                ContinueSeatStep::new("forge", "scout", "palette-seams").without_fallback(),
                ContinueSeatStep::new("forge", "reviewer", "palette-seams").without_fallback(),
            ])),
            false,
            move |args| {
                let mut cmd = Command::new("/bin/sh");
                let joined = args.join(" ");
                cmd.env("LOG_PATH", &log_for_builder)
                    .env("ARGS_LINE", &joined)
                    .args([
                        "-c",
                        "printf '%s\\n' \"$ARGS_LINE\" >> \"$LOG_PATH\"; \
                         printf 'error: nothing to resume for `forge.scout` in worktree `palette-seams`; launch without `--continue`\\n' >&2; \
                         exit 1",
                    ]);
                cmd
            },
        )
        .expect("spawn continue without fallback"),
    );
    let mut driver = LoopDriver::new(false, Instant::now());
    let deadline = Instant::now() + Duration::from_secs(10);
    while running.is_some() {
        assert!(Instant::now() < deadline, "without-fallback run timed out");
        driver.poll_launch(&mut running, &last_launch, &mut state);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state.closed);
    assert_eq!(
        std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["agents forge.scout --continue -w palette-seams --bg"],
        "step with fresh_args: None must not invoke --existing or later seats"
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("CONTINUE FAILED")
            && frame.contains("– forge.scout")
            && frame.contains("not reopened: no saved session")
            && frame.contains("– forge.reviewer")
            && frame.contains("not reopened: not attempted"),
        "without-fallback failure must open outcome view with NotReopened rows:\n{frame}"
    );
}

#[test]
fn actions_candidates_extracts_places_and_team_cohorts_from_snapshot() {
    let root = PathBuf::from("/repo/main");
    let wt = PathBuf::from("/repo-worktrees/palette-seams");
    let other = PathBuf::from("/elsewhere/scratch");

    let make_agent = |id: &str,
                      name: &str,
                      path: &Path,
                      lane_json: serde_json::Value,
                      team: Option<&str>,
                      role: Option<&str>| {
        let mut a = rimz::testkit::agent_state("claude", id, jiff::Timestamp::UNIX_EPOCH);
        a.name = Some(name.to_owned());
        a.worktree_path = Some(path.display().to_string());
        a.checkout = Some(path.display().to_string());
        a.lane = Some(serde_json::from_value(lane_json).unwrap());
        a.team = team.map(str::to_owned);
        a.role = role.map(str::to_owned);
        a
    };

    let wt_lane = serde_json::json!({
        "home": "worktree",
        "path": wt.display().to_string(),
    });
    let trunk_team_lane = serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
        "name": "forge",
    });
    let trunk_lane = serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
    });
    let other_lane = serde_json::json!({
        "home": "foreign",
        "path": other.display().to_string(),
    });

    let coder_agent = make_agent(
        "coder-1",
        "coder",
        &wt,
        wt_lane.clone(),
        Some("forge"),
        Some("coder"),
    );
    let scout_agent = make_agent(
        "scout-1",
        "scout",
        &wt,
        wt_lane,
        Some("forge"),
        Some("scout"),
    );
    let trunk_team_agent = make_agent(
        "trunk-coder",
        "coder",
        &root,
        trunk_team_lane,
        Some("forge"),
        Some("coder"),
    );
    let solo_agent = make_agent("solo-1", "witty-lens", &root, trunk_lane, None, None);
    let other_agent = make_agent("other-1", "ext", &other, other_lane, None, None);

    let mut no_checkout_row = row(5, Some("ghost"));
    no_checkout_row.id = "ghost-1".to_owned();
    no_checkout_row.worktree_path = None;
    no_checkout_row.checkout = None;
    no_checkout_row.channel = None;

    let make_row = |id: &str,
                    p: u32,
                    handle: &str,
                    path: &Path,
                    lane: Option<rimz::ids::Lane>,
                    team: Option<&str>| {
        let mut r = row(p, Some(handle));
        r.id = id.to_owned();
        r.worktree_path = Some(path.display().to_string());
        r.checkout = Some(path.display().to_string());
        r.lane = lane;
        if let Some(agent_card) = r.as_agent_mut() {
            agent_card.team = team.map(str::to_owned);
        }
        r
    };

    let make_group = |key: &str,
                      label: &str,
                      kind: &str,
                      place: Option<(&Path, bool)>,
                      team: Option<&str>,
                      root_lane: bool,
                      rows: Vec<SidebarRow>|
     -> SidebarWorktreeGroup {
        serde_json::from_value(serde_json::json!({
            "key": key,
            "label": label,
            "kind": kind,
            "place": place.map(|(p, f)| serde_json::json!({ "path": p, "foreign": f })),
            "team": team,
            "root_lane": root_lane,
            "rows": rows,
            "status_counts": [],
        }))
        .unwrap()
    };

    let wt_group = make_group(
        "channel:palette-seams",
        "palette-seams",
        "channel",
        Some((&wt, false)),
        Some("forge"),
        false,
        vec![
            make_row(
                "coder-1",
                1,
                "coder",
                &wt,
                coder_agent.lane.clone(),
                Some("forge"),
            ),
            make_row(
                "scout-1",
                2,
                "scout",
                &wt,
                scout_agent.lane.clone(),
                Some("forge"),
            ),
        ],
    );
    let trunk_team_group = make_group(
        "channel:forge",
        "forge",
        "channel",
        Some((&root, false)),
        Some("forge"),
        false,
        vec![make_row(
            "trunk-coder",
            3,
            "coder",
            &root,
            trunk_team_agent.lane.clone(),
            Some("forge"),
        )],
    );
    let root_group = make_group(
        &root.display().to_string(),
        "root",
        "worktree",
        Some((&root, false)),
        None,
        true,
        vec![make_row(
            "solo-1",
            4,
            "witty-lens",
            &root,
            solo_agent.lane.clone(),
            None,
        )],
    );
    let ext_group = make_group(
        "external",
        "external",
        "external",
        None,
        None,
        false,
        vec![
            make_row("other-1", 6, "ext", &other, other_agent.lane.clone(), None),
            no_checkout_row,
        ],
    );

    let mut snap = SidebarSnapshot::build_with_agents(
        rimz::ids::WorkspaceId::from_project_root(&root),
        vec![
            coder_agent,
            scout_agent,
            trunk_team_agent,
            solo_agent,
            other_agent,
        ],
        jiff::Timestamp::UNIX_EPOCH,
    )
    .with_project_root(Some(root.clone()))
    .with_worktree_roots(
        vec![root.clone(), wt.clone()],
        std::collections::BTreeMap::from([(wt.clone(), "palette-seams".to_owned())]),
    );
    snap.worktree_groups = vec![wt_group, trunk_team_group, root_group, ext_group].into();

    let extracted = candidates(&snap);
    let by_id = |id: &str| {
        extracted
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("missing candidate {id}"))
    };

    let coder = by_id("coder-1");
    assert_eq!(
        coder.place,
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: wt.clone(),
        }
    );
    let cohort = coder.cohort.as_ref().expect("coder must have team cohort");
    assert_eq!(cohort.team, "forge");
    assert_eq!(cohort.lane.as_deref(), Some("palette-seams"));
    assert_eq!(cohort.live_roles, vec!["coder", "scout"]);

    let trunk_coder = by_id("trunk-coder");
    assert_eq!(
        trunk_coder.place,
        CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: root.clone(),
        }
    );
    let trunk_cohort = trunk_coder
        .cohort
        .as_ref()
        .expect("trunk team seat must have cohort");
    assert_eq!(trunk_cohort.team, "forge");
    assert_eq!(trunk_cohort.lane.as_deref(), Some("forge"));

    assert_eq!(
        by_id("solo-1").place,
        CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: root,
        }
    );
    assert!(by_id("solo-1").cohort.is_none());

    assert_eq!(
        by_id("other-1").place,
        CardPlace::OtherCheckout { path: other }
    );
    assert_eq!(by_id("ghost-1").place, CardPlace::Unknown);
}

#[test]
fn actions_load_team_seats_reads_machine_and_trusted_project_teams_only() {
    const CASE_ENV: &str = "RIMZ_TEST_ACTIONS_LOAD_TEAM_SEATS";
    let test_name = concat!(
        module_path!(),
        "::actions_load_team_seats_reads_machine_and_trusted_project_teams_only"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let home = rimz::disk::paths::rimz_home();
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("teams")).unwrap();
    std::fs::write(
        home.join("agents/dev.md"),
        "---\ndescription: Dev\nharness: claude\n---\nDev.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("teams/forge.md"),
        "---\ndescription: Machine forge\nlayout: 'coder/scout,reviewer'\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: dev\n    owns: [Build]\n  - role: scout\n    profile: dev\n  - role: reviewer\n    profile: dev\n---\nMachine forge.\n",
    )
    .unwrap();

    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/local_team.md"),
        "---\ndescription: Project team\nlayout: 'lead,checker'\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: dev\n    owns: [Build]\n  - role: checker\n    profile: dev\n---\nProject team.\n",
    )
    .unwrap();

    assert_eq!(
        actions::load_team_seats(project.path(), "forge"),
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
            "reviewer".to_owned(),
        ]))
    );
    assert_eq!(
        actions::load_team_seats(project.path(), "local_team"),
        TeamSeatLoadOutcome::NotDefined,
        "untrusted project team must not load or grant trust"
    );
    assert_eq!(
        rimz::trust::status(project.path()).unwrap().state,
        rimz::trust::TrustState::Untrusted
    );

    rimz::trust::grant(project.path()).unwrap();
    assert_eq!(
        actions::load_team_seats(project.path(), "local_team"),
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "lead".to_owned(),
            "checker".to_owned(),
        ]))
    );
}

fn forge_team_spec() -> super::launch::Team {
    super::launch::Team {
        name: "forge".to_owned(),
        layout: "coder/scout,reviewer".to_owned(),
        leader: Some("coder".to_owned()),
        seats: vec![
            super::launch::TeamSeatSpec {
                role: "coder".to_owned(),
                is_leader: true,
                kind: "claude".to_owned(),
                model: "fable".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                previewable: true,
            },
            super::launch::TeamSeatSpec {
                role: "scout".to_owned(),
                is_leader: false,
                kind: "claude".to_owned(),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                previewable: true,
            },
            super::launch::TeamSeatSpec {
                role: "reviewer".to_owned(),
                is_leader: false,
                kind: "claude".to_owned(),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                previewable: true,
            },
        ],
        source: Some("~/.rimz/teams/forge.md".to_owned()),
    }
}

fn team_cohort_card(pane_num: u32, team: &str, lane: &str, role: &str) -> Candidate {
    let checkout = PathBuf::from(format!("/workspace/worktrees/{lane}"));
    Candidate {
        id: format!("{team}-{lane}-{role}"),
        pane: Some(pane(pane_num)),
        target: format!("@{role}#{lane}"),
        agent: true,
        compact: true,
        label: format!("@{role}"),
        name: String::new(),
        role: Some(role.to_owned()),
        kind: "claude".to_owned(),
        status: "running".to_owned(),
        description: String::new(),
        row_description: String::new(),
        worktree: lane.to_owned(),
        branch: lane.to_owned(),
        pr: None,
        group_key: format!("channel:{lane}"),
        checkout: Some(checkout.clone()),
        place: CardPlace::Worktree {
            name: lane.to_owned(),
            path: checkout,
        },
        cohort: Some(actions::CardCohort {
            team: team.to_owned(),
            lane: Some(lane.to_owned()),
            live_roles: vec![role.to_owned()],
            live_ordinals: Vec::new(),
            live_count: 1,
        }),
        team: Some(team.to_owned()),
        status_head: status_head_from_str(true, "running"),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(pane_num as usize),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        unloaded: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: true,
    }
}

#[test]
fn teams_group_appears_after_profiles_filters_by_role_and_shows_live_count() {
    let mut setup = setup();
    setup.teams = vec![
        forge_team_spec(),
        super::launch::Team {
            name: "alpha".to_owned(),
            layout: "lead,checker".to_owned(),
            leader: Some("lead".to_owned()),
            seats: vec![
                super::launch::TeamSeatSpec {
                    role: "lead".to_owned(),
                    is_leader: true,
                    kind: "claude".to_owned(),
                    model: "opus".to_owned(),
                    tier: None,
                    effort: "high".to_owned(),
                    previewable: true,
                },
                super::launch::TeamSeatSpec {
                    role: "checker".to_owned(),
                    is_leader: false,
                    kind: "codex".to_owned(),
                    model: "astra".to_owned(),
                    tier: None,
                    effort: "high".to_owned(),
                    previewable: true,
                },
            ],
            source: Some("~/.rimz/teams/alpha.md".to_owned()),
        },
    ];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(setup);
    state.refresh(
        vec![
            team_cohort_card(1, "forge", "palette-seams", "coder"),
            team_cohort_card(2, "forge", "palette-seams", "scout"),
            team_cohort_card(3, "forge", "engine-dedup", "coder"),
        ],
        true,
    );

    let entries = state.entries();
    let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, vec!["coder", "reviewer", "forge", "alpha"]);
    assert_eq!(entries[2].new_section, Some(NewSection::Teams));
    assert_eq!(entries[3].new_section, Some(NewSection::Teams));

    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        rendered.contains("PROFILES"),
        "missing PROFILES:\n{rendered}"
    );
    assert!(rendered.contains("TEAMS"), "missing TEAMS:\n{rendered}");
    assert!(
        rendered.contains("team · coder/scout,reviewer") && rendered.contains("2 live"),
        "forge row must show layout and live count:\n{rendered}"
    );
    assert!(
        rendered.contains("team · lead,checker"),
        "alpha row must show layout:\n{rendered}"
    );

    press_text(&mut state, "scout");
    let filtered = state.entries();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].label, "forge");
    assert_eq!(filtered[0].new_section, Some(NewSection::Teams));

    let team_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        !team_frame.contains("^s pin") && !team_frame.contains("^x forget"),
        "team footer must omit ^s and ^x:\n{team_frame}"
    );
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, 10);
    assert_eq!(state.active_notice(), None);
}

#[test]
fn teams_best_match_orders_profile_before_same_named_team_and_suggests_team_typo() {
    let mut setup = setup();
    setup.profiles.push(Profile {
        name: "forge".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Solo forge profile.".to_owned(),
    });
    setup.teams = vec![
        forge_team_spec(),
        super::launch::Team {
            name: "anvil".to_owned(),
            layout: "lead".to_owned(),
            leader: Some("lead".to_owned()),
            seats: vec![super::launch::TeamSeatSpec {
                role: "lead".to_owned(),
                is_leader: true,
                kind: "claude".to_owned(),
                model: "opus".to_owned(),
                tier: None,
                effort: "high".to_owned(),
                previewable: true,
            }],
            source: Some("~/.rimz/teams/anvil.md".to_owned()),
        },
    ];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(setup);

    press_text(&mut state, "forge");
    let entries = state.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].new_section, Some(NewSection::BestMatch));
    assert_eq!(entries[1].new_section, Some(NewSection::BestMatch));
    assert!(matches!(entries[0].new_row, Some(NewRowRef::Profile(_))));
    assert!(matches!(entries[1].new_row, Some(NewRowRef::Team(0))));

    state.set_query("+anvli".to_owned());
    let msg = state.list_message().expect("typo message");
    assert_eq!(msg.text, "no matching profile; did you mean anvil?");
}

#[test]
fn launch_setup_loads_machine_and_trusted_project_teams_ordered_by_frecency() {
    const CASE_ENV: &str = "RIMZ_TEST_LAUNCH_SETUP_TEAMS";
    let test_name = concat!(
        module_path!(),
        "::launch_setup_loads_machine_and_trusted_project_teams_ordered_by_frecency"
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let home = rimz::disk::paths::rimz_home();
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("teams")).unwrap();
    std::fs::write(
        home.join("agents/dev.md"),
        "---\ndescription: Dev\nharness: claude\n---\nDev.\n",
    )
    .unwrap();
    for (name, layout) in [
        ("alpha", "lead"),
        ("zeta", "lead"),
        ("forge", "coder,scout"),
    ] {
        let roles = if name == "forge" {
            "  - role: coder\n    profile: dev\n    owns: [Build]\n  - role: scout\n    profile: dev\n"
        } else {
            "  - role: lead\n    profile: dev\n    owns: [Build]\n"
        };
        let leader = if name == "forge" { "coder" } else { "lead" };
        std::fs::write(
            home.join(format!("teams/{name}.md")),
            format!(
                "---\ndescription: {name}\nlayout: '{layout}'\nleader: {leader}\nstages: [Build]\nroles:\n{roles}---\n{name}.\n"
            ),
        )
        .unwrap();
    }

    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/local_team.md"),
        "---\ndescription: Local\nlayout: 'lead'\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: dev\n    owns: [Build]\n---\nLocal.\n",
    )
    .unwrap();

    let now = fixtures::fixture_now();
    rimz::launch_history::record_team("zeta", rimz::launch_history::LaunchOrigin::Palette, now)
        .unwrap();
    rimz::launch_history::record_team("zeta", rimz::launch_history::LaunchOrigin::Palette, now)
        .unwrap();
    rimz::launch_history::record_team("forge", rimz::launch_history::LaunchOrigin::Shell, now)
        .unwrap();

    let (machine, sources) = rimz::config::MachineConfig::load_with_agent_spec_sources().unwrap();
    let ws = rimz::ids::WorkspaceId::from_project_root(project.path());
    let runtime = rimz::RuntimePaths::under(ws.clone(), &home).unwrap();
    let state_paths = rimz::StatePaths::under(ws, &home).unwrap();

    let untrusted = super::launch_setup(
        &machine,
        &sources,
        project.path(),
        &runtime,
        &state_paths,
        rimz::MuxName::Tmux,
        Some(now),
    );
    let untrusted_names: Vec<&str> = untrusted.teams.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(untrusted_names, vec!["zeta", "forge", "alpha", "peer"]);
    assert_eq!(
        rimz::trust::status(project.path()).unwrap().state,
        rimz::trust::TrustState::Untrusted,
        "palette launch_setup must never grant trust"
    );

    rimz::trust::grant(project.path()).unwrap();
    let trusted = super::launch_setup(
        &machine,
        &sources,
        project.path(),
        &runtime,
        &state_paths,
        rimz::MuxName::Tmux,
        Some(now),
    );
    let trusted_names: Vec<&str> = trusted.teams.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        trusted_names,
        vec!["zeta", "forge", "alpha", "local_team", "peer"]
    );
    assert!(trusted.history.recents.is_empty());
    let forge = trusted.team("forge").expect("forge loaded");
    assert_eq!(forge.layout, "coder,scout");
    assert_eq!(forge.leader_role(), Some("coder"));
    assert_eq!(
        forge
            .seats
            .iter()
            .map(|s| s.role.as_str())
            .collect::<Vec<_>>(),
        vec!["coder", "scout"]
    );
    let peer = trusted.team("peer").expect("built-in peer loaded");
    assert!(!peer.seats.is_empty());
    assert!(peer.seats.iter().all(|s| !s.previewable));
}

#[test]
fn team_form_renders_seats_where_open_prompt_also_strip_and_live_lanes() {
    let mut setup = setup();
    setup.root = PathBuf::from("/workspace/main");
    setup.teams = vec![forge_team_spec()];
    setup.trees = Some(vec![
        Tree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
            branch: "palette-seams".to_owned(),
        },
        Tree {
            name: "engine-dedup".to_owned(),
            path: PathBuf::from("/workspace/worktrees/engine-dedup"),
            branch: "engine-dedup".to_owned(),
        },
        Tree {
            name: "stage-file".to_owned(),
            path: PathBuf::from("/workspace/worktrees/stage-file"),
            branch: "stage-file".to_owned(),
        },
    ]);
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(setup);
    state.refresh(
        vec![
            team_cohort_card(1, "forge", "palette-seams", "coder"),
            team_cohort_card(2, "forge", "engine-dedup", "coder"),
        ],
        true,
    );
    press_text(&mut state, "forge");

    let buf_l = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let large = fixtures::buffer_text(&buf_l);
    assert!(
        large.contains("seats   coder ★   fable · high"),
        "missing leader seat row:\n{large}"
    );
    assert!(
        large.contains("scout     opus · high"),
        "missing scout seat row:\n{large}"
    );
    assert!(
        large.contains("reviewer  opus · high"),
        "missing reviewer seat row:\n{large}"
    );
    assert!(large.contains("account —"), "missing account row:\n{large}");
    assert!(
        large.contains("where   main  room checkout, #forge"),
        "missing default team where row:\n{large}"
    );
    assert!(
        large.contains("open    new tab"),
        "missing open row:\n{large}"
    );
    assert!(
        large.contains("prompt  none · goes to coder"),
        "missing leader prompt row:\n{large}"
    );
    assert!(
        large.contains("2 live: #engine-dedup #palette-seams"),
        "missing sorted live lanes footer:\n{large}"
    );

    let theme = PaletteTheme::resolve(&rimz::config::ThemeConfig::default(), true, false);
    let buf_ref = &buf_l;
    let star_cell = (0..buf_ref.area.height)
        .flat_map(|y| (58..buf_ref.area.width).map(move |x| &buf_ref[(x, y)]))
        .find(|cell| cell.symbol() == "★")
        .expect("leader star rendered in details pane");
    assert_eq!(star_cell.style().fg, theme.accent().fg);

    let small = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        small.contains("⇥ 3 seats · main, #forge · new tab"),
        "missing narrow team strip:\n{small}"
    );

    state.set_query("+forge --bg --budget 5 --isolation scoped --channel alpha".to_owned());
    let flagged = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        flagged.contains("where   #alpha  channel"),
        "channel where row missing:\n{flagged}"
    );
    assert!(
        flagged.contains("open    stay here"),
        "stay here open row missing:\n{flagged}"
    );
    assert!(
        flagged.contains("also    --budget 5 --isolation scoped"),
        "also row should carry rare flags without --channel:\n{flagged}"
    );
    assert!(
        !flagged.contains("also    --budget 5 --isolation scoped --channel"),
        "--channel must not duplicate into also:\n{flagged}"
    );

    state.set_query("+forge#stage-file".to_owned());
    let laned = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        laned.contains("where   stage-file  worktree"),
        "team#lane where row missing:\n{laned}"
    );
    assert_eq!(state.footer(), "$ rimz teams launch forge#stage-file");

    state.set_query("+forge 'fix auth'".to_owned());
    let prompted = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        prompted.contains("prompt  fix auth"),
        "positional prompt row missing:\n{prompted}"
    );
    assert_eq!(state.footer(), "$ rimz teams launch forge 'fix auth'");
}

#[test]
fn team_tab_cycles_only_where_open_prompt_and_pickers_round_trip_through_set_team_flag() {
    let mut setup = setup();
    setup.root = PathBuf::from("/workspace/main");
    setup.profiles.push(Profile {
        name: "forge".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Solo forge.".to_owned(),
    });
    setup.teams = vec![forge_team_spec()];
    setup.trees = Some(vec![
        Tree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
            branch: "palette-seams".to_owned(),
        },
        Tree {
            name: "accounts-flake".to_owned(),
            path: PathBuf::from("/workspace/worktrees/accounts-flake"),
            branch: "accounts-flake".to_owned(),
        },
    ]);
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(setup);
    state.refresh(
        vec![team_cohort_card(1, "forge", "palette-seams", "coder")],
        true,
    );
    press_text(&mut state, "forge");
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(state.entries()[state.selected].id, "team:forge");

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Where));
    let where_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        where_frame.contains("+ new worktree")
            && where_frame.contains("name generated · from trunk"),
        "missing + new worktree row:\n{where_frame}"
    );
    assert!(
        where_frame.contains("✓ main") && where_frame.contains("room checkout, lane #forge"),
        "missing checked room checkout row:\n{where_frame}"
    );
    assert!(
        where_frame.contains("FORGE RUNS HERE") && where_frame.contains("1 of 3 live · focuses it"),
        "missing live lane section:\n{where_frame}"
    );
    assert!(
        where_frame.contains("OTHER WORKTREES") && where_frame.contains("accounts-flake"),
        "missing other worktrees section:\n{where_frame}"
    );
    assert!(
        !where_frame.contains("1 live: #palette-seams"),
        "live lanes details block must hide while picker is open:\n{where_frame}"
    );

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Open));
    let open_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        open_frame.contains("new tab")
            && open_frame.contains("stay here")
            && open_frame.contains("a team opens in its own tab"),
        "team open picker mismatch:\n{open_frame}"
    );

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Prompt));
    assert!(state.prompt_editor().is_some());

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Where));
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Prompt));
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    assert_eq!(state.active_form_field(), Some(FormField::Open));
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge --bg");
    assert_eq!(state.footer(), "$ rimz teams launch forge --bg");
    assert_eq!(state.entries()[state.selected].id, "team:forge");

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge --bg -w");
    assert_eq!(state.footer(), "$ rimz teams launch forge -w --bg");

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "palette-seams");
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge --bg -w palette-seams");
    let live_details =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        live_details.contains("where   palette-seams  1 of 3 live")
            && !live_details.contains("continues it"),
        "live lane where detail missing:\n{live_details}"
    );

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "fresh-wt");
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge --bg -w fresh-wt");
    assert_eq!(state.footer(), "$ rimz teams launch forge -w fresh-wt --bg");

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "bad name!");
    let bad_notice = state.active_notice().expect("invalid worktree notice");
    assert_eq!(bad_notice.tone, NoticeTone::Alarm);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge --channel alpha".to_owned());
    state.selected = 1;
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge");
    let notice = state.active_notice().expect("channel removal notice");
    assert_eq!(notice.tone, NoticeTone::Warn);
    assert!(notice.text.contains("--channel"));
    assert_eq!(state.entries()[state.selected].id, "team:forge");

    state.set_query("+forge#palette-seams".to_owned());
    assert_eq!(state.entries()[state.selected].id, "team:forge");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Up, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge");
    assert_eq!(state.entries()[state.selected].id, "team:forge");
}

#[test]
fn team_prompt_editor_and_history_handle_positional_prompt_hyphen_bare_worktree_and_empty_filter() {
    let mut setup = setup();
    setup.profiles.push(Profile {
        name: "forge".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Solo forge.".to_owned(),
    });
    setup.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(setup);

    let team_pos = state
        .entries()
        .iter()
        .position(|entry| entry.id == "team:forge")
        .expect("forge team row in unfiltered list");
    state.selected = team_pos;
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "ship it");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge 'ship it'");
    assert_eq!(state.entries()[state.selected].id, "team:forge");
    assert_eq!(state.footer(), "$ rimz teams launch forge 'ship it'");

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "-v check");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge -- '-v check'");
    assert_eq!(
        state.selected_action().expect("action").args,
        vec!["teams", "launch", "forge", "--", "-v check"]
    );

    state.set_query("+forge -w".to_owned());
    state.selected = 1;
    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "ship it");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(state.query, "+forge --worktree= 'ship it'");
    assert_eq!(
        state.selected_action().expect("action").args,
        vec!["teams", "launch", "forge", "--worktree=", "ship it"]
    );

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    state.handle_key(KeyCode::Char('j'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "second line");
    assert_eq!(
        state.footer(),
        "$ rimz teams launch forge --worktree='' 'ship it…'"
    );

    assert_eq!(
        super::extract_prompt_and_target(&[
            "teams".into(),
            "launch".into(),
            "forge".into(),
            "ship it".into()
        ]),
        Some(("forge".to_owned(), "ship it".to_owned()))
    );
    assert_eq!(
        super::extract_prompt_and_target(&[
            "teams".into(),
            "launch".into(),
            "forge#stage-file".into(),
            "ship it".into()
        ]),
        Some(("forge".to_owned(), "ship it".to_owned()))
    );
    assert_eq!(
        super::extract_prompt_and_target(&[
            "teams".into(),
            "launch".into(),
            "forge".into(),
            "--".into(),
            "-v check".into()
        ]),
        Some(("forge".to_owned(), "-v check".to_owned()))
    );
    assert_eq!(
        super::extract_prompt_and_target(&["teams".into(), "launch".into(), "forge".into()]),
        None
    );
}

#[test]
fn team_per_agent_flags_continue_invalid_worktree_over_cap_and_refusal_retry() {
    let mut setup = setup();
    setup.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(setup);

    for flag in [
        "--model neon",
        "--effort high",
        "--fast",
        "--auto-approve",
        "-n bob",
        "--new-pane",
    ] {
        state.set_query(format!("+forge {flag}"));
        assert!(
            state.selected_action().is_none(),
            "{flag} must block team launch"
        );
        let notice = state.active_notice().expect("per-agent flag notice");
        assert_eq!(notice.tone, NoticeTone::Alarm);
        assert!(
            notice
                .text
                .contains("is per agent; forge's seats keep their own"),
            "unexpected refusal for {flag}: {}",
            notice.text
        );
        let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
        assert!(
            frame.contains("fix the flag"),
            "footer hint missing for {flag}:\n{frame}"
        );
        assert!(
            frame.contains(&format!("$ rimz teams launch forge {flag}")),
            "disabled team command missing for {flag}:\n{frame}"
        );
    }

    state.set_query("+forge --model neon".to_owned());
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("blocked draft");
    assert!(
        draft.form.rows.iter().all(|row| row
            .segments
            .iter()
            .all(|seg| seg.tone == new_draft::FormTone::Faint)),
        "blocked team form rows must be faint"
    );

    state.set_query("+forge --continue".to_owned());
    assert!(state.selected_action().is_none());
    let cont_notice = state.active_notice().expect("--continue notice");
    assert_eq!(cont_notice.tone, NoticeTone::Alarm);
    assert_eq!(
        cont_notice.text,
        "--continue cannot run from the palette; run it in a shell"
    );

    state.set_query("+forge -w 'bad name'".to_owned());
    assert!(state.selected_action().is_none());
    let bad_wt = state
        .resolve_new_draft(&state.entries())
        .expect("bad wt draft");
    assert_eq!(
        bad_wt.block.as_ref().map(|b| b.hint()),
        Some("fix the name")
    );

    let huge = "a".repeat(rimz::harness::prompt_compose::TEXT_PROMPT_LIMIT + 1);
    state.set_query(format!("+forge {huge}"));
    assert!(state.selected_action().is_none());
    let over_cap = state
        .resolve_new_draft(&state.entries())
        .expect("over cap draft");
    assert_eq!(
        over_cap.block.as_ref().map(|b| b.hint()),
        Some("shorten the prompt")
    );

    state.set_query("+forge -w stage-file".to_owned());
    state.finish_launch(LaunchChildOutcome::Refused {
        refusal: rimz::launcher::answer_channel::LaunchRefusal::WorkInProgress {
            name: "stage-file".to_owned(),
            facts: vec!["2 uncommitted file(s)".to_owned()],
            existing: vec![
                "rimz".into(),
                "teams".into(),
                "launch".into(),
                "forge".into(),
                "-w".into(),
                "stage-file".into(),
                "--existing".into(),
            ],
            resume: Some(vec![
                "rimz".into(),
                "teams".into(),
                "resume".into(),
                "forge#stage-file".into(),
            ]),
        },
    });
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.footer(),
        "$ rimz teams launch forge -w stage-file --existing"
    );
    let outcome = state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(outcome, KeyOutcome::Activate);
    assert_eq!(state.query, "+forge -w stage-file --existing");
}

#[test]
fn team_preview_resolves_per_seat_accounts_warnings_states_and_prompt_stability() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use rimz::agents::TierSkipReason;
    use rimz::agents::definition::{PermissionMode, SkippedPresetField};
    use rimz::harness::plan::{CachedAccountStatus, LaunchFinalizeWarning};
    use rimz::ids::LoginKey;
    use rimz::worktree::WorktreeClass;

    use crate::cli::agents_cmd::draft::{AccountLayer, PreviewAccount, PreviewWarning};

    let mut s = setup();
    s.root = PathBuf::from("/workspace/main");
    s.teams = vec![
        forge_team_spec(),
        super::launch::Team {
            name: "peer".to_owned(),
            layout: "agent,agent".to_owned(),
            leader: None,
            seats: vec![
                super::launch::TeamSeatSpec {
                    role: "agent".to_owned(),
                    is_leader: false,
                    kind: String::new(),
                    model: String::new(),
                    tier: None,
                    effort: String::new(),
                    previewable: false,
                },
                super::launch::TeamSeatSpec {
                    role: "agent".to_owned(),
                    is_leader: false,
                    kind: String::new(),
                    model: String::new(),
                    tier: None,
                    effort: String::new(),
                    previewable: false,
                },
            ],
            source: None,
        },
    ];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);

    press_text(&mut state, "peer");
    assert!(
        state.preview_requests_needed().is_empty(),
        "layout-only team must not request per-seat previews"
    );
    assert_eq!(
        state.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, 10),
        KeyOutcome::Continue,
        "^o must stay inert on layout-only team"
    );
    assert!(matches!(
        state.request_launch(Instant::now()),
        super::model::RevalidationDecision::Launch(_)
    ));

    state.set_query("+forge".to_owned());
    let reqs = state.preview_requests_needed();
    assert_eq!(reqs.len(), 3);
    let seats: Vec<Option<&str>> = reqs.iter().map(|r| r.seat.as_deref()).collect();
    assert_eq!(seats, vec![Some("coder"), Some("scout"), Some("reviewer")]);
    assert!(reqs.iter().all(|r| r.key.row_id == "team:forge"));
    assert!(reqs.iter().all(|r| r.query == "rimz teams launch forge"));

    let t0 = Instant::now();
    state.sync_preview_key(Some(reqs[0].key.clone()), t0);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_w = Arc::clone(&calls);
    let mut worker = super::new_draft::PreviewWorker::with_runner(move |req| {
        calls_w.fetch_add(1, Ordering::SeqCst);
        let role = req.seat.as_deref().unwrap_or("");
        let (kind, model, effort) = match role {
            "coder" => ("claude", "fable", "high"),
            "scout" => ("codex", "astra", "medium"),
            _ => ("claude", "opus", "high"),
        };
        let mut p = fixtures::minimal_resolution_preview(kind, Some(model), Some(effort));
        p.account = Some(PreviewAccount {
            login: "claude@work".parse::<LoginKey>().unwrap(),
            layer: AccountLayer::Machine,
            status: CachedAccountStatus::Ready,
            checked_at: None,
        });
        PreviewOutcome::resolved(p)
    });
    assert!(worker.request_immediate_batch(reqs.clone()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || !state.preview_requests_needed().is_empty() {
        worker.poll(&mut state);
        assert!(Instant::now() < deadline, "team preview worker timed out");
        std::thread::yield_now();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let collapsed =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        collapsed.contains("account claude@work")
            && collapsed.contains("machine")
            && !collapsed.contains("coder   claude@work"),
        "identical seat accounts must collapse onto one line:\n{collapsed}"
    );
    assert!(
        collapsed.contains("scout     astra · medium"),
        "resolved seat model and effort must replace static fallback:\n{collapsed}"
    );
    assert!(
        collapsed.contains("^o plan"),
        "fresh team preview must offer ^o plan:\n{collapsed}"
    );

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "audit the cache");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(
        state.preview_requests_needed().is_empty(),
        "prompt edits must keep fresh team previews valid"
    );

    state.set_query("+forge -w old-spike".to_owned());
    let wt_reqs = state.preview_requests_needed();
    assert_eq!(wt_reqs.len(), 3);
    state.sync_preview_key(Some(wt_reqs[0].key.clone()), t0 + Duration::from_millis(10));
    assert!(!state.tick_preview_resolving(t0 + Duration::from_millis(159)));
    let resolving_early =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        resolving_early.contains("claude@work"),
        "before 150ms resolving must keep prior faint account:\n{resolving_early}"
    );
    assert!(state.tick_preview_resolving(t0 + Duration::from_millis(160)));
    let resolving_slow =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        resolving_slow.contains("account resolving…"),
        "at 150ms resolving must show account resolving…:\n{resolving_slow}"
    );

    let mut coder_p = fixtures::minimal_resolution_preview("claude", Some("fable"), Some("high"));
    coder_p.account = Some(PreviewAccount {
        login: "claude@work".parse::<LoginKey>().unwrap(),
        layer: AccountLayer::Machine,
        status: CachedAccountStatus::Ready,
        checked_at: None,
    });
    coder_p.place = Some(WorktreeClass::Unmanaged);
    coder_p.warnings.push(PreviewWarning::ModelMayRefuseEffort {
        model: "fable".to_owned(),
        effort: "high".to_owned(),
    });

    let mut scout_p = fixtures::minimal_resolution_preview("codex", Some("astra"), Some("high"));
    scout_p.account = Some(PreviewAccount {
        login: "codex@rimio".parse::<LoginKey>().unwrap(),
        layer: AccountLayer::Machine,
        status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
        checked_at: None,
    });
    scout_p.place = Some(WorktreeClass::Unmanaged);
    scout_p.warnings = vec![
        PreviewWarning::AccountUnavailable {
            login: "codex@rimio".parse::<LoginKey>().unwrap(),
            reason: TierSkipReason::LoggedOut,
            checked_at: None,
        },
        PreviewWarning::Finalize(LaunchFinalizeWarning::PermissionModeRemapped {
            profile: "scout".to_owned(),
            agent: "codex",
            requested: PermissionMode::AutoApprove,
            effective: PermissionMode::Auto,
        }),
    ];

    let mut reviewer_p = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    reviewer_p.account = Some(PreviewAccount {
        login: "claude@work".parse::<LoginKey>().unwrap(),
        layer: AccountLayer::Machine,
        status: CachedAccountStatus::Ready,
        checked_at: None,
    });
    reviewer_p.place = Some(WorktreeClass::Unmanaged);
    reviewer_p.warnings.push(PreviewWarning::Finalize(
        LaunchFinalizeWarning::SkippedField {
            profile: "reviewer".to_owned(),
            agent: "claude",
            field: SkippedPresetField::CodeMode,
        },
    ));

    for (req, preview) in [
        (&wt_reqs[0], coder_p),
        (&wt_reqs[1], scout_p),
        (&wt_reqs[2], reviewer_p),
    ] {
        assert!(state.apply_preview_result(super::new_draft::PreviewResult {
            key: req.key.clone(),
            seat: req.seat.clone(),
            outcome: PreviewOutcome::resolved(preview),
            resolved_at: t0 + Duration::from_millis(200),
        }));
    }

    let split_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        split_buf.contains("account claude@work")
            && split_buf.contains("codex@rimio ⚠")
            && split_buf.matches("claude@work").count() == 1,
        "distinct seat accounts must deduplicate matching accounts and list each distinct account:\n{split_buf}"
    );
    assert!(
        split_buf.contains("coder ★   fable · high ⚠")
            && split_buf.contains("scout     astra · high ⚠")
            && split_buf.contains("reviewer  opus · high")
            && !split_buf.contains("reviewer  opus · high ⚠"),
        "only seats with row warnings must carry ⚠:\n{split_buf}"
    );
    assert!(
        split_buf.contains("where   old-spike  not managed"),
        "unmanaged worktree preview must render not managed:\n{split_buf}"
    );
    assert!(
        split_buf.contains("⚠ @coder: fable may refuse effort high")
            && split_buf.contains("⚠ @scout: codex@rimio is logged out")
            && split_buf.contains("⚠ @scout: auto-approve is not on codex;")
            && split_buf.contains("+1 more in the plan · ^o"),
        "team warnings must be seat-prefixed in seat order with overflow:\n{split_buf}"
    );

    let narrow = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let narrow_strip = narrow.lines().nth(14).expect("row 14 strip");
    assert!(
        narrow_strip.contains("⚠ @coder: fable may refuse effort high")
            && narrow_strip.contains("+3"),
        "narrow warning strip must show first seat-prefixed warning and +3:\n{narrow}"
    );

    state.set_query("+forge --budget 5".to_owned());
    let ref_reqs = state.preview_requests_needed();
    state.sync_preview_key(Some(ref_reqs[0].key.clone()), t0 + Duration::from_secs(1));
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: ref_reqs[0].key.clone(),
        seat: ref_reqs[0].seat.clone(),
        outcome: PreviewOutcome::Refused("coder seat refused".to_owned()),
        resolved_at: t0 + Duration::from_secs(1),
    });
    assert!(state.selected_action().is_none());
    let ref_notice = state.active_notice().expect("seat refusal notice");
    assert_eq!(ref_notice.tone, NoticeTone::Alarm);
    assert_eq!(ref_notice.text, "coder seat refused");

    state.set_query("+forge --budget 10".to_owned());
    let err_reqs = state.preview_requests_needed();
    state.sync_preview_key(Some(err_reqs[0].key.clone()), t0 + Duration::from_secs(2));
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: err_reqs[0].key.clone(),
        seat: err_reqs[0].seat.clone(),
        outcome: PreviewOutcome::Failed {
            reason: "accounts cache unreadable".to_owned(),
            detail: None,
        },
        resolved_at: t0 + Duration::from_secs(2),
    });
    assert!(
        state.selected_action().is_some(),
        "seat preview error must still allow Enter to launch"
    );
    let err_notice = state.active_notice().expect("seat error notice");
    assert_eq!(err_notice.tone, NoticeTone::Warn);
    assert_eq!(
        err_notice.text,
        "preview failed: accounts cache unreadable · ⏎ still launches"
    );
}

#[test]
fn team_enter_revalidation_checks_all_seats_as_one_and_stops_once_on_new_warning() {
    use std::time::{Duration, Instant};

    use rimz::agents::TierSkipReason;
    use rimz::ids::LoginKey;

    use super::model::{PreviewApplyOutcome, RevalidationDecision, RevalidationTick};
    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    press_text(&mut state, "forge");

    let t0 = Instant::now();
    let reqs = state.preview_requests_needed();
    assert_eq!(reqs.len(), 3);
    state.sync_preview_key(Some(reqs[0].key.clone()), t0);
    for req in &reqs {
        state.apply_preview_result(super::new_draft::PreviewResult {
            key: req.key.clone(),
            seat: req.seat.clone(),
            outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "claude",
                Some("opus"),
                Some("high"),
            )),
            resolved_at: t0,
        });
    }

    assert!(
        matches!(
            state.request_launch(t0 + Duration::from_secs(29)),
            RevalidationDecision::Launch(_)
        ),
        "fresh preview on all 3 seats must launch directly"
    );

    let check_reqs = match state.request_launch(t0 + Duration::from_secs(30)) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("stale team preview must check all seats, got {other:?}"),
    };
    assert_eq!(check_reqs.len(), 3);
    assert_eq!(
        state
            .checking_status()
            .expect("checking status")
            .footer_text(),
        "checking forge…"
    );

    assert_eq!(
        state.apply_preview_result_checked(super::new_draft::PreviewResult {
            key: check_reqs[2].key.clone(),
            seat: check_reqs[2].seat.clone(),
            outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "claude",
                Some("opus"),
                Some("high"),
            )),
            resolved_at: t0 + Duration::from_secs(31),
        }),
        PreviewApplyOutcome::Updated
    );
    assert!(state.is_checking());
    assert_eq!(
        state.apply_preview_result_checked(super::new_draft::PreviewResult {
            key: check_reqs[0].key.clone(),
            seat: check_reqs[0].seat.clone(),
            outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "claude",
                Some("opus"),
                Some("high"),
            )),
            resolved_at: t0 + Duration::from_secs(31),
        }),
        PreviewApplyOutcome::Updated
    );
    assert!(state.is_checking());
    let final_ok = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_reqs[1].key.clone(),
        seat: check_reqs[1].seat.clone(),
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        )),
        resolved_at: t0 + Duration::from_secs(31),
    });
    assert!(
        matches!(final_ok, PreviewApplyOutcome::Launch(_)),
        "all seats returning cleanly out of order must launch: {final_ok:?}"
    );
    assert!(!state.is_checking());

    let check_reqs2 = match state.request_launch(t0 + Duration::from_secs(70)) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("stale team preview must check again, got {other:?}"),
    };
    for req in [&check_reqs2[0], &check_reqs2[2]] {
        assert_eq!(
            state.apply_preview_result_checked(super::new_draft::PreviewResult {
                key: req.key.clone(),
                seat: req.seat.clone(),
                outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                    "claude",
                    Some("opus"),
                    Some("high"),
                )),
                resolved_at: t0 + Duration::from_secs(71),
            }),
            PreviewApplyOutcome::Updated
        );
    }
    let mut warned_scout =
        fixtures::minimal_resolution_preview("codex", Some("astra"), Some("high"));
    warned_scout
        .warnings
        .push(PreviewWarning::AccountUnavailable {
            login: "codex@rimio".parse::<LoginKey>().unwrap(),
            reason: TierSkipReason::LoggedOut,
            checked_at: None,
        });
    assert_eq!(
        state.apply_preview_result_checked(super::new_draft::PreviewResult {
            key: check_reqs2[1].key.clone(),
            seat: check_reqs2[1].seat.clone(),
            outcome: PreviewOutcome::resolved(warned_scout),
            resolved_at: t0 + Duration::from_secs(71),
        }),
        PreviewApplyOutcome::Updated
    );
    assert!(!state.is_checking());
    let notice = state.active_notice().expect("new team warning notice");
    assert_eq!(notice.tone, NoticeTone::Warn);
    assert_eq!(
        notice.text,
        "new since you looked: @scout: codex@rimio is logged out"
    );
    let rendered = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        rendered.contains("⏎ launch anyway"),
        "stopped team check must offer launch anyway:\n{rendered}"
    );
    assert!(
        matches!(
            state.request_launch(t0 + Duration::from_secs(72)),
            RevalidationDecision::Launch(_)
        ),
        "second Enter must launch immediately"
    );

    let check_reqs3 = match state.request_launch(t0 + Duration::from_secs(110)) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("stale team preview must check, got {other:?}"),
    };
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert!(!state.is_checking());

    let _ = state.request_launch(t0 + Duration::from_secs(111));
    assert!(matches!(
        state.tick_revalidation(t0 + Duration::from_secs(114)),
        RevalidationTick::TimedOut(_)
    ));

    let _ = state.request_launch(t0 + Duration::from_secs(115));
    for req in [&check_reqs3[0], &check_reqs3[2]] {
        let _ = state.apply_preview_result_checked(super::new_draft::PreviewResult {
            key: req.key.clone(),
            seat: req.seat.clone(),
            outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "claude",
                Some("opus"),
                Some("high"),
            )),
            resolved_at: t0 + Duration::from_secs(116),
        });
    }
    let refused = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_reqs3[1].key.clone(),
        seat: check_reqs3[1].seat.clone(),
        outcome: PreviewOutcome::Refused("scout seat refused".to_owned()),
        resolved_at: t0 + Duration::from_secs(116),
    });
    assert_eq!(refused, PreviewApplyOutcome::Updated);
    assert!(state.selected_action().is_none());
    assert_eq!(
        state.active_notice().map(|n| n.text),
        Some("scout seat refused".to_owned())
    );
}

#[test]
fn team_revalidation_does_not_treat_unshown_partial_seat_warnings_as_already_shown() {
    use std::time::{Duration, Instant};

    use rimz::agents::TierSkipReason;
    use rimz::ids::LoginKey;

    use super::model::{PreviewApplyOutcome, RevalidationDecision};
    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    press_text(&mut state, "forge");

    let t0 = Instant::now();
    let reqs = state.preview_requests_needed();
    assert_eq!(reqs.len(), 3);
    state.sync_preview_key(Some(reqs[0].key.clone()), t0);

    let mut warned_scout =
        fixtures::minimal_resolution_preview("codex", Some("astra"), Some("high"));
    warned_scout
        .warnings
        .push(PreviewWarning::AccountUnavailable {
            login: "codex@rimio".parse::<LoginKey>().unwrap(),
            reason: TierSkipReason::LoggedOut,
            checked_at: None,
        });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: reqs[1].key.clone(),
        seat: reqs[1].seat.clone(),
        outcome: PreviewOutcome::resolved(warned_scout.clone()),
        resolved_at: t0,
    });

    let before_enter =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        !before_enter.contains("logged out"),
        "partial team preview must not render seat warnings:\n{before_enter}"
    );

    let check_reqs = match state.request_launch(t0 + Duration::from_secs(1)) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("partial team preview must recheck all seats, got {other:?}"),
    };
    for req in [&check_reqs[0], &check_reqs[2]] {
        assert_eq!(
            state.apply_preview_result_checked(super::new_draft::PreviewResult {
                key: req.key.clone(),
                seat: req.seat.clone(),
                outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                    "claude",
                    Some("opus"),
                    Some("high"),
                )),
                resolved_at: t0 + Duration::from_secs(2),
            }),
            PreviewApplyOutcome::Updated
        );
    }
    let last = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_reqs[1].key.clone(),
        seat: check_reqs[1].seat.clone(),
        outcome: PreviewOutcome::resolved(warned_scout.clone()),
        resolved_at: t0 + Duration::from_secs(2),
    });
    assert_eq!(
        last,
        PreviewApplyOutcome::Updated,
        "warning never shown on the form must stop launch as new since you looked"
    );
    let notice = state.active_notice().expect("new team warning notice");
    assert_eq!(notice.tone, NoticeTone::Warn);
    assert_eq!(
        notice.text,
        "new since you looked: @scout: codex@rimio is logged out"
    );

    let mut failed_sibling = PaletteState::new(Mode::New, None, "rimz-7552").with_launch({
        let mut s2 = setup();
        s2.teams = vec![forge_team_spec()];
        s2
    });
    press_text(&mut failed_sibling, "forge");
    let reqs2 = failed_sibling.preview_requests_needed();
    failed_sibling.sync_preview_key(Some(reqs2[0].key.clone()), t0);
    failed_sibling.apply_preview_result(super::new_draft::PreviewResult {
        key: reqs2[0].key.clone(),
        seat: reqs2[0].seat.clone(),
        outcome: PreviewOutcome::Failed {
            reason: "accounts cache unreadable".to_owned(),
            detail: None,
        },
        resolved_at: t0,
    });
    failed_sibling.apply_preview_result(super::new_draft::PreviewResult {
        key: reqs2[1].key.clone(),
        seat: reqs2[1].seat.clone(),
        outcome: PreviewOutcome::resolved(warned_scout.clone()),
        resolved_at: t0,
    });
    failed_sibling.apply_preview_result(super::new_draft::PreviewResult {
        key: reqs2[2].key.clone(),
        seat: reqs2[2].seat.clone(),
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        )),
        resolved_at: t0,
    });
    let check_reqs2 = match failed_sibling.request_launch(t0 + Duration::from_secs(1)) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("errored team preview must recheck, got {other:?}"),
    };
    for req in [&check_reqs2[0], &check_reqs2[2]] {
        let _ = failed_sibling.apply_preview_result_checked(super::new_draft::PreviewResult {
            key: req.key.clone(),
            seat: req.seat.clone(),
            outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
                "claude",
                Some("opus"),
                Some("high"),
            )),
            resolved_at: t0 + Duration::from_secs(2),
        });
    }
    let last2 = failed_sibling.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_reqs2[1].key.clone(),
        seat: check_reqs2[1].seat.clone(),
        outcome: PreviewOutcome::resolved(warned_scout),
        resolved_at: t0 + Duration::from_secs(2),
    });
    assert_eq!(
        last2,
        PreviewApplyOutcome::Updated,
        "warnings hidden by sibling preview error must still stop launch as unseen"
    );
}

#[test]
fn team_revalidation_timeout_blocks_when_any_seat_already_refused() {
    use std::time::{Duration, Instant};

    use super::model::{PreviewApplyOutcome, RevalidationDecision, RevalidationTick};

    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    press_text(&mut state, "forge");

    let t0 = Instant::now();
    let check_reqs = match state.request_launch(t0) {
        RevalidationDecision::Check(reqs) => reqs,
        other => panic!("unresolved team must check seats, got {other:?}"),
    };
    assert_eq!(
        state.apply_preview_result_checked(super::new_draft::PreviewResult {
            key: check_reqs[1].key.clone(),
            seat: check_reqs[1].seat.clone(),
            outcome: PreviewOutcome::Refused("scout seat refused".to_owned()),
            resolved_at: t0 + Duration::from_secs(1),
        }),
        PreviewApplyOutcome::Updated
    );
    assert!(state.is_checking());

    let tick = state.tick_revalidation(t0 + Duration::from_secs(3));
    assert_eq!(
        tick,
        RevalidationTick::Redraw,
        "timeout after a seat refusal must stay refused instead of launching"
    );
    assert!(!state.is_checking());
    assert!(
        state.selected_action().is_none(),
        "refused seat must keep Enter blocked after timeout"
    );
    let notice = state.active_notice().expect("refused notice");
    assert_eq!(notice.tone, NoticeTone::Alarm);
    assert_eq!(notice.text, "scout seat refused");
}

#[test]
fn team_plan_view_explains_every_seat_renders_blocks_and_launches() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::model::RevalidationDecision;
    use super::plan::{ExplainChildOutcome, RunningExplain};

    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    press_text(&mut state, "forge --isolation scoped --budget 5 'ship it'");

    let t0 = Instant::now();
    assert_eq!(
        state.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, 10),
        KeyOutcome::OpenPlan,
        "^o must open plan view on a role-backed team"
    );
    let target = state
        .open_plan_view(t0)
        .expect("team plan target must open");
    assert_eq!(
        target.explain_command(),
        "rimz agents explain forge.<role> --isolation scoped --budget 5"
    );
    assert_eq!(
        target.explain_json_argvs(),
        vec![
            vec![
                "agents",
                "explain",
                "forge.coder",
                "--isolation",
                "scoped",
                "--budget",
                "5",
                "--json",
            ],
            vec![
                "agents",
                "explain",
                "forge.scout",
                "--isolation",
                "scoped",
                "--budget",
                "5",
                "--json",
            ],
            vec![
                "agents",
                "explain",
                "forge.reviewer",
                "--isolation",
                "scoped",
                "--budget",
                "5",
                "--json",
            ],
        ]
    );

    let seat_json = |role: &str, kind: &str, model: &str, account: &str| {
        serde_json::json!({
            "isolation": "scoped",
            "isolation_source": "flag --isolation",
            "target": format!("forge.{role}"),
            "kind": kind,
            "account": account,
            "cwd": "/workspace/main",
            "mode": "auto",
            "model": model,
            "effort": "high",
            "effort_source": "profile",
            "budget": "5",
            "program": kind,
            "provider_argv": [kind, "--model", model],
            "argv": [kind, "--model", model],
            "prompt": {},
            "warnings": [],
        })
        .to_string()
    };
    let ok_cmds: Vec<Command> = [
        ("coder", "claude", "fable", "claude@work"),
        ("scout", "codex", "astra", "codex@rimio"),
        ("reviewer", "claude", "opus", "claude@work"),
    ]
    .into_iter()
    .map(|(role, kind, model, account)| {
        let json = seat_json(role, kind, model, account);
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf '%s' \"$1\"", "sh", &json]);
        cmd
    })
    .collect();
    let mut runner = RunningExplain::spawn_commands(ok_cmds).expect("spawn team explain");
    let deadline = Instant::now() + Duration::from_secs(5);
    let outcome = loop {
        if let Some(done) = runner.poll() {
            break done;
        }
        assert!(Instant::now() < deadline, "team explain runner timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let loaded_plans = match outcome {
        ExplainChildOutcome::LoadedTeam(p) => p,
        other => panic!("expected LoadedTeam, got {other:?}"),
    };
    assert_eq!(loaded_plans.len(), 3);
    assert_eq!(loaded_plans[1].target, "forge.scout");

    let mut fail_cmd = Command::new("/bin/sh");
    fail_cmd.args(["-c", "echo 'seat failed' >&2; exit 2"]);
    let mut fail_runner =
        RunningExplain::spawn_commands(vec![fail_cmd]).expect("spawn failing explain");
    let fail_deadline = Instant::now() + Duration::from_secs(5);
    let fail_outcome = loop {
        if let Some(done) = fail_runner.poll() {
            break done;
        }
        assert!(Instant::now() < fail_deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(fail_outcome, ExplainChildOutcome::Failed { .. }));

    state.set_plan_loaded_team_for_test(loaded_plans, t0);
    let top_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let top_footer = top_buf.lines().last().unwrap_or("");
    let wide_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 125, 30, true));
    assert!(
        wide_buf.contains(
            "PLAN  forge (3 seats) · as `rimz agents explain forge.<role> --isolation scoped --budget 5` resolves each seat now"
        ),
        "missing team plan intro:\n{wide_buf}"
    );
    assert!(
        top_buf.contains(
            "PLAN  forge (3 seats) · as `rimz agents explain forge.<role> --isolation scoped --budget 5`"
        ),
        "missing team plan intro at 100 cols:\n{top_buf}"
    );
    assert!(
        top_buf.contains("@coder ★") && top_buf.contains("forge.coder"),
        "missing leader block:\n{top_buf}"
    );
    assert!(
        top_buf.contains("task prompt 7 B"),
        "leader seat must carry task prompt bytes:\n{top_buf}"
    );
    assert!(
        top_footer.contains("$ rimz teams launch forge --isolation scoped --budget 5 'ship it'")
            && !top_footer.contains("agents explain"),
        "team plan footer must show launch command:\n{top_footer}"
    );
    assert!(
        top_footer.contains("⏎ launch  esc back  ↑↓ scroll"),
        "missing plan footer hints:\n{top_footer}"
    );
    let narrow_buf =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        narrow_buf.contains("PLAN  forge · 3 seats") && !narrow_buf.contains("rimz agents explain"),
        "narrow team plan header must omit explain command:\n{narrow_buf}"
    );

    let full_buf = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 90, true));
    assert!(
        full_buf.contains("@scout") && full_buf.contains("forge.scout"),
        "missing scout block:\n{full_buf}"
    );
    assert!(
        full_buf.contains("@reviewer") && full_buf.contains("forge.reviewer"),
        "missing reviewer block:\n{full_buf}"
    );
    assert_eq!(
        full_buf.matches("task prompt 7 B").count(),
        1,
        "only the leader seat may include the task prompt:\n{full_buf}"
    );
    assert!(
        full_buf.contains("where, open and prompt do not change a plan"),
        "missing team closing line:\n{full_buf}"
    );

    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    assert!(
        matches!(
            state.request_launch(t0 + Duration::from_secs(10)),
            RevalidationDecision::Launch(_)
        ),
        "fresh team plan must launch directly"
    );
    let stale_check = state.request_launch(t0 + Duration::from_secs(35));
    match stale_check {
        RevalidationDecision::Check(reqs) => assert_eq!(reqs.len(), 3),
        other => panic!("stale team plan must revalidate all 3 seats, got {other:?}"),
    }
}

#[test]
fn team_repeat_record_writes_kind_replays_options_and_keeps_legacy_records_working() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("last-launch.json");

    let team_args: Vec<String> = [
        "teams",
        "launch",
        "forge",
        "-w",
        "stage-file",
        "--bg",
        "--budget",
        "5",
        "ship it",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    record_last_launch_if_succeeded(&path, &team_args, &LaunchChildOutcome::Success);
    let raw_team: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw_team["kind"], "team", "{raw_team}");
    let team_record = read_last_launch_record(&path).expect("team record");
    assert_eq!(team_record.kind, LastLaunchKind::Team);
    assert_eq!(team_record.args, team_args);
    assert_eq!(
        read_last_launch(&path).as_deref(),
        Some(team_args.as_slice())
    );

    record_last_launch_if_succeeded(
        &path,
        &["teams".into(), "launch".into(), "other".into()],
        &LaunchChildOutcome::Declined,
    );
    record_last_launch_if_succeeded(
        &path,
        &["teams".into(), "launch".into(), "other".into()],
        &LaunchChildOutcome::from_exit(Some(1), "error: boom\n".to_owned()),
    );
    assert_eq!(
        read_last_launch(&path).as_deref(),
        Some(team_args.as_slice()),
        "declined and failed team launches must leave last-launch.json untouched"
    );

    let root = Path::new("/workspace/main");
    let other_wt = Path::new("/workspace/worktrees/other");
    let replayed =
        prepare_repeat(&team_args, root, Some(other_wt)).expect("team repeat must prepare");
    assert_eq!(
        replayed.query,
        "+forge -w stage-file --bg --budget 5 'ship it'"
    );
    assert_eq!(replayed.args, team_args);
    assert_eq!(replayed.summary.profile, "forge");
    assert_eq!(replayed.summary.place, "stage-file");

    let lane_args: Vec<String> = ["teams", "launch", "forge#stage-file"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let lane_replay = prepare_repeat(&lane_args, root, Some(other_wt)).expect("lane team repeat");
    assert_eq!(lane_replay.query, "+forge#stage-file");
    assert_eq!(lane_replay.args, lane_args);
    assert_eq!(lane_replay.summary.place, "stage-file");

    let new_wt_args: Vec<String> = ["teams", "launch", "forge", "--worktree=", "ship it"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let new_wt_replay = prepare_repeat(&new_wt_args, root, None).expect("new worktree team repeat");
    assert_eq!(new_wt_replay.query, "+forge --worktree='' 'ship it'");
    assert_eq!(new_wt_replay.args, new_wt_args);
    assert_eq!(new_wt_replay.summary.place, "new worktree");

    let hyphen_args: Vec<String> = ["teams", "launch", "forge", "--", "-v check"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let hyphen_replay = prepare_repeat(&hyphen_args, root, Some(other_wt)).expect("hyphen prompt");
    assert_eq!(hyphen_replay.query, "+forge -- '-v check'");
    assert_eq!(hyphen_replay.args, hyphen_args);
    assert_eq!(hyphen_replay.summary.place, "main");

    let ch_args: Vec<String> = ["teams", "launch", "forge", "--channel", "alpha"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let ch_replay = prepare_repeat(&ch_args, root, None).expect("channel team repeat");
    assert_eq!(ch_replay.query, "+forge --channel alpha");
    assert_eq!(ch_replay.summary.place, "#alpha");

    let mut s = setup();
    s.profiles.push(Profile {
        name: "forge".to_owned(),
        kind: "claude".to_owned(),
        brand_kind: Some("claude".to_owned()),
        model: "opus".to_owned(),
        tier: None,
        effort: "high".to_owned(),
        fast: false,
        description: "Solo forge profile.".to_owned(),
    });
    s.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552");
    state.set_repeat_query(replayed.query.clone(), replayed.args.clone());
    state.set_launch_state(LaunchDataState::Ready(Box::new(s)));
    assert_eq!(
        state.entries()[state.selected].id,
        "team:forge",
        "repeat must select the team row even when a profile shares its name"
    );
    state.set_repeat_query(lane_replay.query.clone(), lane_replay.args.clone());
    assert_eq!(state.entries()[state.selected].id, "team:forge");

    let agent_args: Vec<String> = ["agents", "launch", "coder", "-w", "feat"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    record_last_launch_if_succeeded(&path, &agent_args, &LaunchChildOutcome::Success);
    let raw_agent: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw_agent["kind"], "agent", "{raw_agent}");

    std::fs::write(
        &path,
        r#"{"args":["agents","launch","coder","-w","feat"],"launched_at":1700000000000}"#,
    )
    .unwrap();
    let legacy_record =
        read_last_launch_record(&path).expect("legacy record without kind must still parse");
    assert_eq!(legacy_record.kind, LastLaunchKind::Agent);
    assert_eq!(legacy_record.args, agent_args);
    let legacy_replay =
        prepare_repeat_record(&legacy_record, root, None).expect("legacy agent replay");
    assert_eq!(legacy_replay.query, "+coder -w feat");
    assert_eq!(legacy_replay.args, agent_args);
    let team_replay_via_record =
        prepare_repeat_record(&team_record, root, Some(other_wt)).expect("team record replay");
    assert_eq!(team_replay_via_record.args, team_args);
}

#[test]
fn seeded_room_checkout_survives_prompt_and_non_where_field_edits() {
    let opener = Some(PaneId::from_parts(rimz::MuxName::Tmux, "%1"));
    let mut s = setup();
    s.root = PathBuf::from("/workspace/main");
    s.trees = Some(vec![Tree {
        name: "wt-a".to_owned(),
        path: PathBuf::from("/workspace/worktrees/wt-a"),
        branch: "wt-a".to_owned(),
    }]);
    let wt_card = actions_test_card(
        "c-wt",
        1,
        "@wt",
        "wt-a",
        CardPlace::Worktree {
            name: "wt-a".to_owned(),
            path: PathBuf::from("/workspace/worktrees/wt-a"),
        },
        None,
    );
    let root_card = actions_test_card(
        "c-root",
        2,
        "@main",
        "main",
        CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: PathBuf::from("/workspace/main"),
        },
        None,
    );
    let mut state = PaletteState::new(Mode::Cards, opener, "room").with_launch(s);
    state.refresh(vec![wt_card, root_card], true);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
    assert_eq!(state.mode(), Mode::New);

    press_text(&mut state, "coder");
    let before = state.selected_action().expect("seeded action");
    assert!(
        !before.args.iter().any(|arg| arg == "wt-a"),
        "seeded room checkout must omit opener worktree: {:?}",
        before.args
    );

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "hi");
    let during_prompt = state.selected_action().expect("action during prompt edit");
    assert!(
        !during_prompt.args.iter().any(|arg| arg == "wt-a"),
        "touching PromptEditor must keep seeded room checkout: {:?}",
        during_prompt.args
    );
    let plan_target = state
        .open_plan_view(Instant::now())
        .expect("plan target while editing prompt");
    let plan_args = plan_target.launch.single_args().unwrap();
    assert!(
        !plan_args.iter().any(|arg| arg == "wt-a"),
        "plan opened during prompt edit must keep seeded room checkout: {plan_args:?}"
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut state, "opus");
    let during_model = state.selected_action().expect("action during model picker");
    assert!(
        !during_model.args.iter().any(|arg| arg == "wt-a"),
        "filtering Model picker must keep seeded room checkout: {:?}",
        during_model.args
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(state.field.is_none());

    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    while state.field.as_ref().map(|f| f.kind) != Some(FormField::Where) {
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    }
    assert_eq!(state.field.as_ref().map(|f| f.kind), Some(FormField::Where));
    press_text(&mut state, "wt-a");
    let during_where = state.selected_action().expect("action during where picker");
    assert!(
        during_where.args.iter().any(|arg| arg == "wt-a"),
        "highlighting opener worktree in Where picker must preview wt-a: {:?}",
        during_where.args
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    let after_esc = state.selected_action().expect("action after Esc");
    assert!(
        !after_esc.args.iter().any(|arg| arg == "wt-a"),
        "Esc from Where picker must keep seeded room checkout: {:?}",
        after_esc.args
    );
}

#[test]
fn refusal_retry_fresh_in_new_mode_launches_without_revalidation_stop() {
    use rimz::agents::TierSkipReason;
    use rimz::ids::LoginKey;
    use rimz::launcher::answer_channel::LaunchRefusal;

    use super::model::RevalidationDecision;
    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut state, "brain -w engine-dedup");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);
    let mut initial = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    initial.warnings.push(PreviewWarning::AccountUnavailable {
        login: "claude@default".parse::<LoginKey>().unwrap(),
        reason: TierSkipReason::LoggedOut,
        checked_at: None,
    });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(initial),
        resolved_at: t0,
    });

    let summary = state.current_launch_summary().expect("summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(LaunchRefusal::WorkInProgress {
            name: "engine-dedup".to_owned(),
            facts: vec!["1 uncommitted file(s)".to_owned()],
            existing: vec![
                "rimz".to_owned(),
                "agents".to_owned(),
                "brainstormer".to_owned(),
                "-w".to_owned(),
                "engine-dedup".to_owned(),
                "--existing".to_owned(),
            ],
            resume: None,
        }),
    ));
    assert!(state.launch_refused().is_some());
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    assert_eq!(state.query, "+brain -w engine-dedup --existing");

    let decision = state.request_launch(t0 + Duration::from_secs(60));
    match decision {
        RevalidationDecision::Launch(pending) => {
            let args = pending.single_args().unwrap();
            assert!(
                args.iter().any(|arg| arg == "--existing"),
                "direct retry launch must carry --existing: {args:?}"
            );
        }
        other => panic!(
            "RetryFresh in New mode must launch directly without revalidation stop, got {other:?}"
        ),
    }
}

#[test]
fn actions_continue_refusal_retry_fresh_derives_target_with_draft_parser() {
    use rimz::launcher::answer_channel::LaunchRefusal;

    let card = actions_test_card(
        "c-dev",
        2,
        "@coder",
        "feat",
        CardPlace::Worktree {
            name: "feat".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat"),
        },
        Some(CardCohort {
            team: "dev".to_owned(),
            lane: Some("feat".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(vec![card], true);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    state.apply_team_seat_load(
        "dev",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "reviewer".to_owned(),
        ])),
    );
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("expected ResumeLaunch");
    };
    state.begin_launch(pending.summary);
    state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(LaunchRefusal::WorkInProgress {
            name: "feat".to_owned(),
            facts: vec!["1 uncommitted file(s)".to_owned()],
            existing: vec![
                "rimz".to_owned(),
                "teams".to_owned(),
                "dev#feat".to_owned(),
                "--existing".to_owned(),
            ],
            resume: None,
        }),
    ));
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(retry) = state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("expected ResumeLaunch on retry");
    };
    assert_eq!(retry.summary.footer_text(false), "launching dev in feat…");

    state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(LaunchRefusal::WorkInProgress {
            name: "feat".to_owned(),
            facts: vec!["1 uncommitted file(s)".to_owned()],
            existing: vec![
                "rimz".to_owned(),
                "agents".to_owned(),
                "claude".to_owned(),
                "-w".to_owned(),
                "feat".to_owned(),
                "--existing".to_owned(),
            ],
            resume: None,
        }),
    ));
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(agent_retry) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("expected ResumeLaunch on agent retry");
    };
    assert_eq!(
        agent_retry.summary.footer_text(false),
        "launching claude in feat…"
    );
}

#[test]
fn unbracketed_multiline_paste_burst_outside_new_mode_keeps_first_line() {
    let t0 = Instant::now();
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(cards(), true);
    let mut ts = t0;
    for (idx, item) in "abc\ndef".chars().enumerate() {
        if idx > 0 {
            ts += Duration::from_millis(2);
        }
        let code = if item == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(item)
        };
        assert_eq!(
            state.handle_key_at(code, KeyModifiers::NONE, 10, Some(ts)),
            KeyOutcome::Continue,
            "burst paste in Cards mode must never activate a row"
        );
    }
    assert_eq!(
        state.query, "abc def",
        "burst paste outside New mode must keep the first line"
    );

    let mut loading_new = PaletteState::new(Mode::New, None, "room");
    loading_new.set_launch_state(LaunchDataState::Loading { slow: false });
    let mut ts2 = t0;
    for (idx, item) in "abc\ndef".chars().enumerate() {
        if idx > 0 {
            ts2 += Duration::from_millis(2);
        }
        let code = if item == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(item)
        };
        assert_eq!(
            loading_new.handle_key_at(code, KeyModifiers::NONE, 10, Some(ts2)),
            KeyOutcome::Continue
        );
    }
    assert_eq!(
        loading_new.query, "+abc def",
        "burst paste while New mode is loading must keep the first line"
    );
}

#[test]
fn actions_room_update_reloads_team_seats_when_card_gains_or_changes_cohort() {
    let unbound = actions_test_card(
        "pane:2",
        2,
        "@pane",
        "feat",
        CardPlace::Worktree {
            name: "feat".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat"),
        },
        None,
    );
    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(vec![unbound], true);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.pending_team_seat_load(), None);

    let bound = actions_test_card(
        "agent:dev-coder",
        2,
        "@coder",
        "feat",
        CardPlace::Worktree {
            name: "feat".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat"),
        },
        Some(CardCohort {
            team: "dev".to_owned(),
            lane: Some("feat".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    assert!(state.refresh(vec![bound], true));
    assert_eq!(
        state.pending_team_seat_load(),
        Some("dev"),
        "gaining a cohort on room refresh must trigger team seat loading"
    );

    assert!(state.apply_team_seat_load(
        "dev",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "reviewer".to_owned(),
        ]))
    ));
    assert_eq!(state.pending_team_seat_load(), None);

    let switched = actions_test_card(
        "agent:ops-coder",
        2,
        "@coder",
        "feat",
        CardPlace::Worktree {
            name: "feat".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat"),
        },
        Some(CardCohort {
            team: "ops".to_owned(),
            lane: Some("feat".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    assert!(state.refresh(vec![switched], true));
    assert_eq!(
        state.pending_team_seat_load(),
        Some("ops"),
        "changing cohort team on room refresh must reload seats for the new team"
    );

    let dropped = actions_test_card(
        "agent:solo",
        2,
        "@solo",
        "feat",
        CardPlace::Worktree {
            name: "feat".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat"),
        },
        None,
    );
    assert!(state.refresh(vec![dropped], true));
    assert_eq!(state.pending_team_seat_load(), None);
}

#[test]
fn actions_room_update_closes_takeover_with_notice_when_card_disappears() {
    let coder = actions_test_card(
        "agent:coder",
        2,
        "@coder",
        "feat",
        CardPlace::Worktree {
            name: "feat".to_owned(),
            path: PathBuf::from("/workspace/worktrees/feat"),
        },
        Some(CardCohort {
            team: "dev".to_owned(),
            lane: Some("feat".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    let reviewer = actions_test_card(
        "agent:reviewer",
        3,
        "@reviewer",
        "main",
        CardPlace::RoomCheckout {
            name: "rimz".to_owned(),
            path: PathBuf::from("/workspace/rimz"),
        },
        None,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "room");
    state.refresh(vec![coder.clone(), reviewer.clone()], true);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(state.input_mode, InputMode::Navigating);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(state.card_actions().is_some());

    assert!(state.set_read_error("transient io".to_owned()));
    assert!(
        state.card_actions().is_some(),
        "a transient room read error must keep ACTIONS open"
    );

    assert!(state.refresh(vec![reviewer], true));
    assert!(
        state.card_actions().is_none(),
        "vanished card on a published room update must close ACTIONS"
    );
    assert_eq!(state.input_mode, InputMode::Navigating);
    assert_eq!(state.pending_team_seat_load(), None);
    let notice = state
        .active_notice()
        .expect("closing ACTIONS on vanished card must set a notice");
    assert_eq!(notice.tone, NoticeTone::Warn);
    assert_eq!(notice.text, "@coder left the room");

    let mut solo = PaletteState::new(Mode::Cards, None, "room");
    solo.refresh(vec![coder], true);
    solo.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    solo.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(solo.card_actions().is_some());
    assert!(solo.refresh(Vec::new(), true));
    assert!(solo.card_actions().is_none());
    assert_eq!(solo.input_mode, InputMode::Typing);
    assert_eq!(
        solo.active_notice().map(|n| n.text),
        Some("@coder left the room".to_owned())
    );
}

#[test]
fn enter_revalidation_treats_daily_cap_spend_drift_as_already_shown() {
    use rimz::agents::{BudgetWindow, TierSkipReason};
    use rimz::ids::LoginKey;

    use super::model::{PreviewApplyOutcome, RevalidationDecision};
    use crate::cli::agents_cmd::draft::PreviewWarning;

    let login = "claude@default".parse::<LoginKey>().unwrap();
    let shown = PreviewWarning::AccountUnavailable {
        login: login.clone(),
        reason: TierSkipReason::DailyCap {
            spend_usd: serde_json::Number::from_f64(10.0).unwrap(),
            cap_usd: serde_json::Number::from_f64(10.0).unwrap(),
            window: Some(BudgetWindow::Day),
        },
        checked_at: None,
    };
    let drifted = PreviewWarning::AccountUnavailable {
        login: login.clone(),
        reason: TierSkipReason::DailyCap {
            spend_usd: serde_json::Number::from_f64(10.5).unwrap(),
            cap_usd: serde_json::Number::from_f64(10.0).unwrap(),
            window: Some(BudgetWindow::Day),
        },
        checked_at: None,
    };
    let monthly = PreviewWarning::AccountUnavailable {
        login,
        reason: TierSkipReason::DailyCap {
            spend_usd: serde_json::Number::from_f64(10.5).unwrap(),
            cap_usd: serde_json::Number::from_f64(10.0).unwrap(),
            window: Some(BudgetWindow::Month),
        },
        checked_at: None,
    };

    assert!(
        super::new_draft::first_unseen_warning(
            std::slice::from_ref(&drifted),
            std::slice::from_ref(&shown)
        )
        .is_none(),
        "higher spend_usd under the same daily cap warning must not count as unseen"
    );
    assert!(
        super::new_draft::first_unseen_warning(&[monthly], std::slice::from_ref(&shown)).is_some(),
        "monthly cap warning must still count as unseen when only daily cap was shown"
    );

    let mut state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut state, "brain");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);
    let mut initial = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    initial.warnings = vec![shown];
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(initial),
        resolved_at: t0,
    });
    let check_req = match state.request_launch(t0 + Duration::from_secs(35)) {
        RevalidationDecision::Check(mut reqs) => reqs.pop().expect("check request"),
        other => panic!("stale preview must check, got {other:?}"),
    };
    let mut rechecked = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    rechecked.warnings = vec![drifted];
    let outcome = state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: check_req.key,
        seat: check_req.seat,
        outcome: PreviewOutcome::resolved(rechecked),
        resolved_at: t0 + Duration::from_secs(36),
    });
    assert!(
        matches!(outcome, PreviewApplyOutcome::Launch(_)),
        "revalidation with unchanged daily cap text must launch: {outcome:?}"
    );
}

#[test]
fn committing_where_choice_strips_leftover_existing_for_agent_and_team() {
    let mut agent_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut agent_state, "brain -w engine-dedup --existing");
    agent_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    agent_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    agent_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        agent_state.field.as_ref().map(|f| f.kind),
        Some(FormField::Where)
    );
    press_text(&mut agent_state, "account-facts");
    agent_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        !agent_state.query.contains("--existing"),
        "committing agent where choice must strip leftover --existing: {:?}",
        agent_state.query
    );
    assert!(
        agent_state.query.contains("account-facts"),
        "agent where choice must apply new tree: {:?}",
        agent_state.query
    );

    let mut passthrough_state = picker_test_state(None, FoldedHistory::default());
    type_text(
        &mut passthrough_state,
        "brain -w engine-dedup --existing -- --existing",
    );
    passthrough_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    passthrough_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    passthrough_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    press_text(&mut passthrough_state, "account-facts");
    passthrough_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        passthrough_state.query.ends_with("-- --existing")
            && !passthrough_state
                .query
                .split_once(" -- ")
                .expect("passthrough")
                .0
                .contains("--existing"),
        "only rimz --existing before -- must be stripped: {:?}",
        passthrough_state.query
    );

    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut team_state = launch_state(s, None);
    type_text(&mut team_state, "forge -w feature --existing");
    team_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        team_state.field.as_ref().map(|f| f.kind),
        Some(FormField::Where)
    );
    press_text(&mut team_state, "docs");
    team_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(
        !team_state.query.contains("--existing"),
        "committing team where choice must strip leftover --existing: {:?}",
        team_state.query
    );
    assert!(
        team_state.query.contains("docs"),
        "team where choice must apply new tree: {:?}",
        team_state.query
    );
}

#[test]
fn preview_worker_unpin_from_pin_queue_and_no_duplicate_execution() {
    use std::sync::{Arc, Mutex, mpsc};

    const CASE_ENV: &str = "RIMZ_TEST_PREVIEW_WORKER_UNPIN_DEDUPE";
    let test_name =
        std::any::type_name_of_val(&preview_worker_unpin_from_pin_queue_and_no_duplicate_execution)
            .split_once("::")
            .expect("crate prefix")
            .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();

    let (block_tx, block_rx) = mpsc::channel::<()>();
    let (started_tx, started_rx) = mpsc::channel::<String>();
    let block_rx = Mutex::new(block_rx);
    let counts = Arc::new(Mutex::new(std::collections::HashMap::<
        (String, Option<String>),
        usize,
    >::new()));
    let counts_runner = Arc::clone(&counts);

    let mut worker = PreviewWorker::with_runner(move |req| {
        let query = req.query.clone();
        let seat = req.seat.clone();
        {
            let mut map = counts_runner.lock().unwrap();
            *map.entry((query.clone(), seat.clone())).or_insert(0) += 1;
        }
        let _ = started_tx.send(query.clone());
        if query.contains("opus") || query.contains("conductor") {
            let _ = block_rx.lock().unwrap().recv();
        }
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        ))
    });

    let mut state = picker_test_state(None, FoldedHistory::default());
    let t0 = Instant::now();
    press_text(&mut state, "conductor");
    let req_blocker = state.preview_request_needed().expect("blocker req");
    state.sync_preview_key(Some(req_blocker.key.clone()), t0);
    worker.request_immediate(req_blocker.clone());
    assert!(
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("blocker started")
            .contains("conductor")
    );

    state.query = "+brainstormer".to_owned();
    state.cursor = state.query.len();
    state.selected = 0;
    let req_target = state.preview_request_needed().expect("target req");
    state.sync_preview_key(Some(req_target.key.clone()), t0);
    worker.schedule_batch(
        vec![req_target.clone()],
        super::new_draft::PreviewTrigger::ListSelection,
        t0,
    );
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(
        state.pending_pin_requests().next().is_some(),
        "pinning unresolved draft without effort must enqueue pending pin preview"
    );
    worker.poll_checked(&mut state);
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, 10);
    assert!(state.pending_pin_requests().next().is_none());
    worker.poll_checked(&mut state);

    block_tx.send(()).unwrap();
    let drain_deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() {
        worker.poll_checked(&mut state);
        assert!(Instant::now() < drain_deadline, "blocker drain timed out");
        std::thread::yield_now();
    }

    let t1 = t0 + Duration::from_millis(40);
    worker.schedule_batch(
        vec![req_target.clone()],
        super::new_draft::PreviewTrigger::ListSelection,
        t1,
    );
    worker.flush_due(t1 + Duration::from_millis(200));
    let target_deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.current_preview().is_none() {
        worker.poll_checked(&mut state);
        assert!(
            Instant::now() < target_deadline,
            "unpinned key must not stay wedged unresolved"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        state.current_preview().map(|r| &r.key),
        Some(&req_target.key)
    );

    let (dup_block_tx, dup_block_rx) = mpsc::channel::<()>();
    let (dup_started_tx, dup_started_rx) = mpsc::channel::<String>();
    let dup_block_rx = Mutex::new(dup_block_rx);
    let dup_counts = Arc::new(Mutex::new(std::collections::HashMap::<
        (String, Option<String>),
        usize,
    >::new()));
    let dup_counts_runner = Arc::clone(&dup_counts);
    let mut dup_worker = PreviewWorker::with_runner(move |req| {
        {
            let mut map = dup_counts_runner.lock().unwrap();
            *map.entry((req.query.clone(), req.seat.clone()))
                .or_insert(0) += 1;
        }
        let _ = dup_started_tx.send(req.query.clone());
        if req.query.contains("brainstormer") {
            let _ = dup_block_rx.lock().unwrap().recv();
        }
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        ))
    });

    let mut dup_state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut dup_state, "brain");
    let req_a = dup_state.preview_request_needed().expect("req a");
    dup_state.sync_preview_key(Some(req_a.key.clone()), t0);
    dup_worker.schedule_batch(
        vec![req_a.clone()],
        super::new_draft::PreviewTrigger::ListSelection,
        t0,
    );
    dup_worker.flush_due(t0 + Duration::from_millis(200));
    assert!(
        dup_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a started")
            .contains("brainstormer")
    );

    let req_b = PreviewRequest {
        key: super::new_draft::PreviewKey {
            row_id: "profile:conductor".to_owned(),
            argv: vec!["agents".into(), "launch".into(), "conductor".into()],
        },
        query: "rimz agents launch conductor".to_owned(),
        seat: None,
    };
    dup_worker.schedule_batch(
        vec![req_b],
        super::new_draft::PreviewTrigger::ListSelection,
        t0 + Duration::from_millis(210),
    );
    dup_worker.schedule_batch(
        vec![req_a.clone()],
        super::new_draft::PreviewTrigger::ListSelection,
        t0 + Duration::from_millis(220),
    );
    dup_block_tx.send(()).unwrap();
    let deadline_a = Instant::now() + Duration::from_secs(5);
    while dup_state.current_preview().is_none() {
        dup_worker.poll_checked(&mut dup_state);
        assert!(Instant::now() < deadline_a, "req_a completion timed out");
        std::thread::yield_now();
    }
    dup_worker.flush_due(t0 + Duration::from_millis(500));
    let settle_deadline = Instant::now() + Duration::from_secs(5);
    while dup_worker.is_busy() {
        dup_worker.poll_checked(&mut dup_state);
        assert!(Instant::now() < settle_deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        dup_counts.lock().unwrap().get(&(req_a.query.clone(), None)),
        Some(&1),
        "completed key must be pruned from debounce slot so it does not run twice"
    );

    let team_counts = Arc::new(Mutex::new(
        std::collections::HashMap::<Option<String>, usize>::new(),
    ));
    let team_counts_runner = Arc::clone(&team_counts);
    let mut team_worker = PreviewWorker::with_runner(move |req| {
        *team_counts_runner
            .lock()
            .unwrap()
            .entry(req.seat.clone())
            .or_insert(0) += 1;
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        ))
    });
    let mut team_setup = setup();
    team_setup.teams = vec![forge_team_spec()];
    let mut team_state = launch_state(team_setup, None);
    type_text(&mut team_state, "forge");
    let team_reqs = team_state.preview_requests_needed();
    assert_eq!(team_reqs.len(), 3);
    team_state.sync_preview_key(Some(team_reqs[0].key.clone()), t0);
    team_worker.schedule_batch(
        team_reqs.clone(),
        super::new_draft::PreviewTrigger::ListSelection,
        t0,
    );
    team_worker.schedule_batch(
        vec![team_reqs[0].clone()],
        super::new_draft::PreviewTrigger::ListSelection,
        t0 + Duration::from_millis(20),
    );
    team_worker.flush_due(t0 + Duration::from_millis(200));
    let team_deadline = Instant::now() + Duration::from_secs(5);
    while team_worker.is_busy() {
        team_worker.poll_checked(&mut team_state);
        assert!(Instant::now() < team_deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        team_counts.lock().unwrap().get(&team_reqs[1].seat),
        None,
        "schedule_batch with same key must replace stale seat requests in debounce slot"
    );

    let (imm_done_tx, imm_done_rx) = mpsc::channel::<()>();
    let imm_counts = Arc::new(Mutex::new(0usize));
    let imm_counts_runner = Arc::clone(&imm_counts);
    let mut imm_worker = PreviewWorker::with_runner(move |_| {
        *imm_counts_runner.lock().unwrap() += 1;
        let _ = imm_done_tx.send(());
        PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "claude",
            Some("opus"),
            Some("high"),
        ))
    });
    let mut imm_state = picker_test_state(None, FoldedHistory::default());
    press_text(&mut imm_state, "brain");
    let req_imm = imm_state.preview_request_needed().expect("req imm");
    imm_state.sync_preview_key(Some(req_imm.key.clone()), t0);
    imm_worker.request_immediate(req_imm.clone());
    imm_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first run completed");
    std::thread::sleep(Duration::from_millis(20));
    imm_worker.request_immediate(req_imm);
    let drain_imm = Instant::now() + Duration::from_secs(5);
    while imm_worker.is_busy() || imm_state.current_preview().is_none() {
        imm_worker.poll_checked(&mut imm_state);
        assert!(Instant::now() < drain_imm);
        std::thread::yield_now();
    }
    assert_eq!(
        *imm_counts.lock().unwrap(),
        1,
        "request_immediate_batch must not duplicate a result already waiting in completed"
    );
}

#[test]
fn preview_env_reads_live_wall_clock_in_production_and_fixed_clock_in_tests() {
    use jiff::SignedDuration;
    use rimz::agents::account::{RateLimitCacheEntry, RateLimitsCache};
    use rimz::agents::{AgentRateLimits, RateLimitWindow, RateLimitWindowScope};
    use rimz::config::MachineConfig;
    use rimz::ids::{AgentKind, LoginKey, WorkspaceId};
    use rimz::{RuntimePaths, StatePaths};

    const CASE_ENV: &str = "RIMZ_TEST_PREVIEW_ENV_LIVE_CLOCK";
    let test_name = std::any::type_name_of_val(
        &preview_env_reads_live_wall_clock_in_production_and_fixed_clock_in_tests,
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let dir = tempfile::tempdir().unwrap();
    let agents_dir = rimz::disk::paths::rimz_home().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("brainstormer.md"),
        "---\ndescription: Brainstormer.\nharness: claude\nmodel: opus\neffort: high\n---\nBrainstormer profile.\n",
    )
    .unwrap();
    let (machine, sources) = MachineConfig::load_with_agent_spec_sources().expect("config");
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime_paths = RuntimePaths::under(ws.clone(), dir.path()).unwrap();
    let state_paths = StatePaths::under(ws, dir.path()).unwrap();
    runtime_paths.ensure_dirs().unwrap();

    let (launch_state_data, preview_env) = build_launch_data(
        Arc::new(machine),
        &sources,
        dir.path(),
        &runtime_paths,
        &state_paths,
        rimz::MuxName::Tmux,
    );
    let setup_data = match launch_state_data {
        LaunchDataState::Ready(setup) => setup,
        other => panic!("expected Ready launch data, got {other:?}"),
    };
    let open_now = setup_data.now();
    let preview_env = preview_env.expect("production preview env");

    let expired_after_open = open_now
        .checked_add(SignedDuration::from_millis(5))
        .expect("open_now + 5ms");
    let wait_until = open_now
        .checked_add(SignedDuration::from_millis(20))
        .expect("open_now + 20ms");
    while jiff::Timestamp::now() < wait_until {
        std::thread::sleep(Duration::from_millis(5));
    }

    let claude_default = LoginKey::default_for(AgentKind::new_unchecked("claude"));
    rimz::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime_paths),
        &RateLimitsCache {
            entries: [(
                claude_default.into(),
                RateLimitCacheEntry {
                    limits: AgentRateLimits {
                        windows: vec![RateLimitWindow {
                            scope: Some(RateLimitWindowScope {
                                id: "model:opus".to_owned(),
                                label: "opus".to_owned(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(expired_after_open),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();

    let mut worker = PreviewWorker::new();
    worker.set_env(Arc::clone(&preview_env));
    let mut state = PaletteState::new(Mode::New, None, "room").with_launch(*setup_data);
    press_text(&mut state, "brain");
    let req = state.preview_request_needed().expect("req");
    let t0 = Instant::now();
    state.sync_preview_key(Some(req.key.clone()), t0);
    worker.request_immediate(req);
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.current_preview().is_none() {
        worker.poll(&mut state);
        assert!(Instant::now() < deadline, "preview worker timed out");
        std::thread::yield_now();
    }
    let result = state.current_preview().expect("resolved preview");
    match &result.outcome {
        PreviewOutcome::Resolved(preview) => {
            assert!(
                preview.warnings.is_empty(),
                "production preview must evaluate against live wall clock so exhaustion expired since open clears: {:?}",
                preview.warnings
            );
        }
        other => panic!("expected resolved preview, got {other:?}"),
    }

    let mut fixed_env = (*preview_env).clone();
    fixed_env.now = Some(open_now);
    let mut fixed_worker = PreviewWorker::new();
    fixed_worker.set_env(Arc::new(fixed_env));
    let mut fixed_state = state.clone();
    fixed_state.sync_preview_key(None, t0);
    let fixed_req = fixed_state.preview_request_needed().expect("fixed req");
    fixed_state.sync_preview_key(Some(fixed_req.key.clone()), t0);
    fixed_worker.request_immediate(fixed_req);
    let fixed_deadline = Instant::now() + Duration::from_secs(5);
    while fixed_worker.is_busy() || fixed_state.current_preview().is_none() {
        fixed_worker.poll(&mut fixed_state);
        assert!(Instant::now() < fixed_deadline, "fixed preview timed out");
        std::thread::yield_now();
    }
    let fixed_result = fixed_state.current_preview().expect("fixed preview");
    match &fixed_result.outcome {
        PreviewOutcome::Resolved(preview) => {
            assert!(
                !preview.warnings.is_empty(),
                "fixed-clock PreviewEnv must still observe exhaustion active at its injected timestamp"
            );
        }
        other => panic!("expected resolved fixed preview, got {other:?}"),
    }
}

#[test]
fn warning_ages_use_live_clock_in_production_and_override_in_tests() {
    use jiff::SignedDuration;
    use rimz::agents::TierSkipReason;
    use rimz::config::MachineConfig;
    use rimz::ids::{AgentKind, LoginKey, WorkspaceId};
    use rimz::{RuntimePaths, StatePaths};

    use crate::cli::agents_cmd::draft::PreviewWarning;

    const CASE_ENV: &str = "RIMZ_TEST_WARNING_AGES_LIVE_CLOCK";
    let test_name = std::any::type_name_of_val(
        &warning_ages_use_live_clock_in_production_and_override_in_tests,
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let dir = tempfile::tempdir().unwrap();
    let agents_dir = rimz::disk::paths::rimz_home().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("brainstormer.md"),
        "---\ndescription: Brainstormer.\nharness: claude\nmodel: opus\neffort: high\n---\nBrainstormer profile.\n",
    )
    .unwrap();
    let (machine, sources) = MachineConfig::load_with_agent_spec_sources().expect("config");
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime_paths = RuntimePaths::under(ws.clone(), dir.path()).unwrap();
    let state_paths = StatePaths::under(ws, dir.path()).unwrap();
    runtime_paths.ensure_dirs().unwrap();

    let (launch_state_data, _) = build_launch_data(
        Arc::new(machine),
        &sources,
        dir.path(),
        &runtime_paths,
        &state_paths,
        rimz::MuxName::Tmux,
    );
    let setup_data = match launch_state_data {
        LaunchDataState::Ready(setup) => setup,
        other => panic!("expected Ready launch data, got {other:?}"),
    };
    let after_open = jiff::Timestamp::now();
    let checked_at = after_open
        .checked_sub(SignedDuration::from_millis(59_800))
        .expect("after_open - 59.8s");
    let wait_until = after_open
        .checked_add(SignedDuration::from_millis(250))
        .expect("after_open + 250ms");
    while jiff::Timestamp::now() < wait_until {
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut fixed_setup = (*setup_data).clone();
    fixed_setup.now = Some(after_open);
    let mut state = PaletteState::new(Mode::New, None, "room").with_launch(*setup_data);
    press_text(&mut state, "brain");
    let req = state.preview_request_needed().expect("req");
    let t0 = Instant::now();
    state.sync_preview_key(Some(req.key.clone()), t0);

    let mut preview = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    preview.warnings.push(PreviewWarning::AccountUnavailable {
        login: LoginKey::default_for(AgentKind::new_unchecked("claude")),
        reason: TierSkipReason::LoggedOut,
        checked_at: Some(checked_at),
    });
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(preview.clone()),
        resolved_at: t0,
    });

    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("resolved draft");
    assert!(
        draft
            .warnings
            .lines
            .iter()
            .any(|line| line.contains("checked 1m ago")),
        "production warning ages must use live clock rather than open time, got: {:?}",
        draft.warnings.lines
    );

    let mut fixed_state = PaletteState::new(Mode::New, None, "room").with_launch(fixed_setup);
    press_text(&mut fixed_state, "brain");
    fixed_state.sync_preview_key(Some(req.key.clone()), t0);
    fixed_state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(preview.clone()),
        resolved_at: t0,
    });
    let fixed_entries = fixed_state.entries();
    let fixed_draft = fixed_state
        .resolve_new_draft(&fixed_entries)
        .expect("fixed draft");
    assert!(
        fixed_draft
            .warnings
            .lines
            .iter()
            .any(|line| line.contains("checked 59s ago")),
        "test override clock must keep deterministic warning ages, got: {:?}",
        fixed_draft.warnings.lines
    );

    let mut reval_state = state.clone();
    let clean_preview = fixtures::minimal_resolution_preview("claude", Some("opus"), Some("high"));
    reval_state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key.clone(),
        seat: None,
        outcome: PreviewOutcome::resolved(clean_preview),
        resolved_at: t0,
    });
    let stale_now = t0 + Duration::from_secs(31);
    assert!(matches!(
        reval_state.request_launch(stale_now),
        super::model::RevalidationDecision::Check(_)
    ));
    let outcome = reval_state.apply_preview_result_checked(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: stale_now + Duration::from_millis(10),
    });
    assert_eq!(outcome, super::model::PreviewApplyOutcome::Updated);
    let notice = reval_state.active_notice().expect("revalidation notice");
    assert!(
        notice.text.contains("checked 1m ago"),
        "Enter revalidation notice age must use live clock rather than open time, got: {}",
        notice.text
    );
}

#[test]
fn enter_recheck_reloads_machine_and_effective_definitions_and_recovers_from_load_error() {
    use rimz::config::MachineConfig;
    use rimz::ids::WorkspaceId;
    use rimz::{RuntimePaths, StatePaths};

    const CASE_ENV: &str = "RIMZ_TEST_ENTER_RECHECK_RELOAD_DEFS";
    let test_name = std::any::type_name_of_val(
        &enter_recheck_reloads_machine_and_effective_definitions_and_recovers_from_load_error,
    )
    .split_once("::")
    .expect("crate prefix")
    .1;

    if std::env::var_os(CASE_ENV).is_none() {
        fixtures::run_isolated_test_case(test_name, CASE_ENV, "run");
        return;
    }

    fixtures::assert_isolated_test_home();
    let dir = tempfile::tempdir().unwrap();
    let agents_dir = rimz::disk::paths::rimz_home().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let profile_path = agents_dir.join("brainstormer.md");
    std::fs::write(
        &profile_path,
        "---\ndescription: Brainstormer.\nharness: claude\nmodel: opus\neffort: high\n---\nBrainstormer profile.\n",
    )
    .unwrap();
    let (machine, sources) = MachineConfig::load_with_agent_spec_sources().expect("config");
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime_paths = RuntimePaths::under(ws.clone(), dir.path()).unwrap();
    let state_paths = StatePaths::under(ws, dir.path()).unwrap();
    runtime_paths.ensure_dirs().unwrap();

    let (launch_state_data, preview_env) = build_launch_data(
        Arc::new(machine),
        &sources,
        dir.path(),
        &runtime_paths,
        &state_paths,
        rimz::MuxName::Tmux,
    );
    let setup_data = match launch_state_data {
        LaunchDataState::Ready(setup) => setup,
        other => panic!("expected Ready launch data, got {other:?}"),
    };
    let preview_env = preview_env.expect("production preview env");

    let mut worker = PreviewWorker::new();
    worker.set_env(Arc::clone(&preview_env));
    let mut state = PaletteState::new(Mode::New, None, "room").with_launch(*setup_data);
    press_text(&mut state, "brain");
    let req = state.preview_request_needed().expect("req");
    let t0 = Instant::now();
    state.sync_preview_key(Some(req.key.clone()), t0);
    worker.request(req);
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.is_busy() || state.current_preview().is_none() {
        worker.poll(&mut state);
        assert!(Instant::now() < deadline, "initial preview timed out");
        std::thread::yield_now();
    }
    match &state.current_preview().expect("initial preview").outcome {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(preview.model.as_deref(), Some("opus"));
        }
        other => panic!("expected initial resolved preview, got {other:?}"),
    }

    std::fs::write(
        &profile_path,
        "---\ndescription: Brainstormer.\nharness: claude\nmodel: sonnet\neffort: high\n---\nBrainstormer profile.\n",
    )
    .unwrap();

    let check_reqs = match state.request_launch(t0 + Duration::from_secs(31)) {
        super::model::RevalidationDecision::Check(reqs) => reqs,
        other => panic!("stale preview must trigger recheck, got {other:?}"),
    };
    assert!(worker.request_immediate_batch(check_reqs));
    let mut launched = None;
    let recheck_deadline = Instant::now() + Duration::from_secs(5);
    while launched.is_none() {
        let (_, maybe_launch) = worker.poll_checked(&mut state);
        if maybe_launch.is_some() {
            launched = maybe_launch;
            break;
        }
        assert!(Instant::now() < recheck_deadline, "recheck timed out");
        std::thread::yield_now();
    }
    assert!(launched.is_some());
    match &state.current_preview().expect("rechecked preview").outcome {
        PreviewOutcome::Resolved(preview) => {
            assert_eq!(
                preview.model.as_deref(),
                Some("sonnet"),
                "Enter recheck must reload edited profile definition instead of open-time cache"
            );
        }
        other => panic!("expected rechecked resolved preview, got {other:?}"),
    }

    let project_cfg_dir = dir.path().join(".rimz");
    std::fs::create_dir_all(&project_cfg_dir).unwrap();
    let project_cfg = project_cfg_dir.join("config.toml");
    std::fs::write(&project_cfg, "not valid toml = [[[\n").unwrap();

    let mut recovery_worker = PreviewWorker::new();
    recovery_worker.set_env(Arc::clone(&preview_env));
    let mut recovery_state = state.clone();
    recovery_state.sync_preview_key(None, t0);
    let bad_req = recovery_state.preview_request_needed().expect("bad req");
    recovery_state.sync_preview_key(Some(bad_req.key.clone()), t0);
    recovery_worker.request(bad_req);
    let err_deadline = Instant::now() + Duration::from_secs(5);
    while recovery_worker.is_busy() || recovery_state.current_preview().is_none() {
        recovery_worker.poll(&mut recovery_state);
        assert!(Instant::now() < err_deadline, "error preview timed out");
        std::thread::yield_now();
    }
    assert!(
        matches!(
            recovery_state
                .current_preview()
                .expect("error preview")
                .outcome,
            PreviewOutcome::Failed { .. }
        ),
        "malformed project config must produce PreviewOutcome::Failed"
    );

    std::fs::remove_file(&project_cfg).unwrap();
    let retry_reqs = match recovery_state.request_launch(t0 + Duration::from_secs(31)) {
        super::model::RevalidationDecision::Check(reqs) => reqs,
        other => panic!("failed preview must trigger recheck, got {other:?}"),
    };
    assert!(recovery_worker.request_immediate_batch(retry_reqs));
    let mut retry_launched = None;
    let retry_deadline = Instant::now() + Duration::from_secs(5);
    while retry_launched.is_none() {
        let (_, maybe_launch) = recovery_worker.poll_checked(&mut recovery_state);
        if maybe_launch.is_some() {
            retry_launched = maybe_launch;
            break;
        }
        assert!(
            Instant::now() < retry_deadline,
            "recovery recheck timed out"
        );
        std::thread::yield_now();
    }
    assert!(retry_launched.is_some());
    assert!(
        matches!(
            recovery_state
                .current_preview()
                .expect("recovered preview")
                .outcome,
            PreviewOutcome::Resolved(_)
        ),
        "fixing malformed project config must recover instead of reusing cached effective::load error"
    );
}

#[test]
fn apply_preview_fresh_clears_stale_model_and_labels_no_effort_warnings() {
    use rimz::agents::definition::SkippedPresetField;
    use rimz::harness::plan::LaunchFinalizeWarning;

    use crate::cli::agents_cmd::draft::PreviewWarning;

    let mut state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut state, "brain --tier junior");
    let t0 = Instant::now();
    let req = state.preview_request_needed().expect("req");
    state.sync_preview_key(Some(req.key.clone()), t0);
    let no_model_preview = fixtures::minimal_resolution_preview("codex", None, None);
    state.apply_preview_result(super::new_draft::PreviewResult {
        key: req.key,
        seat: None,
        outcome: PreviewOutcome::resolved(no_model_preview),
        resolved_at: t0,
    });
    let entries = state.entries();
    let draft = state.resolve_new_draft(&entries).expect("resolved draft");
    assert_eq!(
        draft.summary.effective_model_label, "",
        "preview with model: None must clear stale model label"
    );
    assert!(
        draft.summary.described_model.is_none(),
        "preview with model: None must clear stale described_model"
    );
    assert_eq!(
        draft.launch_summary.model, None,
        "preview with model: None must clear stale launch_summary.model"
    );
    assert!(
        draft.strip.contains("→ codex")
            && !draft.strip.contains("opus")
            && !draft.strip.contains("junior"),
        "strip must show → codex without stale model: {:?}",
        draft.strip
    );

    let mut profile_state = picker_test_state(None, FoldedHistory::default());
    type_text(&mut profile_state, "brain");
    let req_profile = profile_state.preview_request_needed().expect("req profile");
    profile_state.sync_preview_key(Some(req_profile.key.clone()), t0);
    profile_state.apply_preview_result(super::new_draft::PreviewResult {
        key: req_profile.key,
        seat: None,
        outcome: PreviewOutcome::resolved(fixtures::minimal_resolution_preview(
            "codex", None, None,
        )),
        resolved_at: t0,
    });
    let profile_entries = profile_state.entries();
    let profile_draft = profile_state
        .resolve_new_draft(&profile_entries)
        .expect("resolved profile draft");
    assert_eq!(profile_draft.summary.effective_model_label, "");
    assert!(profile_draft.summary.described_model.is_none());
    assert_eq!(profile_draft.launch_summary.model, None);
    assert!(
        profile_draft.strip.contains("→ codex") && !profile_draft.strip.contains("opus"),
        "strip must clear profile model when preview resolves model: None: {:?}",
        profile_draft.strip
    );

    let mut effort_state = picker_test_state(None, FoldedHistory::default());
    type_text(
        &mut effort_state,
        "brain --model gemini-pro-orchestrator --effort high",
    );
    let req2 = effort_state.preview_request_needed().expect("req2");
    effort_state.sync_preview_key(Some(req2.key.clone()), t0);
    let mut no_effort_preview =
        fixtures::minimal_resolution_preview("antigravity", Some("gemini-pro-orchestrator"), None);
    no_effort_preview.effort_asked = Some("high".to_owned());
    no_effort_preview.warnings.push(PreviewWarning::Finalize(
        LaunchFinalizeWarning::SkippedField {
            profile: "brainstormer".to_owned(),
            agent: "antigravity",
            field: SkippedPresetField::Effort {
                value: "high".to_owned(),
                reason: Some("model takes no effort"),
            },
        },
    ));
    effort_state.apply_preview_result(super::new_draft::PreviewResult {
        key: req2.key,
        seat: None,
        outcome: PreviewOutcome::resolved(no_effort_preview),
        resolved_at: t0,
    });
    let entries2 = effort_state.entries();
    let draft2 = effort_state
        .resolve_new_draft(&entries2)
        .expect("resolved draft2");
    let effort_row = draft2
        .form
        .rows
        .iter()
        .find(|row| row.field == Some(FormField::Effort))
        .expect("effort row");
    let effort_text: String = effort_row
        .segments
        .iter()
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(
        effort_text, "takes no effort ⚠",
        "asked effort on a no-effort model must read takes no effort ⚠, not provider default"
    );
    assert_eq!(effort_row.mark.as_deref(), Some("← high"));
}

#[test]
fn team_where_picker_empty_filter_canonicalizes_live_lane_name() {
    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut state = PaletteState::new(Mode::New, None, "room").with_launch(s);
    let live_card = actions_test_card(
        "agent:forge-coder",
        2,
        "@coder",
        "feat-auth",
        CardPlace::Worktree {
            name: "feat-auth".to_owned(),
            path: PathBuf::from("/project-worktrees/feat-auth"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("feat-auth".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    state.refresh(vec![live_card], true);
    type_text(&mut state, "forge -w feat/auth");
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(state.field.as_ref().map(|f| f.kind), Some(FormField::Where));
    let entries = state.entries();
    let (_, picker) = state.resolve_new_draft_and_picker(&entries);
    let picker = picker.expect("where picker");
    let has_duplicate_new = picker.rows.iter().any(|row| {
        matches!(
            row,
            super::picker::PickerDisplayRow::Where { label, .. }
                if label == "+ new worktree feat/auth"
        )
    });
    assert!(
        !has_duplicate_new,
        "empty-filter team where picker must not duplicate live lane as + new worktree: {:?}",
        picker.rows
    );
    let has_checked_lane = picker.rows.iter().any(|row| {
        matches!(
            row,
            super::picker::PickerDisplayRow::Where { label, checked: true, .. }
                if label == "feat-auth"
        )
    });
    assert!(
        has_checked_lane,
        "live lane feat-auth must be checked under FORGE RUNS HERE: {:?}",
        picker.rows
    );
}

#[test]
fn team_where_picker_and_form_label_live_lanes_by_enter_behaviour() {
    let mut s = setup();
    s.root = PathBuf::from("/workspace/main");
    s.teams = vec![
        forge_team_spec(),
        super::launch::Team {
            name: "peer".to_owned(),
            layout: "agent,agent".to_owned(),
            leader: None,
            seats: vec![
                super::launch::TeamSeatSpec {
                    role: "agent".to_owned(),
                    is_leader: false,
                    kind: String::new(),
                    model: String::new(),
                    tier: None,
                    effort: String::new(),
                    previewable: false,
                },
                super::launch::TeamSeatSpec {
                    role: "agent".to_owned(),
                    is_leader: false,
                    kind: String::new(),
                    model: String::new(),
                    tier: None,
                    effort: String::new(),
                    previewable: false,
                },
            ],
            source: None,
        },
    ];
    s.trees = Some(vec![
        Tree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
            branch: "palette-seams".to_owned(),
        },
        Tree {
            name: "palette-launch".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-launch"),
            branch: "feat/custom-branch".to_owned(),
        },
        Tree {
            name: "leader-gone".to_owned(),
            path: PathBuf::from("/workspace/worktrees/leader-gone"),
            branch: "leader-gone".to_owned(),
        },
        Tree {
            name: "peer-lane".to_owned(),
            path: PathBuf::from("/workspace/worktrees/peer-lane"),
            branch: "peer-lane".to_owned(),
        },
    ]);
    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    let mut peer_card = team_cohort_card(9, "peer", "peer-lane", "agent");
    peer_card.cohort = Some(actions::CardCohort {
        team: "peer".to_owned(),
        lane: Some("peer-lane".to_owned()),
        live_roles: Vec::new(),
        live_ordinals: vec![0],
        live_count: 1,
    });
    state.refresh(
        vec![
            team_cohort_card(1, "forge", "palette-seams", "coder"),
            team_cohort_card(2, "forge", "palette-seams", "scout"),
            team_cohort_card(3, "forge", "palette-seams", "reviewer"),
            team_cohort_card(4, "forge", "palette-launch", "coder"),
            team_cohort_card(5, "forge", "palette-launch", "scout"),
            team_cohort_card(6, "forge", "palette-launch", "coder"),
            team_cohort_card(7, "forge", "palette-launch", "helper"),
            team_cohort_card(8, "forge", "leader-gone", "scout"),
            team_cohort_card(10, "forge", "leader-gone", "reviewer"),
            peer_card,
        ],
        true,
    );

    let where_note = |state: &PaletteState, lane: &str| -> (String, Vec<usize>) {
        let entries = state.entries();
        let (_, picker) = state.resolve_new_draft_and_picker(&entries);
        let picker = picker.expect("where picker");
        picker
            .rows
            .iter()
            .find_map(|row| match row {
                super::picker::PickerDisplayRow::Where {
                    label,
                    note,
                    note_indices,
                    ..
                } if label == lane => Some((note.clone(), note_indices.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("lane {lane:?} missing from picker rows: {:?}", picker.rows))
    };

    state.set_query("+forge".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(where_note(&state, "palette-seams").0, "live · focuses it");
    assert_eq!(
        where_note(&state, "palette-launch").0,
        "2 of 3 live · focuses it"
    );
    assert_eq!(
        where_note(&state, "leader-gone").0,
        "2 of 3 live · focuses it"
    );

    press_text(&mut state, "palette-launch");
    assert_eq!(
        where_note(&state, "palette-launch").0,
        "2 of 3 live · focuses it"
    );
    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, 10);
    press_text(&mut state, "custom-branch");
    let (branch_note, branch_indices) = where_note(&state, "palette-launch");
    assert_eq!(branch_note, "2 of 3 live · branch feat/custom-branch");
    let matched_chars: String = branch_indices
        .iter()
        .filter_map(|&idx| branch_note.chars().nth(idx))
        .collect();
    assert_eq!(matched_chars, "custom-branch");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge 'fix auth'".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        where_note(&state, "palette-seams").0,
        "live · prompt goes to coder"
    );
    assert_eq!(
        where_note(&state, "palette-launch").0,
        "2 of 3 live · prompt goes to coder"
    );
    assert_eq!(
        where_note(&state, "leader-gone").0,
        "2 of 3 live · coder is closed"
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge --bg 'fix auth'".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(
        where_note(&state, "palette-seams").0,
        "live · prompt goes to coder"
    );
    assert_eq!(
        where_note(&state, "leader-gone").0,
        "2 of 3 live · coder is closed"
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge '   '".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(where_note(&state, "palette-seams").0, "live · focuses it");
    assert_eq!(
        where_note(&state, "palette-launch").0,
        "2 of 3 live · focuses it"
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge --bg".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(where_note(&state, "palette-seams").0, "live");
    assert_eq!(where_note(&state, "palette-launch").0, "2 of 3 live");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge -w palette-launch".to_owned());
    let partial_l =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        partial_l.contains("where   palette-launch  2 of 3 live")
            && !partial_l.contains("continues it"),
        "partial live lane form where row mismatch:\n{partial_l}"
    );
    let partial_s = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        partial_s.contains("⇥ 3 seats · palette-launch, 2 of 3 live · new tab"),
        "partial live lane 60-col strip mismatch:\n{partial_s}"
    );

    state.set_query("+forge -w palette-seams".to_owned());
    let full_l = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        full_l.contains("where   palette-seams  live") && !full_l.contains("continues it"),
        "full live lane form where row mismatch:\n{full_l}"
    );
    let full_s = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        full_s.contains("⇥ 3 seats · palette-seams, live · new tab"),
        "full live lane 60-col strip mismatch:\n{full_s}"
    );

    state.set_query("+peer 'check it'".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(where_note(&state, "peer-lane").0, "1 of 2 live");
}

#[test]
fn room_checkout_team_seat_does_not_make_worktree_flag_read_as_live_lane() {
    let mut s = setup();
    let root = PathBuf::from("/workspace/main");
    s.root = root.clone();
    s.teams = vec![forge_team_spec()];
    s.trees = Some(Vec::new());

    let room_seat = |pane_num: u32, channel: &str, role: &str| {
        let mut card = team_cohort_card(pane_num, "forge", channel, role);
        card.checkout = Some(root.clone());
        card.place = CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: root.clone(),
        };
        card
    };

    let mut state = PaletteState::new(Mode::New, None, "rimz-7552").with_launch(s);
    state.refresh(
        vec![
            room_seat(1, "room-chan", "coder"),
            room_seat(2, "root", "scout"),
        ],
        true,
    );

    state.set_query("+forge".to_owned());
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let entries = state.entries();
    let (_, picker) = state.resolve_new_draft_and_picker(&entries);
    let picker = picker.expect("where picker");
    let picker_lanes: Vec<&str> = picker
        .rows
        .iter()
        .filter_map(|row| match row {
            super::picker::PickerDisplayRow::Where { label, .. } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !picker_lanes.contains(&"room-chan") && !picker_lanes.contains(&"root"),
        "room-checkout team seats must not appear as live worktree lanes: {picker_lanes:?}"
    );
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);

    state.set_query("+forge -w room-chan".to_owned());
    let entries = state.entries();
    let (fresh_view, _) = state.resolve_new_draft_and_picker(&entries);
    let fresh_view = fresh_view.expect("fresh draft view");
    assert!(
        fresh_view.block.is_none(),
        "valid fresh worktree name matching a room-checkout channel must not block: {:?}",
        fresh_view.block
    );
    let fresh_l = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let fresh_where = fresh_l
        .lines()
        .find(|line| line.contains("where   room-chan"))
        .unwrap_or("");
    assert!(
        fresh_where.contains("where   room-chan  new, from trunk") && !fresh_where.contains("live"),
        "room-checkout channel must not label -w room-chan as a live lane:\n{fresh_l}"
    );
    let fresh_s = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        fresh_s.contains("⇥ 3 seats · room-chan, new · new tab"),
        "60-col strip for -w room-chan must use the fresh-worktree label:\n{fresh_s}"
    );

    state.set_query("+forge -w root".to_owned());
    let entries = state.entries();
    let (trunk_view, _) = state.resolve_new_draft_and_picker(&entries);
    let trunk_view = trunk_view.expect("trunk draft view");
    let expected_err = rimz::worktree::admit_fresh_name("root")
        .unwrap_err()
        .to_string();
    assert!(
        matches!(
            trunk_view.block,
            Some(super::new_draft::DraftBlock::Error { ref notice, .. })
                if notice == &expected_err
        ),
        "-w root with a live room-checkout seat on channel root must still run admit_fresh_name: {:?}",
        trunk_view.block
    );
    let trunk_l = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let trunk_where = trunk_l
        .lines()
        .find(|line| line.contains("where   root"))
        .unwrap_or("");
    assert!(
        trunk_where.contains("where   root  new, from trunk") && !trunk_where.contains("live"),
        "room-checkout channel root must not label -w root as a live lane:\n{trunk_l}"
    );
}

#[test]
fn apply_text_field_to_query_team_drops_agents_launch_prefix() {
    let mut s = setup();
    s.teams = vec![forge_team_spec()];
    let mut state = launch_state(s, None);
    type_text(&mut state, "rimz agents launch ");
    let entries = state.entries();
    let team_pos = entries
        .iter()
        .position(|entry| entry.id == "team:forge")
        .expect("forge team row");
    state.selected = team_pos;

    state.handle_key(KeyCode::BackTab, KeyModifiers::SHIFT, 10);
    press_text(&mut state, "hello");
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(
        state.query, "+forge hello",
        "team prompt edit under agents launch prefix must preserve team and prompt"
    );

    let team = forge_team_spec();
    let selected = super::model::SelectedNewRow::Team(&team);
    assert_eq!(
        super::picker::apply_text_field_to_query(
            "rimz agents launch -w feature",
            FormField::Prompt,
            "hello",
            &selected,
        ),
        "forge -w feature hello"
    );
    assert_eq!(
        super::picker::apply_text_field_to_query(
            "rimz agents launch forge",
            FormField::Prompt,
            "hello",
            &selected,
        ),
        "forge hello"
    );
    assert_eq!(
        super::picker::apply_text_field_to_query(
            "rimz teams launch ",
            FormField::Prompt,
            "hello",
            &selected,
        ),
        "rimz teams launch forge hello"
    );
}

#[test]
fn preview_worker_qualifies_by_channel_not_worktree_flag() {
    use rimz::ids::WorkspaceId;
    use rimz::{RuntimePaths, StatePaths};

    const CASE_ENV: &str = "RIMZ_TEST_PREVIEW_QUALIFIES_BY_CHANNEL";
    let test_name =
        std::any::type_name_of_val(&preview_worker_qualifies_by_channel_not_worktree_flag)
            .split_once("::")
            .expect("crate prefix")
            .1;

    let Some(case) = std::env::var(CASE_ENV).ok() else {
        for (case, channel_env) in [("root", None), ("channel", Some("feat"))] {
            fixtures::run_isolated_test_case_with_env(
                test_name,
                CASE_ENV,
                case,
                &[
                    (rimz::workspace::ENV_CHANNEL, channel_env),
                    (rimz::harness::launch::ENV_AGENT_KIND, None),
                    (rimz::harness::launch::ENV_AGENT_ID, None),
                    (rimz::harness::launch::ENV_AGENT_NAME, None),
                ],
            );
        }
        return;
    };

    fixtures::assert_isolated_test_home();
    let home = rimz::disk::paths::rimz_home();
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("teams")).unwrap();
    std::fs::write(
        home.join("agents/coder.md"),
        "---\ndescription: Standalone coder.\nharness: claude\nmodel: opus\n---\nStandalone coder.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/forge-coder.md"),
        "---\ndescription: Forge coder.\nharness: claude\nmodel: sonnet\n---\nForge coder.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("teams/forge.md"),
        "---\ndescription: Forge team.\nlayout: 'coder,reviewer'\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: forge-coder\n    owns: [Build]\n  - role: reviewer\n    profile: forge-coder\n---\nForge team.\n",
    )
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (machine, sources) = MachineConfig::load_with_agent_spec_sources().expect("config");
    let effective = rimz::config::effective::load(&machine, dir.path()).expect("effective");
    assert!(
        effective.teams.0.contains_key("forge"),
        "forge team must load cleanly: {:?}",
        effective.definition_failure_for("forge")
    );
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime_paths = RuntimePaths::under(ws.clone(), dir.path()).unwrap();
    let state_paths = StatePaths::under(ws.clone(), dir.path()).unwrap();
    runtime_paths.ensure_dirs().unwrap();

    let mut team_agent =
        rimz::testkit::agent_state("claude", "forge-coder-1", jiff::Timestamp::UNIX_EPOCH);
    team_agent.team = Some("forge".to_owned());
    team_agent.role = Some("coder".to_owned());
    team_agent.profile = Some("forge-coder".to_owned());
    rimz::testkit::set_lane(&mut team_agent, "feat");
    let snap =
        SidebarSnapshot::build_with_agents(ws, vec![team_agent], jiff::Timestamp::UNIX_EPOCH);

    let root_resolved = rimz::launcher::resolve::resolve_finalized_layout(
        Some(&snap),
        &machine,
        &effective,
        rimz::config::effective::ProfileScope::Agents,
        Some("coder"),
        None,
        &rimz::launcher::LaunchOverrides::default(),
        None,
        None,
        None,
        false,
        Some((&runtime_paths, &state_paths)),
        rimz::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("launcher with no channel must resolve standalone coder");
    assert_eq!(root_resolved.qualified_spec, None);
    let root_cell = root_resolved
        .resolved
        .layout
        .agent_cells()
        .next()
        .expect("single cell");
    assert_eq!(root_cell.launch.model.as_deref(), Some("opus"));

    let feat_lane = rimz::ids::LaneName::dashed("feat");
    let feat_err = rimz::launcher::resolve::resolve_finalized_layout(
        Some(&snap),
        &machine,
        &effective,
        rimz::config::effective::ProfileScope::Agents,
        Some("coder"),
        None,
        &rimz::launcher::LaunchOverrides::default(),
        None,
        None,
        Some(&feat_lane),
        false,
        Some((&runtime_paths, &state_paths)),
        rimz::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect_err("launcher in #feat must refuse ambiguous bare coder");
    assert!(
        feat_err.to_string().contains("#feat"),
        "expected #feat ambiguity, got: {feat_err}"
    );

    let (launch_state_data, preview_env) = build_launch_data(
        Arc::new(machine),
        &sources,
        dir.path(),
        &runtime_paths,
        &state_paths,
        rimz::MuxName::Tmux,
    );
    let setup_data = match launch_state_data {
        LaunchDataState::Ready(setup) => setup,
        other => panic!("expected Ready launch data, got {other:?}"),
    };
    let preview_env = preview_env.expect("production preview env");

    let run_query = |query: &str| -> PreviewOutcome {
        let mut worker = PreviewWorker::new();
        worker.set_env(Arc::clone(&preview_env));
        worker.set_snapshot(Some(Arc::new(snap.clone())));
        let mut state = PaletteState::new(Mode::New, None, "room").with_launch(*setup_data.clone());
        press_text(&mut state, query);
        let req = state.preview_request_needed().expect("preview request");
        state.sync_preview_key(Some(req.key.clone()), Instant::now());
        worker.request(req);
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() || state.current_preview().is_none() {
            worker.poll(&mut state);
            assert!(Instant::now() < deadline, "preview timed out for {query:?}");
            std::thread::yield_now();
        }
        state
            .current_preview()
            .expect("preview result")
            .outcome
            .clone()
    };

    match case.as_str() {
        "root" => {
            match run_query("coder -w feat") {
                PreviewOutcome::Resolved(preview) => {
                    assert_eq!(
                        preview.model.as_deref(),
                        Some("opus"),
                        "preview of `coder -w feat` in room-root channel must match launcher and resolve standalone coder"
                    );
                }
                other => panic!(
                    "preview of `coder -w feat` in room-root channel must resolve standalone coder, not qualify by -w feat: {other:?}"
                ),
            }
            match run_query("coder --channel feat") {
                PreviewOutcome::Refused(msg) => {
                    assert!(
                        msg.contains("#feat") && msg.contains("forge.coder"),
                        "explicit `--channel feat` must still qualify against #feat: {msg:?}"
                    );
                }
                other => panic!(
                    "preview of `coder --channel feat` must refuse as ambiguous in #feat, got: {other:?}"
                ),
            }
        }
        "channel" => {
            match run_query("coder -w other") {
                PreviewOutcome::Refused(msg) => {
                    assert!(
                        msg.contains("#feat") && msg.contains("forge.coder"),
                        "ambient RIMZ_CHANNEL=feat must qualify `coder -w other` against #feat: {msg:?}"
                    );
                }
                other => panic!(
                    "preview of `coder -w other` under RIMZ_CHANNEL=feat must refuse as ambiguous in #feat, got: {other:?}"
                ),
            }
            match run_query("coder --channel root") {
                PreviewOutcome::Resolved(preview) => {
                    assert_eq!(
                        preview.model.as_deref(),
                        Some("opus"),
                        "explicit `--channel root` must override ambient RIMZ_CHANNEL=feat"
                    );
                }
                other => panic!(
                    "preview of `coder --channel root` under RIMZ_CHANNEL=feat must resolve standalone coder, got: {other:?}"
                ),
            }
        }
        other => panic!("unexpected case {other:?}"),
    }
}

#[test]
fn hash_scope_stays_in_agents_mode_and_lists_all_cards_under_worktree_headers() {
    assert_eq!(Mode::from_query("#"), Mode::Cards);
    assert_eq!(Mode::from_query("#pal"), Mode::Cards);

    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    let mut source = cards();
    source[0].id = "c1".to_owned();
    source[0].label = "@coder".to_owned();
    source[0].worktree = "palette-seams".to_owned();
    source[0].branch = "palette-seams".to_owned();
    source[0].pr = Some(2231);
    source[0].group_key = "channel:palette-seams".to_owned();
    source[1].id = "c2".to_owned();
    source[1].label = "@scout".to_owned();
    source[1].worktree = "palette-seams".to_owned();
    source[1].branch = "palette-seams".to_owned();
    source[1].pr = Some(2231);
    source[1].group_key = "channel:palette-seams".to_owned();
    let mut main_card = source[0].clone();
    main_card.id = "c3".to_owned();
    main_card.pane = Some(pane(3));
    main_card.label = "@lead".to_owned();
    main_card.target = "@lead#main".to_owned();
    main_card.worktree = "main".to_owned();
    main_card.branch = "main".to_owned();
    main_card.pr = None;
    main_card.group_key = "channel:main".to_owned();
    source.push(main_card);

    state.refresh(source, true);
    state.set_query("#".to_owned());

    assert_eq!(state.mode(), Mode::Cards);
    let ids: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(ids, vec!["c1", "c2", "c3"]);

    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("[Agents]") && frame.contains("# █"),
        "hash scope must keep Agents tab and draw `# ` sigil:\n{frame}"
    );
    assert!(
        !frame.contains("WORKTREES"),
        "old WORKTREES sub-view header must be gone:\n{frame}"
    );
    assert!(
        frame.contains("palette-seams")
            && frame.contains("@coder")
            && frame.contains("@scout")
            && frame.contains("@lead"),
        "hash scope must draw worktree headers and every card under them:\n{frame}"
    );
}

#[test]
fn hash_scope_filters_groups_by_name_branch_or_pr_whole_and_mode_worktrees_seeds_hash() {
    #[derive(clap::Parser)]
    struct Harness {
        #[command(flatten)]
        args: PaletteArgs,
    }
    let parsed = <Harness as clap::Parser>::try_parse_from(["rimz", "--mode", "worktrees"])
        .expect("--mode worktrees must be accepted")
        .args;
    assert_eq!(parsed.mode, SeedMode::Worktrees);
    let mut seeded = seed_palette_state(parsed.mode, Some(pane(1)), "rimz-7552");
    assert_eq!(seeded.mode(), Mode::Cards);
    assert_eq!(seeded.query, "#");
    assert_eq!(seeded.cursor, 1);
    assert_eq!(seeded.worktree_scope_query(), Some(""));
    seeded.handle_key(KeyCode::Backspace, KeyModifiers::NONE, 10);
    assert_eq!(seeded.query, "");
    assert_eq!(seeded.mode(), Mode::Cards);
    assert_eq!(
        popup_args(&parsed, "room", rimz::MuxName::Tmux, Some(&pane(1))),
        [
            "palette",
            "--mode",
            "worktrees",
            "--session-name",
            "room",
            "--mux",
            "tmux",
            "--from-pane",
            "tmux:%1",
        ]
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    let mut source = cards();
    source[0].id = "c1".to_owned();
    source[0].label = "@coder".to_owned();
    source[0].worktree = "palette-seams".to_owned();
    source[0].branch = "feat-seams".to_owned();
    source[0].pr = Some(2231);
    source[0].group_key = "channel:palette-seams".to_owned();
    source[1].id = "c2".to_owned();
    source[1].label = "@scout".to_owned();
    source[1].worktree = "palette-seams".to_owned();
    source[1].branch = "feat-seams".to_owned();
    source[1].pr = Some(2231);
    source[1].group_key = "channel:palette-seams".to_owned();
    let mut other = source[0].clone();
    other.id = "c3".to_owned();
    other.pane = Some(pane(3));
    other.label = "@deft-forge".to_owned();
    other.target = "@deft-forge#stage-file".to_owned();
    other.worktree = "stage-file".to_owned();
    other.branch = "stage-branch".to_owned();
    other.pr = Some(2146);
    other.group_key = "channel:stage-file".to_owned();
    source.push(other);

    state.refresh(source, true);

    state.set_query("#pal".to_owned());
    let by_name: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(by_name, vec!["c1", "c2"]);

    state.set_query("#stage-branch".to_owned());
    let by_branch: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(by_branch, vec!["c3"]);

    state.set_query("#2231".to_owned());
    let by_pr: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(by_pr, vec!["c1", "c2"]);

    state.set_query("#zzq".to_owned());
    assert!(state.entries().is_empty());
    assert_eq!(
        state.list_message().map(|msg| msg.text),
        Some("no matching worktree".to_owned())
    );
}

fn inbox_agent_row(
    handle: &str,
    pane_num: u32,
    kind: &str,
    status: AgentStatus,
    unread: bool,
    last_activity: jiff::Timestamp,
    mut card: AgentCard,
) -> (SidebarRow, AgentState) {
    card.handle = Some(handle.to_owned());
    card.status = status;
    let registered_at = card.registered_at;
    let pane_ref: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": pane(pane_num),
        "session_name": "rimz-7552",
    }))
    .unwrap();
    let row = SidebarRow {
        id: handle.to_owned(),
        name: kind.to_owned(),
        pane: Some(pane_ref),
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity,
        card: RowCard::Agent(card.into()),
    };
    let mut agent = AgentState::stub(kind, handle, status);
    agent.name = Some(handle.to_owned());
    agent.name_explicit = true;
    agent.last_activity = last_activity;
    agent.last_seen = last_activity;
    agent.registered_at = registered_at;
    agent.waiting_since = (status == AgentStatus::Waiting).then_some(last_activity);
    (row, agent)
}

fn inbox_snapshot(
    root: PathBuf,
    worktree_channels: std::collections::BTreeMap<PathBuf, String>,
    agents: Vec<AgentState>,
    worktree_groups: Vec<SidebarWorktreeGroup>,
    now: jiff::Timestamp,
) -> SidebarSnapshot {
    let ws = rimz::ids::WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(ws, agents, now);
    snap.project_root = Some(root);
    snap.worktree_channels = worktree_channels;
    snap.worktree_groups = worktree_groups.into();
    snap
}

fn inbox_group(
    key: &str,
    label: &str,
    branch: Option<&str>,
    kind: rimz::store::snapshot::SidebarWorktreeKind,
    root_lane: bool,
    rows: Vec<SidebarRow>,
) -> SidebarWorktreeGroup {
    SidebarWorktreeGroup {
        key: key.to_owned(),
        label: label.to_owned(),
        label_qualifier: None,
        branch: branch.map(str::to_owned),
        kind,
        place: None,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        stalled_since: None,
        status_counts: Vec::new(),
        rows: rows.into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: Some("main".to_owned()),
        root_lane,
        inactive: None,
        clean: None,
        landed: None,
        trunk_sync: Some(rimz::store::snapshot::WorktreeTrunkSync::Diverged),
        pr_state: None,
        pr_queue: None,
        pr_conflicting: false,
        ci: None,
        pr_number: None,
        pr_url: None,
        pr_stack: Default::default(),
    }
}

fn inbox_sub_mins(now: jiff::Timestamp, mins: i64) -> jiff::Timestamp {
    now.checked_sub(jiff::SignedDuration::from_mins(mins))
        .unwrap()
}

fn inbox_sub_hours(now: jiff::Timestamp, hours: i64) -> jiff::Timestamp {
    now.checked_sub(jiff::SignedDuration::from_hours(hours))
        .unwrap()
}

fn inbox_test_snapshot(now: jiff::Timestamp) -> SidebarSnapshot {
    use rimz::agents::{AskKind, DelegatedWait, DelegatedWaitStart, OpenAsk};
    use rimz::ids::{AgentKind, AskId};
    use rimz::store::snapshot::{
        ProcessState, SidebarInactive, SidebarPlace, SidebarWorktreeKind, WorktreeCi,
        WorktreePrState, WorktreeTrunkSync,
    };

    let root = PathBuf::from("/workspace/main");
    let wt_engine = PathBuf::from("/workspace/worktrees/engine-dedup");
    let wt_seams = PathBuf::from("/workspace/worktrees/palette-seams");
    let wt_compact = PathBuf::from("/workspace/worktrees/compact-strand");
    let wt_account = PathBuf::from("/workspace/worktrees/account-facts");

    let (mut level_row, mut level_agent) = inbox_agent_row(
        "level-kernel",
        2,
        "claude",
        AgentStatus::Waiting,
        true,
        inbox_sub_mins(now, 4),
        AgentCard {
            ask_detail: Some("Bash: cargo xtask check --all".to_owned()),
            description: Some("palette overhaul".to_owned()),
            ..Default::default()
        },
    );
    level_row.worktree_branch = Some("main".to_owned());
    level_agent.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::Permission,
        detail: Some("Bash: cargo xtask check --all".to_owned()),
        extra_questions: 0,
        native_key: None,
        granted_mode: None,
        since: inbox_sub_mins(now, 4),
    });

    let (mut witty_row, witty_agent) = inbox_agent_row(
        "witty-lens",
        3,
        "claude",
        AgentStatus::Failed,
        false,
        inbox_sub_mins(now, 9),
        AgentCard {
            turn_error_label: Some("API Error: 529 overloaded".to_owned()),
            description: Some("triage hooks".to_owned()),
            ..Default::default()
        },
    );
    witty_row.worktree_branch = Some("main".to_owned());

    let (mut sure_row, sure_agent) = inbox_agent_row(
        "sure-vista",
        4,
        "codex",
        AgentStatus::Success,
        true,
        inbox_sub_mins(now, 18),
        AgentCard {
            description: Some("m2 anchors".to_owned()),
            ..Default::default()
        },
    );
    sure_row.worktree_branch = Some("main".to_owned());

    let (mut kind_row, kind_agent) = inbox_agent_row(
        "kind-cloud",
        5,
        "claude",
        AgentStatus::Paused,
        true,
        inbox_sub_mins(now, 6),
        AgentCard {
            turn_error_label: Some("usage limit; resets 14:00".to_owned()),
            description: Some("pause test".to_owned()),
            ..Default::default()
        },
    );
    kind_row.worktree_branch = Some("main".to_owned());

    let (mut ux_row, ux_agent) = inbox_agent_row(
        "ux-palette-r4",
        1,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("palette UX round 4".to_owned()),
            ..Default::default()
        },
    );
    ux_row.worktree_branch = Some("main".to_owned());

    let (mut native_fail_row, native_fail_agent) = inbox_agent_row(
        "native-parent",
        6,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 2),
        AgentCard {
            description: Some("parent with failed child".to_owned()),
            sub_agents: vec![SidebarSubAgent {
                id: "native-child-1".to_owned(),
                kind: AgentKind::new_unchecked("claude"),
                name: "sub".to_owned(),
                petname: None,
                pane: None,
                provider_native: true,
                reopenable: false,
                prior_turn: false,
                status: AgentStatus::Failed,
                stalled: false,
                compacting: false,
                phase: rimz::agents::TurnPhase::Idle,
                turn_error_label: Some("tool failed".to_owned()),
                task: None,
                first_prompt: None,
                profile: None,
                lane: None,
                model: None,
                fast: false,
                effort: None,
                description: None,
                tokens: None,
                context_window: None,
                compaction_count: 0,
                cost_usd: None,
                elapsed_secs: None,
                started_at: None,
                finished_at: None,
                rested_at: None,
                last_activity: inbox_sub_mins(now, 2),
                quiet_since: None,
                registered_at: None,
            }],
            ..Default::default()
        },
    );
    native_fail_row.worktree_branch = Some("main".to_owned());

    let stuck_sh = SidebarRow {
        id: "proc-sh".to_owned(),
        name: "sh".to_owned(),
        pane: Some(
            serde_json::from_value(serde_json::json!({
                "pane_id": pane(7),
                "session_name": "rimz-7552",
            }))
            .unwrap(),
        ),
        worktree_path: Some(root.display().to_string()),
        checkout: None,
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: inbox_sub_mins(now, 15),
        card: RowCard::Process(ProcessCard {
            state: ProcessState::Stuck,
            ..Default::default()
        }),
    };

    let (mut tidy_row, tidy_agent) = inbox_agent_row(
        "tidy-valley",
        8,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 11),
        AgentCard {
            description: Some("cli engine debt".to_owned()),
            delegated_wait: Some(DelegatedWait {
                child_id: "explore-3".to_owned(),
                kind: AgentKind::new_unchecked("claude"),
                handle: "explore-3".to_owned(),
                pane: None,
                start: DelegatedWaitStart::Unknown,
                detail: None,
                own_turn_running: false,
            }),
            ..Default::default()
        },
    );
    tidy_row.worktree_path = Some(wt_engine.display().to_string());
    tidy_row.worktree_branch = Some("engine-dedup".to_owned());

    let (mut coder_row, mut coder_agent) = inbox_agent_row(
        "coder",
        9,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("m2 palette seams".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    coder_row.worktree_path = Some(wt_seams.display().to_string());
    coder_row.worktree_branch = Some("palette-seams".to_owned());
    coder_agent.team = Some("forge".to_owned());
    coder_agent.role = Some("coder".to_owned());

    let (mut scout_row, mut scout_agent) = inbox_agent_row(
        "scout",
        10,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 12),
        AgentCard {
            description: Some("map draft.rs callers".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    scout_row.worktree_path = Some(wt_seams.display().to_string());
    scout_row.worktree_branch = Some("palette-seams".to_owned());
    scout_agent.team = Some("forge".to_owned());
    scout_agent.role = Some("scout".to_owned());

    let (mut hardy_row, hardy_agent) = inbox_agent_row(
        "hardy-badge",
        11,
        "codex",
        AgentStatus::Idle,
        false,
        inbox_sub_hours(now, 48),
        AgentCard {
            description: Some("ralph usable".to_owned()),
            ..Default::default()
        },
    );
    hardy_row.worktree_path = Some(wt_account.display().to_string());
    hardy_row.worktree_branch = Some("account-facts".to_owned());

    let mut g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![
            level_row,
            witty_row,
            sure_row,
            kind_row,
            ux_row,
            native_fail_row,
            stuck_sh,
        ],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    g_main.ci = Some(WorktreeCi::Passing);

    let mut g_engine = inbox_group(
        "channel:engine-dedup",
        "engine-dedup",
        Some("engine-dedup"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![tidy_row],
    );
    g_engine.place = Some(SidebarPlace {
        path: wt_engine.clone(),
        foreign: false,
    });

    let mut g_seams = inbox_group(
        "channel:palette-seams",
        "palette-seams",
        Some("palette-seams"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_row, scout_row],
    );
    g_seams.place = Some(SidebarPlace {
        path: wt_seams.clone(),
        foreign: false,
    });
    g_seams.team = Some("forge".to_owned());
    g_seams.ci = Some(WorktreeCi::Pending);
    g_seams.pr_number = Some(2231);
    g_seams.pr_state = Some(WorktreePrState::Open);

    let mut g_compact = inbox_group(
        "channel:compact-strand",
        "compact-strand",
        Some("compact-strand"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_compact.place = Some(SidebarPlace {
        path: wt_compact.clone(),
        foreign: false,
    });
    g_compact.ci = Some(WorktreeCi::Failing);
    g_compact.pr_number = Some(2149);
    g_compact.pr_state = Some(WorktreePrState::Open);
    g_compact.pr_conflicting = true;

    let mut g_account = inbox_group(
        "channel:account-facts",
        "account-facts",
        Some("account-facts"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![hardy_row],
    );
    g_account.place = Some(SidebarPlace {
        path: wt_account.clone(),
        foreign: false,
    });
    g_account.inactive = Some(SidebarInactive::Landed);
    g_account.landed = Some(true);
    g_account.trunk_sync = Some(WorktreeTrunkSync::Merged);
    g_account.ci = Some(WorktreeCi::Passing);
    g_account.pr_number = Some(2140);
    g_account.pr_state = Some(WorktreePrState::Merged);

    let mut worktree_channels = std::collections::BTreeMap::new();
    worktree_channels.insert(wt_engine, "engine-dedup".to_owned());
    worktree_channels.insert(wt_seams, "palette-seams".to_owned());
    worktree_channels.insert(wt_compact, "compact-strand".to_owned());
    worktree_channels.insert(wt_account, "account-facts".to_owned());

    inbox_snapshot(
        root,
        worktree_channels,
        vec![
            level_agent,
            witty_agent,
            sure_agent,
            kind_agent,
            ux_agent,
            native_fail_agent,
            tidy_agent,
            coder_agent,
            scout_agent,
            hardy_agent,
        ],
        vec![g_main, g_engine, g_seams, g_compact, g_account],
        now,
    )
}

#[test]
fn inbox_order_and_sections_follow_pr_a_inbox_key_and_lift_groups() {
    let now = fixtures::fixture_now();
    let snap = inbox_test_snapshot(now);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let ids: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(
        ids,
        vec![
            "tidy-valley",
            "level-kernel",
            "witty-lens",
            "native-parent",
            "sure-vista",
            "kind-cloud",
            "ux-palette-r4",
            "proc-sh",
            "coder",
            "scout",
            "rowless:channel:compact-strand",
            "hardy-badge",
        ]
    );

    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("NEEDS YOU") && frame.contains("UNREAD") && frame.contains("INACTIVE"),
        "inbox sections must render:\n{frame}"
    );
    assert!(
        frame.contains("1 above"),
        "group whose cards were all lifted must show `1 above`:\n{frame}"
    );
    assert!(
        frame.contains("⑂ palette-seams · forge ◌ #2231") && frame.contains("⑃ open"),
        "worktree header must show lane glyph, team, CI, PR, and state word:\n{frame}"
    );
    assert!(
        frame.contains("↩ account-facts ✓ #2140") && frame.contains("✓ merged"),
        "landed inactive header must show merge glyph and merged marker:\n{frame}"
    );
    assert!(
        frame.contains("? @tidy-valley")
            && frame.contains("? @level-kernel")
            && frame.contains("! @witty-lens")
            && frame.contains("✓ @sure-vista")
            && frame.contains("⏸\u{FE0E} @kind-cloud")
            && frame.contains("⢿ @ux-palette-r4"),
        "rows must draw sidebar status glyphs:\n{frame}"
    );
}

#[test]
fn inbox_zero_count_needs_you_header_and_no_unread_when_empty() {
    let now = fixtures::fixture_now();
    let (ux_row, ux_agent) = inbox_agent_row(
        "ux-palette-r4",
        1,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("palette UX round 4".to_owned()),
            ..Default::default()
        },
    );
    let (open_row, open_agent) = inbox_agent_row(
        "open-river",
        2,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_hours(now, 2),
        AgentCard {
            description: Some("stage the file split".to_owned()),
            ..Default::default()
        },
    );
    let mut g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        rimz::store::snapshot::SidebarWorktreeKind::Worktree,
        true,
        vec![ux_row, open_row],
    );
    g_main.ci = Some(rimz::store::snapshot::WorktreeCi::Passing);
    let snap = inbox_snapshot(
        PathBuf::from("/workspace/main"),
        std::collections::BTreeMap::new(),
        vec![ux_agent, open_agent],
        vec![g_main],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    let needs_line = frame
        .lines()
        .find(|line| line.contains("NEEDS YOU"))
        .unwrap_or_else(|| panic!("NEEDS YOU header missing:\n{frame}"));
    assert!(
        needs_line.contains("0"),
        "empty NEEDS YOU header must print 0:\n{frame}"
    );
    assert!(
        !frame.contains("UNREAD"),
        "UNREAD header must be omitted when empty:\n{frame}"
    );
}

#[test]
fn inbox_ages_and_fallback_tilde_reflect_wait_clock_provenance() {
    use rimz::agents::state::{RaisedAsk, RaisedAskState};
    use rimz::agents::{AskKind, DelegatedWait, DelegatedWaitStart, OpenAsk};
    use rimz::ids::{AgentKind, AskId};
    use rimz::store::snapshot::SidebarWorktreeKind;

    let now = fixtures::fixture_now();
    let (obs_row, mut obs_agent) = inbox_agent_row(
        "obs",
        1,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 4),
        AgentCard {
            ask_detail: Some("run checks".to_owned()),
            ..Default::default()
        },
    );
    obs_agent.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::Permission,
        detail: Some("run checks".to_owned()),
        extra_questions: 0,
        native_key: None,
        granted_mode: None,
        since: inbox_sub_mins(now, 4),
    });

    let raised_at = inbox_sub_mins(now, 7);
    let (raised_row, mut raised_agent) = inbox_agent_row(
        "raised",
        2,
        "claude",
        AgentStatus::Waiting,
        false,
        raised_at,
        AgentCard {
            ask_detail: Some("which option".to_owned()),
            overlay_raised_at: Some(raised_at),
            ..Default::default()
        },
    );
    raised_agent.raised_ask = Some(RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at,
        basis_at: raised_at,
        opened_at: Some(raised_at),
        raised_by: None,
        text: Some("which option".to_owned()),
        brief: Some("which option".to_owned()),
    });

    let (noreq_row, noreq_agent) = inbox_agent_row(
        "noreq",
        3,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 5),
        AgentCard {
            turn_error_label: Some("turn never reached model".to_owned()),
            overlay_raised_at: Some(inbox_sub_mins(now, 5)),
            ..Default::default()
        },
    );

    let (del_row, del_agent) = inbox_agent_row(
        "del",
        4,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 11),
        AgentCard {
            delegated_wait: Some(DelegatedWait {
                child_id: "c1".to_owned(),
                kind: AgentKind::new_unchecked("claude"),
                handle: "explore-3".to_owned(),
                pane: None,
                start: DelegatedWaitStart::Unknown,
                detail: None,
                own_turn_running: false,
            }),
            ..Default::default()
        },
    );

    let (fail_row, fail_agent) = inbox_agent_row(
        "fail",
        5,
        "claude",
        AgentStatus::Failed,
        false,
        inbox_sub_mins(now, 9),
        AgentCard {
            turn_error_label: Some("529 overloaded".to_owned()),
            ..Default::default()
        },
    );

    let (run_row, run_agent) = inbox_agent_row(
        "run",
        6,
        "claude",
        AgentStatus::Running,
        false,
        inbox_sub_mins(now, 3),
        AgentCard {
            description: Some("working".to_owned()),
            ..Default::default()
        },
    );

    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![obs_row, raised_row, noreq_row, del_row, fail_row, run_row],
    );
    let snap = inbox_snapshot(
        PathBuf::from("/workspace/main"),
        std::collections::BTreeMap::new(),
        vec![
            obs_agent,
            raised_agent,
            noreq_agent,
            del_agent,
            fail_agent,
            run_agent,
        ],
        vec![g_main],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );
    let buf = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let text = fixtures::buffer_text(&buf);

    let line_for = |handle: &str| {
        text.lines()
            .filter_map(|line| line.split('│').next())
            .find(|left| left.contains(handle))
            .unwrap_or_else(|| panic!("missing {handle} in:\n{text}"))
            .to_owned()
    };
    assert!(
        line_for("@obs").contains(" 4m") && !line_for("@obs").contains("~4m"),
        "observed ask age must print plain:\n{}",
        line_for("@obs")
    );
    assert!(
        line_for("@raised").contains(" 7m") && !line_for("@raised").contains("~7m"),
        "raised ask age must print plain:\n{}",
        line_for("@raised")
    );
    assert!(
        line_for("@noreq").contains("~5m"),
        "no-request overlay age must print with ~:\n{}",
        line_for("@noreq")
    );
    assert!(
        line_for("@del").contains("~11m"),
        "delegated wait age must print with ~:\n{}",
        line_for("@del")
    );
    assert!(
        line_for("@fail").contains(" 9m") && !line_for("@fail").contains("~9m"),
        "failed row age must print plain without ~:\n{}",
        line_for("@fail")
    );
    assert!(
        !line_for("@run").contains("3m"),
        "running row must leave age blank:\n{}",
        line_for("@run")
    );
}

#[test]
fn inbox_initial_selection_skips_opener_and_commands_still_target_opener() {
    let now = fixtures::fixture_now();
    let snap = inbox_test_snapshot(now);

    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );
    assert_eq!(
        state.entries()[state.selected].id,
        "tidy-valley",
        "must pick oldest non-opener NEEDS YOU row"
    );
    assert_eq!(
        state.target().map(|card| card.id.as_str()),
        Some("ux-palette-r4"),
        "> Commands target must still default to opener"
    );

    let mut opener_waits = PaletteState::new(Mode::Cards, Some(pane(8)), "rimz-7552");
    opener_waits.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );
    assert_eq!(
        opener_waits.entries()[0].id,
        "tidy-valley",
        "opener stays listed first in NEEDS YOU"
    );
    assert_eq!(
        opener_waits.entries()[opener_waits.selected].id,
        "level-kernel",
        "initial selection must skip opener's own waiting pane"
    );

    opener_waits.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(opener_waits.card_actions().is_some());
    opener_waits.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert_eq!(
        opener_waits.entries()[opener_waits.selected].id,
        "level-kernel",
        "Esc from ACTIONS must preserve selection"
    );

    let (wait_row, wait_agent) = inbox_agent_row(
        "opener-wait",
        20,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 5),
        AgentCard::default(),
    );
    let (unread_row, unread_agent) = inbox_agent_row(
        "other-unread",
        21,
        "codex",
        AgentStatus::Success,
        true,
        inbox_sub_mins(now, 2),
        AgentCard::default(),
    );
    let g_only = inbox_group(
        "root",
        "main",
        Some("main"),
        rimz::store::snapshot::SidebarWorktreeKind::Worktree,
        true,
        vec![wait_row, unread_row],
    );
    let snap_unread = inbox_snapshot(
        PathBuf::from("/workspace/main"),
        std::collections::BTreeMap::new(),
        vec![wait_agent, unread_agent],
        vec![g_only],
        now,
    );
    let mut fall_unread = PaletteState::new(Mode::Cards, Some(pane(20)), "rimz-7552");
    fall_unread.refresh_room_at(
        room_roster_with_root(&snap_unread, snap_unread.project_root.as_deref()),
        true,
        now,
    );
    assert_eq!(
        fall_unread.entries()[fall_unread.selected].id,
        "other-unread",
        "must fall back to first non-opener UNREAD row"
    );

    let (calm_a_row, calm_a_agent) = inbox_agent_row(
        "calm-a",
        30,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard::default(),
    );
    let (calm_b_row, calm_b_agent) = inbox_agent_row(
        "calm-b",
        31,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 5),
        AgentCard::default(),
    );
    let g_calm = inbox_group(
        "root",
        "main",
        Some("main"),
        rimz::store::snapshot::SidebarWorktreeKind::Worktree,
        true,
        vec![calm_a_row, calm_b_row],
    );
    let snap_calm = inbox_snapshot(
        PathBuf::from("/workspace/main"),
        std::collections::BTreeMap::new(),
        vec![calm_a_agent, calm_b_agent],
        vec![g_calm],
        now,
    );
    let mut fall_opener = PaletteState::new(Mode::Cards, Some(pane(31)), "rimz-7552");
    fall_opener.refresh_room_at(
        room_roster_with_root(&snap_calm, snap_calm.project_root.as_deref()),
        true,
        now,
    );
    assert_eq!(
        fall_opener.entries()[fall_opener.selected].id,
        "calm-b",
        "with no NEEDS YOU or UNREAD, initial selection must pick opener's own card"
    );
}

#[test]
fn inbox_typing_flattens_ranks_with_team_and_role_and_breaks_ties_by_inbox_order() {
    let now = fixtures::fixture_now();
    let (deft_row, deft_agent) = inbox_agent_row(
        "deft-forge",
        1,
        "codex",
        AgentStatus::Idle,
        false,
        inbox_sub_hours(now, 3),
        AgentCard {
            description: Some("ralph schema".to_owned()),
            ..Default::default()
        },
    );
    let (coder_row, mut coder_agent) = inbox_agent_row(
        "coder",
        2,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("m2 palette seams".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    coder_agent.team = Some("forge".to_owned());
    coder_agent.role = Some("coder".to_owned());
    let (scout_row, mut scout_agent) = inbox_agent_row(
        "scout",
        3,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 5),
        AgentCard {
            description: Some("map callers".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    scout_agent.team = Some("forge".to_owned());
    scout_agent.role = Some("scout".to_owned());

    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        rimz::store::snapshot::SidebarWorktreeKind::Worktree,
        true,
        vec![deft_row, coder_row, scout_row],
    );
    let snap = inbox_snapshot(
        PathBuf::from("/workspace/main"),
        std::collections::BTreeMap::new(),
        vec![deft_agent, coder_agent, scout_agent],
        vec![g_main],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );
    state.set_query("forge".to_owned());

    let ids: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(
        ids,
        vec!["deft-forge", "scout", "coder"],
        "Label match wins first, then Team matches tie-broken by empty-query inbox order (Waiting before Running)"
    );

    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        !frame.contains("NEEDS YOU") && !frame.contains("⑂ main"),
        "typing query must flatten without section or worktree headers:\n{frame}"
    );
    assert!(
        frame.contains("forge · scout") && frame.contains("forge · coder"),
        "Team winning field must display `team · role` in the description slot:\n{frame}"
    );
}

#[test]
fn inbox_rowless_open_pr_group_shows_selectable_row_and_seeds_new() {
    use rimz::store::snapshot::{SidebarPlace, SidebarWorktreeKind, WorktreeCi, WorktreePrState};

    let wt_compact = PathBuf::from("/workspace/worktrees/compact-strand");
    let other_path = PathBuf::from("/external/other-repo");

    let mut g_compact = inbox_group(
        "channel:compact-strand",
        "compact-strand",
        Some("compact-strand"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_compact.place = Some(SidebarPlace {
        path: wt_compact.clone(),
        foreign: false,
    });
    g_compact.ci = Some(WorktreeCi::Failing);
    g_compact.pr_number = Some(2149);
    g_compact.pr_state = Some(WorktreePrState::Open);
    g_compact.pr_conflicting = true;

    let mut g_other = inbox_group(
        "other:repo",
        "other-repo",
        Some("fix-thing"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_other.place = Some(SidebarPlace {
        path: other_path.clone(),
        foreign: true,
    });
    g_other.pr_number = Some(77);
    g_other.pr_state = Some(WorktreePrState::Open);

    let mut worktree_channels = std::collections::BTreeMap::new();
    worktree_channels.insert(wt_compact, "compact-strand".to_owned());

    let now = fixtures::fixture_now();
    let snap = inbox_snapshot(
        PathBuf::from("/workspace/main"),
        worktree_channels,
        Vec::new(),
        vec![g_compact, g_other],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    assert!(
        !state.is_direct_esc_close(),
        "rowless open-PR group must prevent empty-roster direct-Esc close"
    );
    assert!(
        state.list_message().is_none(),
        "rowless open-PR group must not show `no cards yet`"
    );

    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("NEEDS YOU") && frame.contains("0"),
        "zero-count NEEDS YOU header must still show above rowless group:\n{frame}"
    );
    assert!(
        frame.contains("⑂ compact-strand ✕ #2149")
            && frame.contains("↯ conflict")
            && frame.contains("no agents · ⏎ new agent here")
            && frame.contains("opens New in compact-strand")
            && frame.contains("⏎ new agent here"),
        "rowless group row and footer must render:\n{frame}"
    );

    let mut scoped = state.clone();
    scoped.set_query("#compact".to_owned());
    assert_eq!(scoped.entries().len(), 1);
    assert_eq!(scoped.entries()[0].id, "rowless:channel:compact-strand");

    let mut wt_enter = state.clone();
    wt_enter.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(wt_enter.mode(), Mode::New);
    assert_eq!(wt_enter.query, "+ -w compact-strand");

    let mut other_enter = state.clone();
    other_enter.move_selection(1);
    other_enter.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
    assert_eq!(other_enter.mode(), Mode::New);
    assert_eq!(other_enter.query, "+ --cwd /external/other-repo");
}

#[test]
fn inbox_small_sizes_drop_headers_columns_and_compact_worktree_header() {
    let now = fixtures::fixture_now();
    let snap = inbox_test_snapshot(now);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let tiny = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 32, 8, true));
    assert!(
        !tiny.contains("NEEDS YOU") && !tiny.contains("⑂ main"),
        "headers must drop when list viewport has fewer than 6 rows (32x8):\n{tiny}"
    );
    assert!(
        tiny.contains("? @tidy-valley") && tiny.contains("~11m") && !tiny.contains("claude"),
        "under 33 cols must drop description and kind while keeping glyph, handle, and age:\n{tiny}"
    );

    let narrow = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 40, 16, true));
    let narrow_list = narrow.lines().take(14).collect::<Vec<_>>().join("\n");
    assert!(
        narrow_list.contains("NEEDS YOU")
            && narrow_list.contains("? @tidy-valley")
            && narrow_list.contains("claude")
            && narrow_list.contains("~11m")
            && !narrow_list.contains("@explore-3"),
        "at 40x16 (<44 cols, >=6 rows) headers, kind, and age stay while description drops:\n{narrow}"
    );

    let mut scoped = state.clone();
    scoped.set_query("#pal".to_owned());
    let compact = fixtures::buffer_text(&fixtures::render_state_buffer(&mut scoped, 60, 16, true));
    let header_line = compact
        .lines()
        .find(|line| line.contains("⑂ palette-seams"))
        .unwrap_or("");
    assert!(
        header_line.contains("⑂ palette-seams ◌ #2231")
            && header_line.contains("⑃")
            && !header_line.contains("· forge")
            && !header_line.contains("⑃ open"),
        "at 60 cols worktree header drops `· team` and PR state word while keeping marker glyph:\n{compact}"
    );
}

#[test]
fn inbox_tick_ages_marks_dirty_only_when_formatted_age_changes() {
    let now = fixtures::fixture_now();
    let snap = inbox_test_snapshot(now);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let same_minute = now
        .checked_add(jiff::SignedDuration::from_secs(30))
        .expect("advance 30s");
    assert!(
        !state.tick_ages(same_minute),
        "staying inside the same minute bucket must not mark dirty"
    );

    let next_minute = now
        .checked_add(jiff::SignedDuration::from_secs(60))
        .expect("advance 60s");
    assert!(
        state.tick_ages(next_minute),
        "crossing a minute bucket must mark dirty and redraw updated ages"
    );
    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("~12m") && frame.contains("5m"),
        "advanced clock must update printed ages:\n{frame}"
    );
}

#[test]
fn details_pane_waiting_observed_and_fallback_ages_asks_and_clock_note() {
    use rimz::agents::{
        AgentContext, AskKind, DelegatedWait, DelegatedWaitStart, OpenAsk, QueuedAsk,
    };
    use rimz::ids::{AgentKind, AskId};
    use rimz::store::snapshot::{SidebarWorktreeKind, WorktreeCi};

    let now = fixtures::fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_engine = PathBuf::from("/workspace/worktrees/engine-dedup");

    let (mut level_row, mut level_agent) = inbox_agent_row(
        "level-kernel",
        2,
        "claude",
        AgentStatus::Waiting,
        true,
        inbox_sub_mins(now, 4),
        AgentCard {
            ask_detail: Some("Bash: cargo xtask check --all".to_owned()),
            extra_questions: 1,
            queued_asks: vec![QueuedAsk {
                id: AskId::new(),
                detail: "second queued".to_owned(),
                since: inbox_sub_mins(now, 2),
                native_key: String::new(),
            }],
            description: Some("palette overhaul".to_owned()),
            context: Some(AgentContext {
                source: "claude".to_owned(),
                model_display_name: Some("Opus 5.5".to_owned()),
                effort: Some("high".to_owned()),
                fast: Some(true),
                ..Default::default()
            }),
            registered_at: Some(inbox_sub_mins(now, 37)),
            ..Default::default()
        },
    );
    level_row.worktree_branch = Some("main".to_owned());
    level_agent.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::Permission,
        detail: Some("Bash: cargo xtask check --all".to_owned()),
        extra_questions: 1,
        native_key: None,
        granted_mode: None,
        since: inbox_sub_mins(now, 4),
    });

    let (mut tidy_row, tidy_agent) = inbox_agent_row(
        "tidy-valley",
        3,
        "claude",
        AgentStatus::Waiting,
        false,
        inbox_sub_mins(now, 11),
        AgentCard {
            description: Some("cli engine debt".to_owned()),
            delegated_wait: Some(DelegatedWait {
                child_id: "explore-3".to_owned(),
                kind: AgentKind::new_unchecked("claude"),
                handle: "explore-3".to_owned(),
                pane: None,
                start: DelegatedWaitStart::Unknown,
                detail: None,
                own_turn_running: false,
            }),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_sub_mins(now, 24)),
            ..Default::default()
        },
    );
    tidy_row.worktree_path = Some(wt_engine.display().to_string());
    tidy_row.worktree_branch = Some("engine-dedup".to_owned());

    let mut g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![level_row],
    );
    g_main.ci = Some(WorktreeCi::Passing);
    let g_engine = inbox_group(
        "channel:engine-dedup",
        "engine-dedup",
        Some("engine-dedup"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![tidy_row],
    );

    let mut worktree_channels = std::collections::BTreeMap::new();
    worktree_channels.insert(wt_engine, "engine-dedup".to_owned());
    let snap = inbox_snapshot(
        root,
        worktree_channels,
        vec![level_agent, tidy_agent],
        vec![g_main, g_engine],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    assert_eq!(state.entries()[state.selected].id, "tidy-valley");
    let fallback_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        fallback_frame.contains("@tidy-valley · claude")
            && fallback_frame.contains("? waiting ~11m · via @explore-3")
            && fallback_frame.contains("  @explore-3: waiting for input")
            && fallback_frame.contains("~ counts from its last activity; the")
            && fallback_frame.contains("ask time is not recorded")
            && fallback_frame.contains("cli engine debt")
            && fallback_frame.contains("where   #engine-dedup · branch")
            && fallback_frame.contains("model   Opus 5.5 · high")
            && fallback_frame.contains("active  11m ago")
            && fallback_frame.contains("started 24m ago")
            && !fallback_frame.contains("more ask")
            && !fallback_frame.contains("pet "),
        "fallback waiting details missing expected fields:\n{fallback_frame}"
    );

    state.move_selection(1);
    assert_eq!(state.entries()[state.selected].id, "level-kernel");
    let observed_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        observed_frame.contains("@level-kernel · claude")
            && observed_frame.contains("? waiting 4m · permission · unread")
            && observed_frame.contains("  Bash: cargo xtask check --all")
            && observed_frame.contains("  +2 more asks")
            && !observed_frame.contains("counts from its last activity")
            && observed_frame.contains("palette overhaul")
            && observed_frame.contains("where   #main · branch main")
            && observed_frame.contains("ci      ✓ passing on main")
            && observed_frame.contains("model   Opus 5.5 · high · fast")
            && observed_frame.contains("active  4m ago")
            && observed_frame.contains("started 37m ago")
            && !observed_frame.contains("pet "),
        "observed waiting details missing expected fields:\n{observed_frame}"
    );
}

#[test]
fn details_pane_error_paused_done_working_compacting_sleeping_idle_unloaded_and_pr_variants() {
    use rimz::store::snapshot::{
        PrStack, SidebarWorktreeKind, StackPr, WorktreeCi, WorktreePrQueue, WorktreePrState,
    };

    let now = fixtures::fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_seams = PathBuf::from("/workspace/worktrees/palette-seams");
    let wt_stack = PathBuf::from("/workspace/worktrees/stack-top");
    let wt_merged = PathBuf::from("/workspace/worktrees/account-facts");

    let (mut failed_row, failed_agent) = inbox_agent_row(
        "witty-lens",
        1,
        "claude",
        AgentStatus::Failed,
        false,
        inbox_sub_mins(now, 9),
        AgentCard {
            turn_error_label: Some("API Error: 529 overloaded".to_owned()),
            description: Some("triage hooks".to_owned()),
            ..Default::default()
        },
    );
    failed_row.worktree_branch = Some("main".to_owned());

    let (mut paused_row, paused_agent) = inbox_agent_row(
        "kind-cloud",
        2,
        "claude",
        AgentStatus::Paused,
        true,
        inbox_sub_mins(now, 6),
        AgentCard {
            turn_error_label: Some("usage limit; resets 14:00".to_owned()),
            description: Some("pause test".to_owned()),
            ..Default::default()
        },
    );
    paused_row.worktree_branch = Some("main".to_owned());

    let (mut done_row, done_agent) = inbox_agent_row(
        "sure-vista",
        3,
        "codex",
        AgentStatus::Success,
        true,
        inbox_sub_mins(now, 18),
        AgentCard {
            description: Some("m2 anchors".to_owned()),
            ..Default::default()
        },
    );
    done_row.worktree_branch = Some("main".to_owned());

    let (mut compact_row, compact_agent) = inbox_agent_row(
        "compact-bot",
        4,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            compacting: true,
            description: Some("condensing context".to_owned()),
            ..Default::default()
        },
    );
    compact_row.worktree_branch = Some("main".to_owned());

    let (mut sleep_row, sleep_agent) = inbox_agent_row(
        "stable-module",
        5,
        "claude",
        AgentStatus::Sleeping,
        false,
        inbox_sub_mins(now, 49),
        AgentCard {
            description: Some("wakes when pr[target-pruned]".to_owned()),
            ..Default::default()
        },
    );
    sleep_row.worktree_branch = Some("main".to_owned());

    let (mut unloaded_row, unloaded_agent) = inbox_agent_row(
        "open-river",
        6,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_hours(now, 2),
        AgentCard {
            unloaded: true,
            description: Some("stage the file split".to_owned()),
            ..Default::default()
        },
    );
    unloaded_row.worktree_branch = Some("main".to_owned());

    let (mut coder_row, mut coder_agent) = inbox_agent_row(
        "coder",
        7,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            team: Some("forge".to_owned()),
            description: Some("m2 palette seams".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_sub_hours(now, 1)),
            ..Default::default()
        },
    );
    coder_row.worktree_path = Some(wt_seams.display().to_string());
    coder_row.worktree_branch = Some("palette-seams".to_owned());
    coder_agent.team = Some("forge".to_owned());
    coder_agent.role = Some("coder".to_owned());

    let (mut stacked_row, stacked_agent) = inbox_agent_row(
        "stack-bot",
        8,
        "codex",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 15),
        AgentCard {
            description: Some("stacked pr".to_owned()),
            ..Default::default()
        },
    );
    stacked_row.worktree_path = Some(wt_stack.display().to_string());
    stacked_row.worktree_branch = Some("stack-top".to_owned());

    let (mut merged_row, merged_agent) = inbox_agent_row(
        "hardy-badge",
        9,
        "codex",
        AgentStatus::Idle,
        false,
        inbox_sub_hours(now, 48),
        AgentCard {
            description: Some("ralph usable".to_owned()),
            ..Default::default()
        },
    );
    merged_row.worktree_path = Some(wt_merged.display().to_string());
    merged_row.worktree_branch = Some("account-facts".to_owned());

    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![
            failed_row,
            paused_row,
            done_row,
            compact_row,
            sleep_row,
            unloaded_row,
        ],
    );
    let mut g_seams = inbox_group(
        "channel:palette-seams",
        "palette-seams",
        Some("palette-seams"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_row],
    );
    g_seams.team = Some("forge".to_owned());
    g_seams.ci = Some(WorktreeCi::Pending);
    g_seams.pr_number = Some(2231);
    g_seams.pr_state = Some(WorktreePrState::Open);

    let mut g_stack = inbox_group(
        "channel:stack-top",
        "stack-top",
        Some("stack-top"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![stacked_row],
    );
    g_stack.pr_number = Some(530);
    g_stack.pr_state = Some(WorktreePrState::Open);
    g_stack.pr_queue = Some(WorktreePrQueue::Queued);
    g_stack.pr_stack = PrStack {
        below: vec![StackPr {
            number: 522,
            url: None,
        }],
        above: Vec::new(),
    };

    let mut g_merged = inbox_group(
        "channel:account-facts",
        "account-facts",
        Some("account-facts"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![merged_row],
    );
    g_merged.pr_number = Some(2140);
    g_merged.pr_state = Some(WorktreePrState::Merged);

    let mut worktree_channels = std::collections::BTreeMap::new();
    worktree_channels.insert(wt_seams, "palette-seams".to_owned());
    worktree_channels.insert(wt_stack, "stack-top".to_owned());
    worktree_channels.insert(wt_merged, "account-facts".to_owned());
    let snap = inbox_snapshot(
        root,
        worktree_channels,
        vec![
            failed_agent,
            paused_agent,
            done_agent,
            compact_agent,
            sleep_agent,
            unloaded_agent,
            coder_agent,
            stacked_agent,
            merged_agent,
        ],
        vec![g_main, g_seams, g_stack, g_merged],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let render_id = |state: &mut PaletteState, id: &str| {
        state.selected = state
            .entries()
            .iter()
            .position(|entry| entry.id == id)
            .unwrap_or_else(|| panic!("missing entry {id}"));
        fixtures::buffer_text(&fixtures::render_state_buffer(state, 100, 30, true))
    };

    let failed = render_id(&mut state, "witty-lens");
    assert!(
        failed.contains("! failed 9m ago") && failed.contains("  API Error: 529 overloaded"),
        "failed details:\n{failed}"
    );

    let paused = render_id(&mut state, "kind-cloud");
    assert!(
        paused.contains("⏸\u{FE0E} paused 6m ago · unread")
            && paused.contains("  usage limit; resets 14:00"),
        "paused details:\n{paused}"
    );

    let done = render_id(&mut state, "sure-vista");
    assert!(
        done.contains("✓ done 18m ago · unread"),
        "done details:\n{done}"
    );

    let compacting = render_id(&mut state, "compact-bot");
    assert!(
        compacting.contains("▇ compacting") && !compacting.contains("▇ compacting "),
        "compacting details:\n{compacting}"
    );

    let sleeping = render_id(&mut state, "stable-module");
    assert!(
        sleeping.contains("☾ sleeping")
            && !sleeping.contains("☾ sleeping ")
            && sleeping.contains("active  49m ago"),
        "sleeping details:\n{sleeping}"
    );

    let unloaded = render_id(&mut state, "open-river");
    assert!(
        unloaded.contains("○ idle 2h · unloaded ❄\u{FE0E}")
            && unloaded.contains("⏎ wakes it in about a second"),
        "unloaded details:\n{unloaded}"
    );

    let coder = render_id(&mut state, "coder");
    assert!(
        coder.contains("⢿ working")
            && !coder.contains("⢿ working ")
            && coder.contains("pr      #2231 ⑃ open · CI ◌ running")
            && coder.contains("team    forge · coder")
            && coder.contains("model   Opus 5.5 · high")
            && coder.contains("active  just now")
            && coder.contains("started 1h ago"),
        "working team-seat details:\n{coder}"
    );

    let stacked = render_id(&mut state, "stack-bot");
    assert!(
        stacked.contains("pr      #522→#530 ⑃ open · ⇉ queued"),
        "stacked queued PR details:\n{stacked}"
    );

    let merged = render_id(&mut state, "hardy-badge");
    assert!(
        merged.contains("pr      #2140 ✓ merged") && !merged.contains("· CI"),
        "merged PR details:\n{merged}"
    );
}

#[test]
fn details_pane_omits_absent_fields_and_renders_process_and_rowless_group() {
    use rimz::store::snapshot::{
        ProcessCard, ProcessState, SidebarPlace, SidebarWorktreeKind, WorktreeCi, WorktreePrState,
    };

    let now = fixtures::fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_compact = PathBuf::from("/workspace/worktrees/compact-strand");
    let wt_plain = PathBuf::from("/workspace/worktrees/plain-lane");

    let (bare_row, bare_agent) = inbox_agent_row(
        "bare-agent",
        1,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 10),
        AgentCard::default(),
    );
    let sh_pane: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": pane(2),
        "session_name": "rimz-7552",
    }))
    .unwrap();
    let proc_row = SidebarRow {
        id: "proc-sh".to_owned(),
        name: "sh".to_owned(),
        pane: Some(sh_pane),
        worktree_path: Some(root.display().to_string()),
        checkout: Some(root.display().to_string()),
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: inbox_sub_mins(now, 15),
        card: RowCard::Process(ProcessCard {
            state: ProcessState::Idle,
            command_detail: None,
            ..Default::default()
        }),
    };

    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![bare_row, proc_row],
    );
    let mut g_compact = inbox_group(
        "channel:compact-strand",
        "compact-strand",
        Some("compact-strand"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_compact.place = Some(SidebarPlace {
        path: wt_compact.clone(),
        foreign: false,
    });
    g_compact.pr_number = Some(2149);
    g_compact.pr_state = Some(WorktreePrState::Open);
    g_compact.pr_conflicting = true;
    g_compact.ci = Some(WorktreeCi::Failing);

    let mut g_plain = inbox_group(
        "channel:plain-lane",
        "plain-lane",
        None,
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_plain.place = Some(SidebarPlace {
        path: wt_plain.clone(),
        foreign: false,
    });
    g_plain
        .workflows
        .push(rimz::store::snapshot::SidebarWorkflow {
            run: rimz::ids::WorkflowRunId::new(),
            workflow: "ship".to_owned(),
            scope_path: wt_plain.display().to_string(),
            step: None,
            open: 1,
            created_at: now,
            agent: None,
        });

    let mut worktree_channels = std::collections::BTreeMap::new();
    worktree_channels.insert(wt_compact, "compact-strand".to_owned());
    worktree_channels.insert(wt_plain, "plain-lane".to_owned());
    let snap = inbox_snapshot(
        root,
        worktree_channels,
        vec![bare_agent],
        vec![g_main, g_compact, g_plain],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let render_id = |state: &mut PaletteState, id: &str| {
        state.selected = state
            .entries()
            .iter()
            .position(|entry| entry.id == id)
            .unwrap_or_else(|| panic!("missing entry {id}"));
        fixtures::buffer_text(&fixtures::render_state_buffer(state, 100, 30, true))
    };

    let bare = render_id(&mut state, "bare-agent");
    assert!(
        bare.contains("where   #main")
            && bare.contains("active  10m ago")
            && !bare.contains("  pr ")
            && !bare.contains("  ci ")
            && !bare.contains("  team ")
            && !bare.contains("  model ")
            && !bare.contains("  started ")
            && !bare.contains("  pet ")
            && !bare.contains("none"),
        "absent card fields must be omitted:\n{bare}"
    );

    let proc_frame = render_id(&mut state, "proc-sh");
    assert!(
        proc_frame.lines().any(|line| line.ends_with("│ sh"))
            && !proc_frame.contains("sh ·")
            && proc_frame.contains("○ idle")
            && proc_frame.contains("where   #main · branch main")
            && !proc_frame.contains("started "),
        "process details must omit kind and started:\n{proc_frame}"
    );

    let rowless = render_id(&mut state, "rowless:channel:compact-strand");
    assert!(
        rowless.contains("#compact-strand · no agents")
            && rowless.contains("branch compact-strand")
            && rowless.contains("pr      #2149 ⑃ open · ↯ conflicts")
            && rowless.contains("ci      ✕ failing")
            && rowless.contains("⏎ opens New with where set to")
            && rowless.contains("compact-strand. Nothing launches until")
            && rowless.contains("you pick a profile and press ⏎."),
        "rowless group details must show PR, CI, and New explanation:\n{rowless}"
    );

    let plain_rowless = render_id(&mut state, "rowless:channel:plain-lane");
    assert!(
        plain_rowless.contains("#plain-lane · no agents")
            && !plain_rowless.contains("  pr ")
            && !plain_rowless.contains("  ci ")
            && plain_rowless.contains("⏎ opens New with where set to"),
        "plain rowless group must omit absent pr/ci:\n{plain_rowless}"
    );
}

#[test]
fn strip_renders_every_card_and_rowless_kind_at_60_columns() {
    let now = fixtures::fixture_now();
    let mut snap = inbox_test_snapshot(now);
    let groups = std::sync::Arc::make_mut(&mut snap.worktree_groups);
    let main_rows = std::sync::Arc::make_mut(&mut groups[0].rows);
    let (mut unloaded_row, unloaded_agent) = inbox_agent_row(
        "open-river",
        30,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_hours(now, 2),
        AgentCard {
            unloaded: true,
            description: Some("stage the file split".to_owned()),
            ..Default::default()
        },
    );
    unloaded_row.worktree_branch = Some("main".to_owned());
    main_rows.push(unloaded_row);
    std::sync::Arc::make_mut(&mut snap.agents).push(unloaded_agent);

    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let strip_for = |state: &mut PaletteState, id: &str| {
        state.selected = state
            .entries()
            .iter()
            .position(|entry| entry.id == id)
            .unwrap_or_else(|| panic!("missing entry {id}"));
        let text = fixtures::buffer_text(&fixtures::render_state_buffer(state, 60, 16, true));
        text.lines().nth(14).unwrap_or("").to_owned()
    };

    assert!(
        strip_for(&mut state, "level-kernel")
            .contains("? 4m permission · Bash: cargo xtask check --all"),
        "observed wait strip: {}",
        strip_for(&mut state, "level-kernel")
    );
    assert!(
        strip_for(&mut state, "tidy-valley")
            .contains("? ~11m via @explore-3 · age from its last activity"),
        "fallback wait strip: {}",
        strip_for(&mut state, "tidy-valley")
    );
    assert!(
        strip_for(&mut state, "witty-lens").contains("! failed 9m · API Error: 529 overloaded"),
        "failed strip: {}",
        strip_for(&mut state, "witty-lens")
    );
    assert!(
        strip_for(&mut state, "kind-cloud")
            .contains("⏸\u{FE0E} paused 6m · usage limit; resets 14:00"),
        "paused strip: {}",
        strip_for(&mut state, "kind-cloud")
    );
    assert!(
        strip_for(&mut state, "open-river")
            .contains("○ idle 2h · unloaded ❄\u{FE0E} · ⏎ wakes it in about a second"),
        "unloaded strip: {}",
        strip_for(&mut state, "open-river")
    );
    assert!(
        strip_for(&mut state, "coder").contains("⢿ working · #palette-seams · forge · coder"),
        "team seat live strip: {}",
        strip_for(&mut state, "coder")
    );
    assert!(
        strip_for(&mut state, "ux-palette-r4").contains("⢿ working · #main · branch main"),
        "solo live strip: {}",
        strip_for(&mut state, "ux-palette-r4")
    );
    assert!(
        strip_for(&mut state, "hardy-badge").contains("○ idle 2d · #account-facts · ↩ landed"),
        "landed worktree strip: {}",
        strip_for(&mut state, "hardy-badge")
    );
    assert!(
        strip_for(&mut state, "proc-sh").contains("process · #main · stuck"),
        "process strip: {}",
        strip_for(&mut state, "proc-sh")
    );
    assert!(
        strip_for(&mut state, "rowless:channel:compact-strand")
            .contains("#compact-strand · PR #2149 conflicts · CI failing"),
        "rowless strip: {}",
        strip_for(&mut state, "rowless:channel:compact-strand")
    );
}

#[test]
fn continue_outcome_details_shares_card_details_builder() {
    use rimz::store::snapshot::{SidebarWorktreeKind, WorktreeCi, WorktreePrState};

    let now = fixtures::fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_seams = PathBuf::from("/workspace/worktrees/palette-seams");
    let (mut scout_row, mut scout_agent) = inbox_agent_row(
        "scout",
        12,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            team: Some("forge".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_sub_mins(now, 3)),
            ..Default::default()
        },
    );
    scout_row.worktree_path = Some(wt_seams.display().to_string());
    scout_row.worktree_branch = Some("palette-seams".to_owned());
    scout_row.channel = Some("palette-seams".to_owned());
    scout_agent.team = Some("forge".to_owned());
    scout_agent.role = Some("scout".to_owned());
    scout_agent.worktree_path = Some(wt_seams.display().to_string());
    scout_agent.channel = Some("palette-seams".to_owned());

    let mut g_seams = inbox_group(
        "channel:palette-seams",
        "palette-seams",
        Some("palette-seams"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![scout_row],
    );
    g_seams.team = Some("forge".to_owned());
    g_seams.ci = Some(WorktreeCi::Pending);
    g_seams.pr_number = Some(2231);
    g_seams.pr_state = Some(WorktreePrState::Open);

    let mut worktree_channels = std::collections::BTreeMap::new();
    worktree_channels.insert(wt_seams, "palette-seams".to_owned());
    let snap = inbox_snapshot(
        root,
        worktree_channels,
        vec![scout_agent],
        vec![g_seams],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );
    state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(
        ContinueReport {
            team: "forge".to_owned(),
            lane: "palette-seams".to_owned(),
            opener_label: "@coder".to_owned(),
            seats: vec![ContinueSeatOutcome {
                team: "forge".to_owned(),
                role: "scout".to_owned(),
                lane: "palette-seams".to_owned(),
                seat: "forge.scout".to_owned(),
                kind: SeatOutcomeKind::StartedFresh {
                    reason: ContinueReason::from_fresh_receipt(),
                },
            }],
            stop: ContinueStopKind::Completed,
        },
    )));

    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("@scout · claude")
            && frame.contains("started fresh just now · background tab")
            && frame.contains("where   #palette-seams · branch")
            && frame.contains("pr      #2231 ⑃ open · CI ◌ running")
            && frame.contains("team    forge · scout")
            && frame.contains("model   Opus 5.5 · high")
            && frame.contains("active  just now")
            && frame.contains("started 3m ago"),
        "Continue outcome details must reuse the shared card details builder:\n{frame}"
    );
}

#[test]
fn tick_ages_marks_dirty_when_details_active_or_started_changes() {
    use rimz::store::snapshot::SidebarWorktreeKind;

    let now = fixtures::fixture_now();
    let root = PathBuf::from("/workspace/main");
    let (row, agent) = inbox_agent_row(
        "ux-palette-r4",
        1,
        "claude",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            registered_at: Some(inbox_sub_mins(now, 5)),
            ..Default::default()
        },
    );
    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![row],
    );
    let snap = inbox_snapshot(
        root,
        std::collections::BTreeMap::new(),
        vec![agent],
        vec![g_main],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root(&snap, snap.project_root.as_deref()),
        true,
        now,
    );

    let same_minute = now
        .checked_add(jiff::SignedDuration::from_secs(30))
        .expect("advance 30s");
    assert!(
        !state.tick_ages(same_minute),
        "within the same minute bucket active and started stay unchanged"
    );

    let next_minute = now
        .checked_add(jiff::SignedDuration::from_secs(60))
        .expect("advance 60s");
    assert!(
        state.tick_ages(next_minute),
        "crossing a minute bucket must mark dirty for details active/started even when row age_clock is None"
    );
}

#[test]
fn actions_verb_lists_and_order_per_row_kind_and_compact_gating() {
    use rimz::store::snapshot::{ProcessState, SidebarWorktreeKind};

    let now = Timestamp::from_second(1_796_824_800).expect("fixed timestamp");
    let root = PathBuf::from("/workspace/main");
    let wt_forge = PathBuf::from("/workspace/worktrees/palette-seams");
    let wt_compact = PathBuf::from("/workspace/worktrees/compact-strand");
    let wt_channels = std::collections::BTreeMap::from([
        (wt_forge.clone(), "palette-seams".to_owned()),
        (wt_compact.clone(), "compact-strand".to_owned()),
    ]);

    let (mut solo_row, mut solo_agent) = inbox_agent_row(
        "witty-lens",
        10,
        "claude",
        AgentStatus::Failed,
        false,
        inbox_sub_mins(now, 9),
        AgentCard {
            turn_error_label: Some("API Error: 529 overloaded".to_owned()),
            model: Some("claude-opus-5-5".to_owned()),
            effort: Some("high".to_owned()),
            usage: rimz::agents::AgentUsageSummary {
                context_pct: Some(17),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    solo_agent.worktree_path = Some(root.display().to_string());
    solo_agent.usage.context_pct = Some(17);
    solo_row.lane = Some(
        serde_json::from_value(serde_json::json!({
            "home": "trunk",
            "path": root.display().to_string(),
        }))
        .expect("trunk lane"),
    );

    let (mut nocompact_row, mut nocompact_agent) = inbox_agent_row(
        "warm-camp",
        11,
        "amp",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 20),
        AgentCard::default(),
    );
    nocompact_agent.agent_id = "launch_warm-camp".to_owned().into();
    nocompact_row.id = "launch_warm-camp".to_owned();
    nocompact_row.lane = solo_row.lane.clone();

    let (mut unloaded_row, mut unloaded_agent) = inbox_agent_row(
        "open-river",
        12,
        "claude",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 120),
        AgentCard {
            unloaded: true,
            ..Default::default()
        },
    );
    unloaded_agent.worktree_path = Some(root.display().to_string());
    unloaded_row.lane = solo_row.lane.clone();

    let proc_pane: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": pane(16),
        "session_name": "rimz-7552",
    }))
    .unwrap();
    let proc_row = SidebarRow {
        id: "proc-sh".to_owned(),
        name: "sh".to_owned(),
        pane: Some(proc_pane),
        worktree_path: Some(root.display().to_string()),
        checkout: Some(root.display().to_string()),
        worktree_branch: Some("main".to_owned()),
        channel: Some("main".to_owned()),
        lane: solo_row.lane.clone(),
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: inbox_sub_mins(now, 5),
        card: RowCard::Process(ProcessCard {
            state: ProcessState::Idle,
            command_detail: None,
            ..Default::default()
        }),
    };

    let forge_lane: rimz::ids::Lane = serde_json::from_value(serde_json::json!({
        "home": "worktree",
        "path": wt_forge.display().to_string(),
    }))
    .expect("forge lane");
    let (mut coder_row, mut coder_agent) = inbox_agent_row(
        "coder",
        13,
        "claude",
        AgentStatus::Running,
        false,
        inbox_sub_mins(now, 1),
        AgentCard {
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    coder_agent.team = Some("forge".to_owned());
    coder_agent.role = Some("coder".to_owned());
    coder_agent.worktree_path = Some(wt_forge.display().to_string());
    coder_agent.lane = Some(forge_lane.clone());
    coder_row.channel = Some("palette-seams".to_owned());
    coder_row.lane = Some(forge_lane);

    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![solo_row, nocompact_row, unloaded_row, proc_row],
    );
    let mut g_forge = inbox_group(
        "channel:palette-seams",
        "palette-seams",
        Some("palette-seams"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_row],
    );
    g_forge.place = Some(rimz::store::snapshot::SidebarPlace {
        path: wt_forge.clone(),
        foreign: false,
    });
    g_forge.team = Some("forge".to_owned());

    let mut g_rowless = inbox_group(
        "wt:compact-strand",
        "compact-strand",
        Some("compact-strand"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_rowless.place = Some(rimz::store::snapshot::SidebarPlace {
        path: wt_compact,
        foreign: false,
    });
    g_rowless.pr_number = Some(2149);
    g_rowless.pr_state = Some(rimz::store::snapshot::WorktreePrState::Open);

    let wt_empty_team = PathBuf::from("/workspace/worktrees/forge-empty");
    let mut g_rowless_team = inbox_group(
        "wt:forge-empty",
        "forge-empty",
        Some("forge-empty"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_rowless_team.place = Some(rimz::store::snapshot::SidebarPlace {
        path: wt_empty_team.clone(),
        foreign: false,
    });
    g_rowless_team.team = Some("forge".to_owned());
    g_rowless_team.pr_number = Some(2250);
    g_rowless_team.pr_state = Some(rimz::store::snapshot::WorktreePrState::Open);

    let mut wt_channels_all = wt_channels;
    wt_channels_all.insert(wt_empty_team, "forge-empty".to_owned());

    let snap = inbox_snapshot(
        root,
        wt_channels_all,
        vec![solo_agent, nocompact_agent, unloaded_agent, coder_agent],
        vec![g_main, g_forge, g_rowless, g_rowless_team],
        now,
    );

    let open_actions_for = |label: &str| {
        let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
        state.refresh_room_at(
            room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
            true,
            now,
        );
        let idx = state
            .entries()
            .iter()
            .position(|entry| entry.label == label || entry.id == label)
            .unwrap_or_else(|| panic!("missing entry {label}"));
        state.selected = idx;
        state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
        state
    };

    let solo = open_actions_for("@witty-lens");
    let solo_rows: Vec<(String, String)> = solo
        .card_actions()
        .expect("solo actions")
        .rows()
        .into_iter()
        .map(|row| (row.label, row.right))
        .collect();
    assert_eq!(
        solo_rows,
        vec![
            ("Go to pane".to_owned(), "#main".to_owned()),
            (
                "New agent here".to_owned(),
                "main · room checkout".to_owned()
            ),
            ("Show".to_owned(), "report in this terminal".to_owned()),
            ("Logs".to_owned(), "last 40 entries".to_owned()),
            ("Compact".to_owned(), "context 17%".to_owned()),
            ("Restart".to_owned(), "same session, same pane".to_owned()),
            ("Stop".to_owned(), "closes its pane".to_owned()),
        ],
        "solo card ACTIONS must omit Continue and list 7 verbs in exact order"
    );

    let nocompact = open_actions_for("@warm-camp");
    let nocompact_labels: Vec<String> = nocompact
        .card_actions()
        .expect("nocompact actions")
        .rows()
        .into_iter()
        .map(|row| row.label)
        .collect();
    assert_eq!(
        nocompact_labels,
        vec![
            "Go to pane",
            "New agent here",
            "Show",
            "Logs",
            "Restart",
            "Stop",
        ],
        "non-compactable provider must omit Compact"
    );

    let unloaded = open_actions_for("@open-river");
    let unloaded_rows: Vec<(String, String)> = unloaded
        .card_actions()
        .expect("unloaded actions")
        .rows()
        .into_iter()
        .map(|row| (row.label, row.right))
        .collect();
    assert_eq!(
        unloaded_rows[4],
        ("Compact".to_owned(), String::new()),
        "Compact without published context_pct must have empty right label"
    );
    assert_eq!(unloaded_rows.len(), 7);

    let mut seat = open_actions_for("@coder");
    assert!(seat.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
            "reviewer".to_owned(),
        ]))
    ));
    let seat_labels: Vec<String> = seat
        .card_actions()
        .expect("team seat actions")
        .rows()
        .into_iter()
        .map(|row| row.label)
        .collect();
    assert_eq!(
        seat_labels,
        vec![
            "Go to pane",
            "New agent here",
            "Continue forge#palette-seams",
            "Show",
            "Logs",
            "Compact",
            "Restart",
            "Stop",
        ],
        "team seat ACTIONS must include Continue in position 2"
    );

    let mut proc_state = open_actions_for("sh");
    let proc_rows: Vec<(String, String)> = proc_state
        .card_actions()
        .expect("process actions")
        .rows()
        .into_iter()
        .map(|row| (row.label, row.right))
        .collect();
    assert_eq!(
        proc_rows,
        vec![
            ("Go to pane".to_owned(), "tmux:%16".to_owned()),
            (
                "New agent here".to_owned(),
                "main · room checkout".to_owned()
            ),
        ],
        "process card ACTIONS must list Go to pane (pane id) and New agent here only"
    );
    let proc_frame_s = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut proc_state,
        60,
        16,
        true,
    ));
    assert!(
        proc_frame_s.contains("ACTIONS for sh · process")
            && proc_frame_s.contains("sh › actions")
            && proc_frame_s.contains("process · #main · idle"),
        "process ACTIONS frame must show header, breadcrumb, and strip:\n{proc_frame_s}"
    );

    let mut rowless_list = PaletteState::new(Mode::Cards, None, "rimz-7552");
    rowless_list.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    let rowless_idx = rowless_list
        .entries()
        .iter()
        .position(|entry| entry.rowless_group.as_deref() == Some("wt:compact-strand"))
        .expect("rowless compact-strand entry");
    rowless_list.selected = rowless_idx;
    let rowless_footer = footer_row(&mut rowless_list, 100, 30);
    assert!(
        rowless_footer.contains("⇥ actions"),
        "rowless group row must advertise ⇥ actions in footer: {rowless_footer:?}"
    );
    rowless_list.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    let rowless_rows: Vec<String> = rowless_list
        .card_actions()
        .expect("Tab on rowless group must open ACTIONS")
        .rows()
        .into_iter()
        .map(|row| row.label)
        .collect();
    assert_eq!(rowless_rows, vec!["New agent here"]);
    let rowless_frame = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut rowless_list,
        60,
        16,
        true,
    ));
    assert!(
        rowless_frame.contains("#compact-strand › actions")
            && rowless_frame.contains("ACTIONS for #compact-strand"),
        "rowless ACTIONS must name #group:\n{rowless_frame}"
    );
    rowless_list.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    assert!(rowless_list.card_actions().is_none());
    assert_eq!(rowless_list.selected, rowless_idx);

    let mut rowless_team = PaletteState::new(Mode::Cards, None, "rimz-7552");
    rowless_team.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    let team_idx = rowless_team
        .entries()
        .iter()
        .position(|entry| entry.rowless_group.as_deref() == Some("wt:forge-empty"))
        .expect("rowless forge-empty entry");
    rowless_team.selected = team_idx;
    rowless_team.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert_eq!(rowless_team.pending_team_seat_load(), Some("forge"));
    assert!(rowless_team.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
        ]))
    ));
    let rt_rows: Vec<(String, String)> = rowless_team
        .card_actions()
        .expect("rowless team actions")
        .rows()
        .into_iter()
        .map(|row| (row.label, row.right))
        .collect();
    assert_eq!(
        rt_rows,
        vec![
            (
                "New agent here".to_owned(),
                "forge-empty · worktree".to_owned()
            ),
            (
                "Continue forge#forge-empty".to_owned(),
                "0 of 2 seats live".to_owned(),
            ),
        ]
    );
    rowless_team.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let KeyOutcome::ResumeLaunch(pending) =
        rowless_team.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("Continue on rowless team group must dispatch ResumeLaunch");
    };
    let steps = pending.continue_steps().expect("continue steps");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].seat, "forge.coder");
    assert_eq!(steps[1].seat, "forge.scout");
}

#[test]
fn actions_verbs_exact_argv_effects_hints_and_stop_resumable_warning() {
    use rimz::store::snapshot::SidebarWorktreeKind;

    let now = Timestamp::from_second(1_796_824_800).expect("fixed timestamp");
    let root = PathBuf::from("/workspace/main");
    let trunk_lane: rimz::ids::Lane = serde_json::from_value(serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
    }))
    .expect("trunk lane");

    let (mut witty_row, mut witty_agent) = inbox_agent_row(
        "witty-lens",
        10,
        "claude",
        AgentStatus::Failed,
        false,
        inbox_sub_mins(now, 9),
        AgentCard {
            turn_error_label: Some("API Error: 529 overloaded".to_owned()),
            model: Some("claude-opus-5-5".to_owned()),
            effort: Some("high".to_owned()),
            usage: rimz::agents::AgentUsageSummary {
                context_pct: Some(17),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    witty_agent.worktree_path = Some(root.display().to_string());
    witty_agent.usage.context_pct = Some(17);
    witty_row.lane = Some(trunk_lane.clone());

    let (mut warm_row, mut warm_agent) = inbox_agent_row(
        "warm-camp",
        11,
        "amp",
        AgentStatus::Idle,
        false,
        inbox_sub_mins(now, 20),
        AgentCard::default(),
    );
    warm_agent.agent_id = "launch_warm-camp".to_owned().into();
    warm_agent.worktree_path = Some(root.display().to_string());
    warm_row.id = "launch_warm-camp".to_owned();
    warm_row.lane = Some(trunk_lane);

    let g_main = inbox_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![witty_row, warm_row],
    );
    let snap = inbox_snapshot(
        root,
        std::collections::BTreeMap::new(),
        vec![witty_agent, warm_agent],
        vec![g_main],
        now,
    );

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    let target = state
        .card_by_id("witty-lens")
        .expect("witty-lens")
        .target
        .clone();
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);

    let expected: Vec<(usize, Vec<String>, Effect, &str)> = vec![
        (
            0,
            vec!["pane".into(), "focus".into(), target.clone()],
            Effect::Act,
            "⏎ go to pane",
        ),
        (
            2,
            vec!["agents".into(), "show".into(), target.clone()],
            Effect::Show,
            "⏎ print it",
        ),
        (
            3,
            vec![
                "agents".into(),
                "logs".into(),
                target.clone(),
                "-n".into(),
                "40".into(),
            ],
            Effect::Show,
            "⏎ print it",
        ),
        (
            4,
            vec!["agents".into(), "compact".into(), target.clone()],
            Effect::Act,
            "⏎ compact",
        ),
        (
            5,
            vec!["agents".into(), "restart".into(), target.clone()],
            Effect::Act,
            "⏎ restart",
        ),
        (
            6,
            vec!["agents".into(), "stop".into(), target],
            Effect::Act,
            "⏎ stop",
        ),
    ];

    for (row_idx, args, effect, hint) in expected {
        let mut copy = state.clone();
        for _ in 0..row_idx {
            copy.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
        }
        let action = copy
            .selected_action()
            .unwrap_or_else(|| panic!("row {row_idx} must yield a runnable Action"));
        assert_eq!(action.args, args, "row {row_idx} argv");
        assert_eq!(action.effect, effect, "row {row_idx} effect");
        assert_eq!(
            copy.footer_display().text,
            format!("$ {}", action.command_line()),
            "row {row_idx} footer command"
        );
        let footer = footer_row(&mut copy, 100, 30);
        assert!(
            footer.contains(hint),
            "row {row_idx} footer must show {hint:?}: {footer:?}"
        );
        assert_eq!(
            copy.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
            KeyOutcome::Activate,
            "row {row_idx} Enter must activate"
        );
    }

    let mut restart_state = state.clone();
    for _ in 0..5 {
        restart_state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    }
    let restart_l = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut restart_state,
        100,
        30,
        true,
    ));
    assert!(
        restart_l.contains("Replaces @witty-lens's process in its")
            && restart_l.contains("! failed 9m ago")
            && restart_l.contains("API Error: 529 overloaded"),
        "Restart details must show description and card status:\n{restart_l}"
    );
    let restart_s = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut restart_state,
        60,
        16,
        true,
    ));
    assert!(
        restart_s.contains("! failed 9m · same session, same pane"),
        "Restart 60-col strip must show compact status and right label:\n{restart_s}"
    );

    let mut stop_resumable = state;
    for _ in 0..6 {
        stop_resumable.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    }
    let stop_l = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut stop_resumable,
        100,
        30,
        true,
    ));
    assert!(
        stop_l.contains("Its session stays") && stop_l.contains("CLOSED"),
        "resumable Stop details must mention CLOSED:\n{stop_l}"
    );
    assert!(
        !stop_l.contains("no saved conversation"),
        "resumable Stop must not warn about missing conversation:\n{stop_l}"
    );

    let mut non_resumable = PaletteState::new(Mode::Cards, None, "rimz-7552");
    non_resumable.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    let warm_idx = non_resumable
        .entries()
        .iter()
        .position(|entry| entry.label == "@warm-camp")
        .expect("warm-camp");
    non_resumable.selected = warm_idx;
    non_resumable.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    for _ in 0..5 {
        non_resumable.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    }
    let config = ThemeConfig::default();
    let palette = rimz::theme::Palette::resolve(&config, config.effective_theme_mode().depth(true));
    let warn = crate::cli::render::tui_color(palette.warn());

    let nr_buf_l = fixtures::render_state_buffer(&mut non_resumable, 100, 30, false);
    let nr_text_l = fixtures::buffer_text(&nr_buf_l);
    assert!(
        nr_text_l.contains("⚠ no saved conversation") && nr_text_l.contains("reopened"),
        "non-resumable Stop details must show warning:\n{nr_text_l}"
    );

    let nr_buf_s = fixtures::render_state_buffer(&mut non_resumable, 60, 16, false);
    let strip_row: String = (0..nr_buf_s.area.width)
        .map(|x| nr_buf_s[(x, 14)].symbol())
        .collect();
    assert!(
        strip_row.contains("⚠ no saved conversation: it cannot be reopened"),
        "non-resumable Stop 60-col strip must show warn sentence: {strip_row:?}"
    );
    let warn_col = strip_row.find('⚠').expect("warn glyph");
    let warn_x = strip_row[..warn_col].chars().count() as u16;
    assert_eq!(
        nr_buf_s[(warn_x, 14)].fg,
        warn,
        "strip warning must use theme.warn()"
    );
}

#[test]
fn actions_act_failure_strips_error_prefix_and_stays_open() {
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh(cards(), true);
    state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    for _ in 0..5 {
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    }
    assert_eq!(
        state.selected_action().map(|a| a.args[1].clone()),
        Some("restart".to_owned())
    );
    state.activate(|_| {
        ChildOutcome::Failure("error: restart refused: provider exited\nextra detail".to_owned())
    });
    assert!(!state.closed, "act failure must keep palette open");
    assert!(
        state.card_actions().is_some(),
        "act failure inside ACTIONS must stay in ACTIONS"
    );
    assert_eq!(
        state.active_notice(),
        Some(Notice {
            tone: NoticeTone::Alarm,
            text: "restart refused: provider exited".to_owned(),
        })
    );
}

#[test]
fn commands_for_rows_share_actions_builder_and_dispatch_continue_runner() {
    let mut card = actions_test_card(
        "c2",
        2,
        "@coder",
        "palette-seams",
        CardPlace::Worktree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
        },
        Some(CardCohort {
            team: "forge".to_owned(),
            lane: Some("palette-seams".to_owned()),
            live_roles: vec!["coder".to_owned()],
            live_ordinals: vec![0],
            live_count: 1,
        }),
    );
    card.compact = true;

    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), "rimz-7552");
    state.refresh(vec![card.clone()], true);
    assert_eq!(
        state.pending_team_seat_load(),
        Some("forge"),
        "> Commands targeting a team seat must request team seat load"
    );
    assert!(state.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
            "reviewer".to_owned(),
        ]))
    ));

    let for_entries: Vec<Entry> = state
        .entries()
        .into_iter()
        .filter(|entry| entry.group == Some(CommandGroup::Target))
        .collect();
    let for_labels: Vec<String> = for_entries.iter().map(|e| e.label.clone()).collect();
    assert_eq!(
        for_labels,
        vec![
            "pane focus",
            "agents forge.scout --continue -w palette-seams --bg",
            "agents show",
            "agents logs -n 40",
            "agents compact",
            "agents restart",
            "agents stop",
            "pane capture",
        ],
        "> FOR rows must mirror the shared ACTIONS verb order and include Continue"
    );

    let mut actions_state = PaletteState::new(Mode::Cards, Some(pane(2)), "rimz-7552");
    actions_state.refresh(vec![card.clone()], true);
    actions_state.handle_key(KeyCode::Tab, KeyModifiers::NONE, 10);
    assert!(actions_state.apply_team_seat_load(
        "forge",
        TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(vec![
            "coder".to_owned(),
            "scout".to_owned(),
            "reviewer".to_owned(),
        ]))
    ));

    let mut action_argvs = Vec::new();
    let row_count = actions_state.card_actions().expect("actions").row_count();
    for idx in 0..row_count {
        let mut probe = actions_state.clone();
        for _ in 0..idx {
            probe.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
        }
        if let Some(action) = probe.selected_action() {
            action_argvs.push((action.args, action.effect));
        }
    }
    let for_non_continue_argvs: Vec<(Vec<String>, Effect)> = for_entries
        .iter()
        .filter(|entry| entry.label != "pane capture" && !entry.label.contains("--continue"))
        .map(|entry| {
            let action = entry.action.as_ref().expect("FOR action");
            (action.args.clone(), action.effect)
        })
        .collect();
    assert_eq!(
        for_non_continue_argvs, action_argvs,
        "> FOR rows and ACTIONS must produce identical argv and Effect from one builder"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let footer = state.footer_display();
    assert_eq!(
        footer.text,
        "$ rimz agents forge.scout --continue -w palette-seams --bg"
    );
    assert_eq!(footer.muted_suffix.as_deref(), Some("+1 more"));
    assert!(footer.enabled);

    let frame = fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        frame.contains("agents forge.scout --continue -w palette-seams --bg")
            && frame.contains("+1 more"),
        "> FOR Continue row must display first closed seat command and +1 more:\n{frame}"
    );

    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("Enter on > FOR Continue row must dispatch per-seat ResumeLaunch");
    };
    let steps = pending.continue_steps().expect("continue steps");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].seat, "forge.scout");
    assert_eq!(steps[1].seat, "forge.reviewer");

    let mut no_compact = card;
    no_compact.compact = false;
    no_compact.cohort = None;
    let mut solo_cmd = PaletteState::new(Mode::Commands, Some(pane(2)), "rimz-7552");
    solo_cmd.refresh(vec![no_compact], true);
    let solo_for: Vec<String> = solo_cmd
        .entries()
        .into_iter()
        .filter(|entry| entry.group == Some(CommandGroup::Target))
        .map(|entry| entry.label)
        .collect();
    assert_eq!(
        solo_for,
        vec![
            "pane focus",
            "agents show",
            "agents logs -n 40",
            "agents restart",
            "agents stop",
            "pane capture",
        ],
        "solo non-compactable target must omit Continue and Compact from > FOR rows"
    );
}

fn closed_test_now() -> Timestamp {
    "2026-12-09T14:00:00Z".parse().unwrap()
}

fn closed_test_live_card(
    id: &str,
    pane_num: u32,
    label: &str,
    kind: &str,
    status: &str,
    description: &str,
) -> Candidate {
    Candidate {
        id: id.to_owned(),
        pane: Some(pane(pane_num)),
        target: label.to_owned(),
        agent: true,
        compact: true,
        label: label.to_owned(),
        name: String::new(),
        role: None,
        kind: kind.to_owned(),
        status: status.to_owned(),
        description: description.to_owned(),
        row_description: description.to_owned(),
        worktree: "main".to_owned(),
        branch: "main".to_owned(),
        pr: None,
        group_key: "root".to_owned(),
        checkout: None,
        place: CardPlace::Unknown,
        cohort: None,
        team: None,
        status_head: status_head_from_str(true, status),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(pane_num as usize),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        unloaded: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: true,
    }
}

fn make_closed_row(
    session: &str,
    handle: &str,
    kind: &str,
    description: Option<&str>,
    worktree: Option<&str>,
    branch: Option<&str>,
    team_role: Option<(&str, &str)>,
    parent: Option<&str>,
    closed: rimz::address::closed::ClosedClock,
    reopen: rimz::address::closed::Reopen,
    blocked: Option<rimz::address::closed::ClosedBlock>,
    session_backed: bool,
) -> ClosedRow {
    ClosedRow::new(
        rimz::address::closed::ClosedAgent {
            session: rimz::ids::AgentSessionId::from(session),
            kind: rimz::ids::AgentKind::new_unchecked(kind),
            handle: handle.to_owned(),
            profile: None,
            description: description.map(ToOwned::to_owned),
            worktree: worktree.map(ToOwned::to_owned),
            worktree_path: worktree.map(|wt| format!("/repo-worktrees/{wt}")),
            branch: branch.map(ToOwned::to_owned),
            team: team_role.map(|(team, _)| team.to_owned()),
            role: team_role.map(|(_, role)| role.to_owned()),
            parent: parent.map(ToOwned::to_owned),
            closed,
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            reopen,
            blocked,
        },
        session_backed,
    )
}

#[test]
fn closed_section_sits_last_caps_at_ten_and_omits_when_empty() {
    use rimz::address::closed::{ClosedClock, Reopen};

    let now = closed_test_now();
    let mut live_card =
        closed_test_live_card("live-1", 1, "@coder", "codex", "running", "build inbox");
    live_card.worktree = "main".to_owned();
    live_card.group_key = "root".to_owned();
    let mut inactive_card =
        closed_test_live_card("live-2", 2, "@hardy-badge", "codex", "idle", "ralph usable");
    inactive_card.worktree = "account-facts".to_owned();
    inactive_card.group_key = "account-facts".to_owned();
    let mut roster = RoomRoster::from_cards(vec![live_card, inactive_card]);
    roster.groups[1].inactive = true;

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(roster, true, now);

    let closed_12: Vec<ClosedRow> = (0..12)
        .map(|idx| {
            let session = format!("closed-sess-{idx:02}");
            let handle = format!("@closed-{idx:02}");
            make_closed_row(
                &session,
                &handle,
                "codex",
                Some(&format!("task {idx}")),
                Some("main-wt"),
                Some("feat/closed"),
                None,
                None,
                ClosedClock::Ended(now - Duration::from_secs(3600 * (idx as u64 + 1))),
                Reopen::Session {
                    reference: format!("@{session}"),
                },
                None,
                true,
            )
        })
        .collect();

    assert!(state.set_closed_state(ClosedState::Ready(closed_12.clone())));
    let entries = state.entries();
    assert_eq!(entries.len(), 2 + CLOSED_EMPTY_QUERY_CAP);
    assert_eq!(entries[2].id, "closed:closed-sess-00");
    assert_eq!(entries[11].id, "closed:closed-sess-09");

    let capped_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let inactive_pos = capped_frame.find("INACTIVE").expect("INACTIVE header");
    let closed_pos = capped_frame.find("CLOSED").expect("CLOSED header");
    assert!(
        closed_pos > inactive_pos,
        "CLOSED must sit after INACTIVE:\n{capped_frame}"
    );
    assert!(
        capped_frame.contains("10 of 12"),
        "capped CLOSED header must show `10 of 12`:\n{capped_frame}"
    );

    assert!(state.set_closed_state(ClosedState::Ready(closed_12[..4].to_vec())));
    let four_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        four_frame.contains("CLOSED") && !four_frame.contains("10 of"),
        "uncapped CLOSED header must show plain count:\n{four_frame}"
    );

    assert!(state.set_closed_state(ClosedState::Ready(Vec::new())));
    let empty_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        !empty_frame.contains("CLOSED"),
        "empty CLOSED roster must omit header:\n{empty_frame}"
    );
}

#[test]
fn closed_search_matches_all_rows_and_fields_and_hash_scope_excludes_closed() {
    use rimz::address::closed::{ClosedClock, Reopen};

    let now = closed_test_now();
    let mut live_forge = closed_test_live_card(
        "live-forge",
        1,
        "@coder",
        "claude",
        "running",
        "palette seams",
    );
    live_forge.worktree = "palette-seams".to_owned();
    live_forge.group_key = "palette-seams".to_owned();
    live_forge.team = Some("forge".to_owned());
    live_forge.role = Some("coder".to_owned());

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(RoomRoster::from_cards(vec![live_forge]), true, now);

    let mut closed_rows: Vec<ClosedRow> = (0..11)
        .map(|idx| {
            let session = format!("filler-{idx:02}");
            make_closed_row(
                &session,
                &format!("@filler-{idx:02}"),
                "codex",
                Some("filler work"),
                Some("other-wt"),
                Some("other-branch"),
                None,
                None,
                ClosedClock::Ended(now - Duration::from_secs(600 * (idx as u64 + 1))),
                Reopen::Session {
                    reference: format!("@{session}"),
                },
                None,
                true,
            )
        })
        .collect();
    closed_rows.push(make_closed_row(
        "tail-seat",
        "@reviewer",
        "claude",
        Some("audit sidebar consumer layout"),
        Some("palette-seams"),
        Some("feat/seams-branch"),
        Some(("forge", "reviewer")),
        None,
        ClosedClock::Ended(now - Duration::from_secs(7200)),
        Reopen::Session {
            reference: "@tail-seat".to_owned(),
        },
        None,
        true,
    ));
    state.set_closed_state(ClosedState::Ready(closed_rows));

    for query in [
        "reviewer",
        "claude",
        "palette-seams",
        "seams-branch",
        "forge",
        "sidebar consumer",
    ] {
        state.set_query(query.to_owned());
        let ids: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
        assert!(
            ids.iter().any(|id| id == "closed:tail-seat"),
            "query `{query}` must search beyond the 10-row empty-query cap, got {ids:?}"
        );
    }

    state.set_query("ascl".to_owned());
    assert!(
        !state
            .entries()
            .iter()
            .any(|entry| entry.id == "closed:tail-seat"),
        "description field must be prose (reject scattered subsequence)"
    );

    state.set_query("forge".to_owned());
    let mixed_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    let live_pos = mixed_frame.find("@coder").expect("live match");
    let closed_hdr = mixed_frame.find("CLOSED").expect("CLOSED header");
    let closed_row = mixed_frame.find("@reviewer").expect("closed match");
    assert!(
        live_pos < closed_hdr && closed_hdr < closed_row,
        "typed search must keep live matches flat before one CLOSED header:\n{mixed_frame}"
    );
    assert!(
        mixed_frame.contains("forge · reviewer"),
        "winning team field must replace closed description:\n{mixed_frame}"
    );

    state.set_query("#palette-seams".to_owned());
    let scoped_ids: Vec<String> = state.entries().into_iter().map(|e| e.id).collect();
    assert!(
        scoped_ids.iter().all(|id| !id.starts_with("closed:")),
        "# worktree scope must exclude CLOSED rows: {scoped_ids:?}"
    );
}

#[test]
fn closed_loading_failed_empty_roster_and_no_match_loading_states() {
    use rimz::address::closed::{ClosedClock, Reopen};

    let now = closed_test_now();
    let live = closed_test_live_card("live-1", 1, "@coder", "codex", "idle", "working");
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(RoomRoster::from_cards(vec![live]), true, now);

    assert!(state.set_closed_state(ClosedState::Loading));
    let loading_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        loading_frame.contains("CLOSED") && loading_frame.contains("reading closed agents…"),
        "Loading state must render CLOSED + loading line:\n{loading_frame}"
    );

    state.set_query("zzq".to_owned());
    assert_eq!(
        state.list_message().map(|m| m.text),
        Some("no matching card; still reading closed agents…".to_owned())
    );

    state.set_query(String::new());
    assert!(state.set_closed_state(ClosedState::Failed("audit read failed".to_owned())));
    let failed_buf = fixtures::render_state_buffer(&mut state, 60, 16, true);
    let failed_frame = fixtures::buffer_text(&failed_buf);
    assert!(
        failed_frame.contains("CLOSED")
            && failed_frame.contains("✗ closed agents unavailable: audit read failed"),
        "Failed state must render visible alarm error:\n{failed_frame}"
    );

    let mut empty_live = PaletteState::new(Mode::Cards, None, "rimz-7552");
    empty_live.refresh_room_at(RoomRoster::default(), true, now);
    assert!(empty_live.is_direct_esc_close());

    let closed_only = vec![make_closed_row(
        "solo-1",
        "@round-brook",
        "codex",
        Some("ralph coverage"),
        None,
        Some("main"),
        None,
        None,
        ClosedClock::Ended(now - Duration::from_secs(3 * 3600)),
        Reopen::Session {
            reference: "@solo-1".to_owned(),
        },
        None,
        true,
    )];
    assert!(empty_live.set_closed_state(ClosedState::Ready(closed_only)));
    assert!(
        !empty_live.is_direct_esc_close(),
        "empty-roster direct Esc shortcut must not hide selectable CLOSED rows"
    );
    assert!(empty_live.list_message().is_none());
    let empty_live_frame = fixtures::buffer_text(&fixtures::render_state_buffer(
        &mut empty_live,
        60,
        16,
        true,
    ));
    assert!(
        empty_live_frame.contains("no cards yet")
            && empty_live_frame.contains("CLOSED")
            && empty_live_frame.contains("@round-brook"),
        "0 live + closed rows must show `no cards yet` above CLOSED:\n{empty_live_frame}"
    );
}

#[test]
fn closed_loader_transitions_loading_ready_failed_and_disconnect() {
    use rimz::address::closed::{ClosedClock, Reopen};

    let now = closed_test_now();
    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(RoomRoster::default(), true, now);

    let mut loader = ClosedLoader::new();
    assert!(!loader.is_pending());
    assert_eq!(*state.closed_state(), ClosedState::NotLoaded);

    let expected_row = make_closed_row(
        "sess-ok",
        "@round-brook",
        "codex",
        Some("ralph coverage"),
        None,
        Some("main"),
        None,
        None,
        ClosedClock::Ended(now - Duration::from_secs(3600)),
        Reopen::Session {
            reference: "@sess-ok".to_owned(),
        },
        None,
        true,
    );
    let row_for_worker = expected_row.clone();
    assert!(loader.start_with(&mut state, move || Ok(vec![row_for_worker])));
    assert_eq!(*state.closed_state(), ClosedState::Loading);
    assert!(loader.is_pending());

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while loader.is_pending() && std::time::Instant::now() < deadline {
        if loader.poll(&mut state) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!loader.is_pending());
    assert_eq!(
        *state.closed_state(),
        ClosedState::Ready(vec![expected_row])
    );

    let mut err_loader = ClosedLoader::new();
    assert!(err_loader.start_with(&mut state, || Err("corrupt log".to_owned())));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while err_loader.is_pending() && std::time::Instant::now() < deadline {
        if err_loader.poll(&mut state) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        *state.closed_state(),
        ClosedState::Failed("corrupt log".to_owned())
    );

    let (tx, rx) = mpsc::sync_channel(1);
    drop(tx);
    let mut drop_loader = ClosedLoader::Pending { rx };
    assert!(drop_loader.poll(&mut state));
    assert!(matches!(state.closed_state(), ClosedState::Failed(_)));
}

#[test]
fn closed_rows_render_tones_child_prefix_ages_muted_states_and_details() {
    use rimz::address::closed::{ClosedBlock, ClosedClock, Reopen};

    let now = closed_test_now();
    let rows = vec![
        make_closed_row(
            "3f9c2d1e-5b7a-4e8c-9a1d-2c6b8e4f7a90",
            "@round-brook",
            "codex",
            Some("ralph coverage"),
            None,
            Some("main"),
            None,
            None,
            ClosedClock::Ended(now - Duration::from_secs(3 * 3600)),
            Reopen::Session {
                reference: "@3f9c2d1e-5b7a-4e8c-9a1d-2c6b8e4f7a90".to_owned(),
            },
            None,
            true,
        ),
        make_closed_row(
            "0e2f1a8b-4c1f-9d2e-6a8f1c2b3d4e",
            "@explore-1",
            "claude",
            Some("map sidebar consumers"),
            Some("palette-seams"),
            Some("palette-seams"),
            None,
            Some("@level-kernel"),
            ClosedClock::Activity(now - Duration::from_secs(40 * 60)),
            Reopen::Session {
                reference: "@0e2f1a8b-4c1f-9d2e-6a8f1c2b3d4e".to_owned(),
            },
            None,
            true,
        ),
        make_closed_row(
            "gone-sess-1",
            "@bold-sprout",
            "codex",
            Some("emit flake repro"),
            Some("emit-flake"),
            Some("emit-flake"),
            None,
            None,
            ClosedClock::Ended(now - Duration::from_secs(5 * 3600)),
            Reopen::Session {
                reference: "@gone-sess-1".to_owned(),
            },
            Some(ClosedBlock::WorktreeGone),
            true,
        ),
        make_closed_row(
            "unbacked-sess-1",
            "@dry-moss",
            "claude",
            Some("empty transcript"),
            Some("palette-seams"),
            Some("palette-seams"),
            Some(("forge", "scout")),
            None,
            ClosedClock::Ended(now - Duration::from_secs(2 * 3600)),
            Reopen::TeamSeat {
                team: "forge".to_owned(),
                role: "scout".to_owned(),
                worktree: "palette-seams".to_owned(),
            },
            None,
            false,
        ),
    ];

    let mut state = PaletteState::new(Mode::Cards, None, "rimz-7552");
    state.refresh_room_at(RoomRoster::default(), true, now);
    state.set_closed_state(ClosedState::Ready(rows));

    let buf_l = fixtures::render_state_buffer(&mut state, 100, 30, false);
    let frame_l = fixtures::buffer_text(&buf_l);
    assert!(
        frame_l.contains("↳ explore-1") && frame_l.contains("~40m"),
        "child closed row must show `↳ name` and `~` on activity clock:\n{frame_l}"
    );
    assert!(
        frame_l.contains("3f9c2d1e…"),
        "closed details must show 8-char session prefix:\n{frame_l}"
    );
    assert!(
        frame_l.contains("– closed 3h ago"),
        "closed details must show closed age:\n{frame_l}"
    );

    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, false);
    let child_y = (0..buf_l.area.height)
        .find(|&y| {
            let line: String = (0..58).map(|x| buf_l[(x, y)].symbol()).collect();
            line.contains("↳ explore-1")
        })
        .expect("explore-1 row");
    let child_kind_x = (0..58)
        .find(|&x| {
            let slice: String = (x..(x + 6).min(58))
                .map(|cx| buf_l[(cx, child_y)].symbol())
                .collect();
            slice == "claude"
        })
        .expect("claude column on unmuted child row");
    assert_eq!(
        buf_l[(child_kind_x, child_y)].style().fg,
        theme.brand("claude", false).fg,
        "unmuted closed row must render kind cell in brand tone"
    );
    let gone_y = (0..buf_l.area.height)
        .find(|&y| {
            let line: String = (0..58).map(|x| buf_l[(x, y)].symbol()).collect();
            line.contains("@bold-sprout")
        })
        .expect("bold-sprout row");
    let kind_x = (0..58)
        .find(|&x| {
            let slice: String = (x..(x + 5).min(58))
                .map(|cx| buf_l[(cx, gone_y)].symbol())
                .collect();
            slice == "codex"
        })
        .expect("codex column on muted row");
    assert_eq!(
        buf_l[(kind_x, gone_y)].style().fg,
        theme.muted().fg,
        "muted closed row must render kind cell in muted tone, not brand"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let child_strip =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        child_strip.contains("↳ under @level-kernel · reopens in its parent's zone"),
        "closed child 60-col strip:\n{child_strip}"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let gone_footer = state.footer_display();
    assert!(
        !gone_footer.enabled,
        "worktree-gone footer command must be muted"
    );
    let gone_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 60, 16, true));
    assert!(
        gone_frame.contains("worktree gone")
            && gone_frame.contains("its worktree emit-flake is gone"),
        "worktree-gone strip and footer hint:\n{gone_frame}"
    );

    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    let unbacked_footer = state.footer_display();
    assert!(
        !unbacked_footer.enabled,
        "unbacked footer command must be muted"
    );
    let unbacked_frame =
        fixtures::buffer_text(&fixtures::render_state_buffer(&mut state, 100, 30, true));
    assert!(
        unbacked_frame.contains("no resumable session")
            && !unbacked_frame.contains("agents resume @"),
        "TeamSeat muted row must show no resumable session and never advise agents resume @:\n{unbacked_frame}"
    );
}
