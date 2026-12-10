//! Published candidates, fuzzy ranking, and the palette's selection state.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use rimz::address::{
    AddressContext, ChannelOrigin, addressable_agents, agent_handle, resolve_many,
};
use rimz::agents::{AgentState, CompactRequest, find_definition, single_line_description};
use rimz::ids::PaneId;
use rimz::store::snapshot::{
    ProcessState, SidebarRow, SidebarSnapshot, SidebarSubAgent, SidebarWorktreeGroup,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::Mode;
use super::launch::{
    LaunchDataState, LaunchFlow, LaunchSetup, Place, PlaceOption, Profile, Step, launch_args,
    places,
};
#[cfg(test)]
pub(super) use super::score::fuzzy_score;
use super::score::{
    CardField, ProfileField, WhereField, WorktreeField, fuzzy_match, score_card, score_profile,
    score_where, score_worktree,
};

#[derive(Clone, Debug)]
pub(super) struct Candidate {
    pub(super) id: String,
    pub(super) pane: Option<PaneId>,
    pub(super) target: String,
    pub(super) agent: bool,
    pub(super) compact: bool,
    pub(super) label: String,
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) status: String,
    pub(super) description: String,
    pub(super) worktree: String,
    pub(super) branch: String,
    pub(super) pr: Option<u64>,
    pub(super) group_key: String,
    pub(super) root_lane: bool,
    /// The checkout the card's agent runs in, which a launch from its pane starts beside.
    pub(super) checkout: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Act,
    Show,
    Launch,
}

#[derive(Clone, Debug)]
pub(super) struct Action {
    pub(super) args: Vec<String>,
    pub(super) effect: Effect,
}

impl Action {
    pub(super) fn command_line(&self) -> String {
        let mut line = "rimz".to_owned();
        for word in &self.args {
            line.push(' ');
            line.push_str(&shell_word(word));
        }
        line
    }

    /// Splits the footer command into `("$ <prefix> --prompt ", value)` when its last two args
    /// are `["--prompt", value]`, so the footer can shorten any prompt quoting form from argv
    /// rather than matching a single-quoted string.
    pub(super) fn split_trailing_prompt(&self) -> Option<(String, String)> {
        let [prefix @ .., flag, value] = self.args.as_slice() else {
            return None;
        };
        if flag != "--prompt" {
            return None;
        }
        let mut head = String::from("$ rimz");
        for word in prefix {
            head.push(' ');
            head.push_str(&shell_word(word));
        }
        head.push_str(" --prompt ");
        Some((head, value.clone()))
    }
}

pub(super) struct FooterCommand {
    pub(super) text: String,
    pub(super) prompt: Option<(String, String)>,
    pub(super) enabled: bool,
}

/// Addresses and pane ids stay as a user types them; only words a shell would read differently
/// take quotes.
pub(super) fn shell_word(word: &str) -> Cow<'_, str> {
    let plain = !word.starts_with('#')
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"@#%:_-./".contains(&byte));
    if plain {
        return Cow::Borrowed(word);
    }
    shlex::try_quote(word).unwrap_or(Cow::Borrowed(word))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CommandGroup {
    Target,
    Room,
    Sidebar,
    EveryLiveRoom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MatchField {
    Card(CardField),
    Profile(ProfileField),
    Worktree(WorktreeField),
    Where(WhereField),
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MatchHighlight {
    pub(super) field: MatchField,
    pub(super) indices: Vec<usize>,
}

impl MatchHighlight {
    fn from_indices(field: MatchField, indices: Vec<usize>) -> Option<Self> {
        (!indices.is_empty()).then_some(Self { field, indices })
    }
}

pub(super) struct Entry {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) meta: String,
    pub(super) detail: String,
    pub(super) kind: Option<String>,
    pub(super) group: Option<CommandGroup>,
    pub(super) highlight: Option<MatchHighlight>,
    pub(super) action: Option<Action>,
}

pub(super) enum ChildOutcome {
    Success,
    Failure(String),
}

/// The snapshot's addressable agents, which every card looks its identity up in.
struct Roster<'a> {
    snapshot: &'a SidebarSnapshot,
    peers: Vec<&'a AgentState>,
}

struct Identity {
    target: String,
    label: String,
    name: String,
    agent: bool,
    compact: bool,
}

impl<'a> Roster<'a> {
    fn agent(&self, id: &str) -> Option<&'a AgentState> {
        self.peers
            .iter()
            .copied()
            .find(|agent| agent.agent_id.as_str() == id)
    }

    /// The first form that names exactly this agent whatever lane the child runs in: a handle
    /// counts only with its `#lane`, since a bare one scopes to the reader's lane.
    fn target(&self, agent: &AgentState, pane: Option<&PaneId>) -> String {
        let any_lane = AddressContext {
            channel: None,
            origin: ChannelOrigin::Explicit,
        };
        let handle =
            rimz::address::lane_label(agent).map(|_| agent_handle(agent, &self.peers, true));
        let session = (!agent.agent_id.is_provisional()).then(|| format!("@{}", agent.agent_id));
        [handle, session]
            .into_iter()
            .flatten()
            .find(|form| {
                resolve_many(self.snapshot, form, None, &any_lane)
                    .is_ok_and(|matches| matches.as_slice() == [agent])
            })
            .unwrap_or_else(|| {
                pane.map(ToString::to_string)
                    .unwrap_or_else(|| agent.agent_id.to_string())
            })
    }

    /// A row with no agent behind it (a process, a wired pane before its session binds) has only
    /// its pane to name it by.
    fn identity(
        &self,
        agent: Option<&AgentState>,
        pane: Option<&PaneId>,
        fallback_id: &str,
        fallback_label: &str,
    ) -> Identity {
        let Some(agent) = agent else {
            return Identity {
                target: pane
                    .map(ToString::to_string)
                    .unwrap_or_else(|| fallback_id.to_owned()),
                label: fallback_label.to_owned(),
                name: String::new(),
                agent: pane.is_none(),
                compact: false,
            };
        };
        Identity {
            target: self.target(agent, pane),
            label: agent_handle(agent, &self.peers, false),
            name: agent.name.clone().unwrap_or_default(),
            agent: true,
            compact: find_definition(agent.kind.as_str()).is_some_and(|definition| {
                definition
                    .plan_compact(CompactRequest::Plain)
                    .is_available()
                    && definition.spec().capabilities.native_signals.turn_started
            }),
        }
    }
}

pub(super) fn candidates(snapshot: &SidebarSnapshot) -> Vec<Candidate> {
    let roster = Roster {
        snapshot,
        peers: addressable_agents(snapshot),
    };
    let mut cards = Vec::new();
    for group in snapshot.worktree_groups.iter() {
        for row in group.rows.iter() {
            if let Some(pane) = &row.pane {
                cards.push(row_card(&roster, group, row, &pane.pane_id));
            }
            for child in row.sub_agents() {
                if child.pane.is_none() && (child.provider_native || !child.reopenable) {
                    continue;
                }
                cards.push(child_card(&roster, group, row, child));
            }
        }
    }
    cards
}

fn row_card(
    roster: &Roster<'_>,
    group: &SidebarWorktreeGroup,
    row: &SidebarRow,
    pane: &PaneId,
) -> Candidate {
    let card = row.as_agent();
    let status = card.map_or_else(
        || match row.process_state().unwrap_or_default() {
            ProcessState::Idle => "idle",
            ProcessState::Busy => "busy",
            ProcessState::Stuck => "stuck",
        },
        |card| card.status.as_str(),
    );
    let description = card
        .and_then(|card| {
            card.description
                .as_deref()
                .or(card.task.as_deref())
                .or(card.first_prompt.as_deref())
        })
        .or_else(|| {
            row.as_process()
                .and_then(|card| card.command_detail.as_deref())
        });
    let Identity {
        target,
        label,
        name,
        agent,
        compact,
    } = roster.identity(
        roster.agent(&row.id),
        Some(pane),
        &row.id,
        row.display_name(),
    );
    Candidate {
        id: row.id.clone(),
        pane: Some(pane.clone()),
        target,
        agent,
        compact,
        label,
        name,
        kind: row.as_agent().map(|_| row.name.clone()).unwrap_or_default(),
        status: status.to_owned(),
        description: description
            .and_then(single_line_description)
            .unwrap_or_default(),
        worktree: group.label.clone(),
        branch: row.worktree_branch.clone().unwrap_or_default(),
        pr: group.pr_number,
        group_key: group.key.clone(),
        root_lane: group.root_lane,
        checkout: row.lane_path().map(PathBuf::from),
    }
}

/// A child renders under its parent's group but can run in another lane: it then takes that
/// lane's group when the room has one, else the lane alone with no PR. The group is found by its
/// key, or for trunk by its root marker, since another checkout's label may equal a lane.
fn child_card(
    roster: &Roster<'_>,
    group: &SidebarWorktreeGroup,
    row: &SidebarRow,
    child: &SidebarSubAgent,
) -> Candidate {
    let state = roster.agent(&child.id);
    let parent_lane = roster.agent(&row.id).and_then(rimz::address::lane_label);
    let own_lane = state
        .and_then(rimz::address::lane_label)
        .filter(|lane| Some(lane) != parent_lane.as_ref());
    let home = match &own_lane {
        Some(lane) => {
            let at_root = state.is_some_and(AgentState::in_trunk);
            let lane_key = format!("channel:{lane}");
            roster.snapshot.worktree_groups.iter().find(|group| {
                if at_root {
                    group.root_lane
                } else {
                    group.key == lane_key
                }
            })
        }
        None => Some(group),
    };
    let worktree = home.map_or_else(
        || own_lane.clone().unwrap_or_default(),
        |home| home.label.clone(),
    );
    let branch = state.map_or(&row.worktree_branch, |state| &state.worktree_branch);
    let Identity {
        target,
        label,
        name,
        agent,
        compact,
    } = roster.identity(state, child.pane.as_ref(), &child.id, &child.name);
    Candidate {
        id: child.id.clone(),
        pane: child.pane.clone(),
        target,
        agent,
        compact,
        label,
        name,
        kind: child.kind.to_string(),
        status: child.status.as_str().to_owned(),
        description: child
            .description
            .as_deref()
            .or(child.task.as_deref())
            .or(child.first_prompt.as_deref())
            .and_then(single_line_description)
            .unwrap_or_default(),
        branch: branch.clone().unwrap_or_default(),
        pr: home.and_then(|home| home.pr_number),
        group_key: home.map_or_else(|| format!("lane:{worktree}"), |home| home.key.clone()),
        root_lane: home.is_some_and(|home| home.root_lane),
        worktree,
        checkout: state
            .and_then(AgentState::lane_path)
            .or(row.lane_path())
            .map(PathBuf::from),
    }
}

fn command(
    label: impl Into<String>,
    group: CommandGroup,
    args: Vec<String>,
    effect: Effect,
) -> Entry {
    let action = Action { args, effect };
    let id = action.command_line();
    Entry {
        id,
        label: label.into(),
        meta: String::new(),
        detail: String::new(),
        kind: None,
        group: Some(group),
        highlight: None,
        action: Some(action),
    }
}

pub(super) fn command_entries(target: Option<&Candidate>, session: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(target) = target {
        if target.pane.is_some() {
            entries.push(command(
                "pane focus",
                CommandGroup::Target,
                vec!["pane".into(), "focus".into(), target.target.clone()],
                Effect::Act,
            ));
            if target.agent {
                for verb in ["restart", "stop", "compact", "show", "logs"] {
                    if verb == "compact" && !target.compact {
                        continue;
                    }
                    let mut args = vec!["agents".into(), verb.into(), target.target.clone()];
                    let effect = if matches!(verb, "show" | "logs") {
                        Effect::Show
                    } else {
                        Effect::Act
                    };
                    let display = if verb == "logs" {
                        args.extend(["-n".into(), "40".into()]);
                        "agents logs -n 40".to_owned()
                    } else {
                        format!("agents {verb}")
                    };
                    entries.push(command(display, CommandGroup::Target, args, effect));
                }
            }
            entries.push(command(
                "pane capture",
                CommandGroup::Target,
                vec!["pane".into(), "capture".into(), target.target.clone()],
                Effect::Show,
            ));
        } else {
            entries.push(command(
                "agents resume",
                CommandGroup::Target,
                vec!["agents".into(), "resume".into(), format!("@{}", target.id)],
                Effect::Act,
            ));
            if target.agent {
                entries.push(command(
                    "agents show",
                    CommandGroup::Target,
                    vec!["agents".into(), "show".into(), target.target.clone()],
                    Effect::Show,
                ));
                entries.push(command(
                    "agents logs -n 40",
                    CommandGroup::Target,
                    vec![
                        "agents".into(),
                        "logs".into(),
                        target.target.clone(),
                        "-n".into(),
                        "40".into(),
                    ],
                    Effect::Show,
                ));
            }
        }
    }
    for args in [
        vec!["agents", "list"],
        vec!["asks"],
        vec!["teams", "list"],
        vec!["worktree", "list"],
        vec!["doctor"],
        vec!["stats"],
    ] {
        let display = args.join(" ");
        entries.push(command(
            display,
            CommandGroup::Room,
            args.into_iter().map(str::to_owned).collect(),
            Effect::Show,
        ));
    }
    for mut args in [
        vec!["walk".into(), "next".into()],
        vec!["walk".into(), "prev".into()],
    ]
    .into_iter()
    .chain((1..=9).map(|n| vec!["slot".into(), n.to_string()]))
    .chain([vec!["last".into()]])
    {
        args.insert(0, "sidebar".into());
        let display = args.join(" ");
        args.extend(["--session-name".into(), session.to_owned()]);
        entries.push(command(display, CommandGroup::Sidebar, args, Effect::Act));
    }
    entries.push(command(
        "sidebar repair",
        CommandGroup::EveryLiveRoom,
        vec!["sidebar".into(), "repair".into()],
        Effect::Act,
    ));
    entries
}

/// Commands matching `query` over their displayed text only, keeping group order and ranking by
/// match class then score within each group (ties in insertion order).
fn ranked_commands(query: &str, entries: Vec<Entry>) -> Vec<Entry> {
    if query.is_empty() {
        return entries;
    }
    let mut ranked = entries
        .into_iter()
        .filter_map(|mut entry| {
            let group = entry.group?;
            let matched = fuzzy_match(query, &entry.label)?;
            entry.highlight = MatchHighlight::from_indices(MatchField::Command, matched.indices);
            Some((group, matched.class, matched.score, entry))
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(group, class, score, _)| (*group, Reverse((*class, *score))));
    ranked.into_iter().map(|(_, _, _, entry)| entry).collect()
}

fn card_entry(card: &Candidate, highlight: Option<MatchHighlight>) -> Entry {
    let mut details = vec![
        card.name.clone(),
        card.description.clone(),
        card.worktree.clone(),
        card.branch.clone(),
    ];
    if let Some(pr) = card.pr {
        details.push(format!("#{pr}"));
    }
    Entry {
        id: card.id.clone(),
        label: card.label.clone(),
        meta: format!("{}  {}", card.kind, card.status),
        detail: details
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("  "),
        kind: (!card.kind.is_empty()).then(|| card.kind.clone()),
        group: None,
        highlight,
        action: Some(if card.pane.is_some() {
            Action {
                args: vec!["pane".into(), "focus".into(), card.target.clone()],
                effect: Effect::Act,
            }
        } else {
            Action {
                args: vec!["agents".into(), "resume".into(), format!("@{}", card.id)],
                effect: Effect::Act,
            }
        }),
    }
}

/// The new id of a card whose row was republished on the same pane: a row moves from a pane or
/// provisional id to its session id when the agent registers.
fn same_card(previous: &[Candidate], cards: &[Candidate], id: &str) -> Option<String> {
    if cards.iter().any(|card| card.id == id) {
        return None;
    }
    let pane = previous.iter().find(|card| card.id == id)?.pane.as_ref()?;
    cards
        .iter()
        .find(|card| {
            card.pane.as_ref() == Some(pane) && previous.iter().all(|old| old.id != card.id)
        })
        .map(|card| card.id.clone())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum InputMode {
    #[default]
    Typing,
    Navigating,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    Continue,
    Close,
    Activate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeTone {
    Warn,
    Alarm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notice {
    pub(super) tone: NoticeTone,
    pub(super) text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum RoomState {
    #[default]
    Unpublished,
    Published,
    ReadError(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListMessageTone {
    Muted,
    Warn,
    Alarm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListMessage {
    pub(super) tone: ListMessageTone,
    pub(super) text: String,
}

#[derive(Clone)]
pub(super) struct PaletteState {
    pub(super) query: String,
    pub(super) selected: usize,
    pub(super) scroll: usize,
    pub(super) input_scroll: usize,
    pub(super) input_mode: InputMode,
    pub(super) notice: Option<Notice>,
    pub(super) closed: bool,
    cards: Vec<Candidate>,
    opener: Option<PaneId>,
    session: String,
    card_target: Option<String>,
    room_state: RoomState,
    launch: LaunchDataState,
    flow: Option<LaunchFlow>,
}

impl PaletteState {
    pub(super) fn new(mode: Mode, opener: Option<PaneId>, session: &str) -> Self {
        Self {
            query: mode.prefix().to_owned(),
            selected: 0,
            scroll: 0,
            input_scroll: 0,
            input_mode: InputMode::Typing,
            notice: None,
            closed: false,
            cards: Vec::new(),
            opener,
            session: session.to_owned(),
            card_target: None,
            room_state: RoomState::Unpublished,
            launch: LaunchDataState::default(),
            flow: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_launch_state(mut self, launch: LaunchDataState) -> Self {
        self.launch = launch;
        self
    }

    #[cfg(test)]
    pub(super) fn with_launch(self, launch: LaunchSetup) -> Self {
        self.with_launch_state(LaunchDataState::Ready(launch))
    }

    pub(super) fn set_launch_state(&mut self, launch: LaunchDataState) {
        self.launch = launch;
        if !matches!(self.launch, LaunchDataState::Ready(_)) {
            self.flow = None;
        }
        if self.mode() == Mode::New && self.flow.is_none() {
            self.selected = 0;
            self.scroll = 0;
        }
        if self.is_direct_esc_close() {
            self.input_mode = InputMode::Typing;
        }
    }

    /// Transitions `Loading { slow: false }` to `Loading { slow: true }` after the 150 ms
    /// threshold; returns whether the state changed.
    pub(super) fn mark_launch_loading_slow(&mut self) -> bool {
        if let LaunchDataState::Loading { slow } = &mut self.launch
            && !*slow
        {
            *slow = true;
            return true;
        }
        false
    }

    pub(super) fn launch_state(&self) -> &LaunchDataState {
        &self.launch
    }

    pub(super) fn set_read_error(&mut self, error: String) {
        self.apply_room_update(Vec::new(), RoomState::ReadError(error));
    }

    pub(super) fn session(&self) -> &str {
        &self.session
    }

    pub(super) fn flow(&self) -> Option<&LaunchFlow> {
        self.flow.as_ref()
    }

    pub(super) fn launch_setup(&self) -> Option<&LaunchSetup> {
        self.launch.ready()
    }

    pub(super) fn card_by_id(&self, id: &str) -> Option<&Candidate> {
        self.cards.iter().find(|card| card.id == id)
    }

    pub(super) fn worktree_cards(&self, group_key: &str) -> Vec<&Candidate> {
        self.cards
            .iter()
            .filter(|card| card.group_key == group_key)
            .collect()
    }

    /// The card Enter focuses for a worktree group: the first card in the group with a live pane.
    pub(super) fn worktree_focus_card(&self, group_key: &str) -> Option<&Candidate> {
        self.cards
            .iter()
            .find(|card| card.group_key == group_key && card.pane.is_some())
    }

    pub(super) fn current_places(&self) -> Vec<PlaceOption> {
        let Some(setup) = self.launch.ready() else {
            return Vec::new();
        };
        let current = self.current_checkout();
        places(setup, current.as_deref())
    }

    pub(super) fn default_place_option(&self) -> Option<PlaceOption> {
        let setup = self.launch.ready()?;
        let all = self.current_places();
        let index = setup.default_place(&all);
        all.into_iter().nth(index)
    }

    pub(super) fn place_option_for(&self, place: &Place) -> Option<PlaceOption> {
        self.current_places()
            .into_iter()
            .find(|option| option.place == *place)
    }

    pub(super) fn selected_profile(&self) -> Option<&Profile> {
        let setup = self.launch.ready()?;
        if let Some(flow) = &self.flow {
            return setup
                .profiles
                .iter()
                .find(|profile| profile.name == flow.profile);
        }
        let entries = self.entries();
        let entry = entries.get(self.selected)?;
        let name = entry.id.strip_prefix("profile:")?;
        setup.profiles.iter().find(|profile| profile.name == name)
    }

    pub(super) fn is_direct_esc_close(&self) -> bool {
        match self.mode() {
            Mode::Cards | Mode::Worktrees => {
                !matches!(self.room_state, RoomState::Published) || self.cards.is_empty()
            }
            Mode::Commands => false,
            Mode::New => !matches!(self.launch, LaunchDataState::Ready(_)),
        }
    }

    pub(super) fn is_text_only_step(&self) -> bool {
        self.mode() == Mode::New
            && matches!(
                self.flow.as_ref().map(|flow| flow.step),
                Some(Step::Name | Step::Prompt)
            )
    }

    pub(super) fn handle_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        page_size: usize,
    ) -> KeyOutcome {
        match (code, modifiers) {
            (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => KeyOutcome::Close,
            (KeyCode::Esc, _) => self.handle_esc(),
            (KeyCode::Tab | KeyCode::BackTab, _) => KeyOutcome::Continue,
            (KeyCode::Char('j' | 'k'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_selection(if code == KeyCode::Char('j') { 1 } else { -1 });
                KeyOutcome::Continue
            }
            (KeyCode::Up, _) => {
                self.move_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('p'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_selection(-1);
                KeyOutcome::Continue
            }
            (KeyCode::Char('n'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.move_selection(1);
                KeyOutcome::Continue
            }
            (KeyCode::PageUp, _) => {
                self.move_selection(-(page_size.max(1) as isize));
                KeyOutcome::Continue
            }
            (KeyCode::PageDown, _) => {
                self.move_selection(page_size.max(1) as isize);
                KeyOutcome::Continue
            }
            (KeyCode::Char('u'), mods) if mods.contains(KeyModifiers::CONTROL) => {
                self.clear_field();
                KeyOutcome::Continue
            }
            (KeyCode::Enter, _) => {
                if self.mode() == Mode::New {
                    if self.launch.is_loading() {
                        return KeyOutcome::Continue;
                    }
                    if self.advance() {
                        return KeyOutcome::Activate;
                    }
                    return KeyOutcome::Continue;
                }
                if self.selected_action().is_some() {
                    KeyOutcome::Activate
                } else {
                    KeyOutcome::Continue
                }
            }
            (KeyCode::Backspace, _) => {
                self.input_mode = InputMode::Typing;
                self.backspace();
                KeyOutcome::Continue
            }
            (KeyCode::Char(character), mods)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if self.input_mode == InputMode::Navigating && !self.is_text_only_step() {
                    match character {
                        'j' => self.move_selection(1),
                        'k' => self.move_selection(-1),
                        '/' => self.input_mode = InputMode::Typing,
                        other => {
                            self.input_mode = InputMode::Typing;
                            self.type_char(other);
                        }
                    }
                } else {
                    self.type_char(character);
                }
                KeyOutcome::Continue
            }
            _ => KeyOutcome::Continue,
        }
    }

    fn handle_esc(&mut self) -> KeyOutcome {
        if self.is_direct_esc_close() {
            return KeyOutcome::Close;
        }
        if self.mode() == Mode::New
            && let Some(flow) = &mut self.flow
        {
            match flow.step {
                Step::Prompt => {
                    if flow.place == Some(Place::New) {
                        flow.step = Step::Name;
                        self.input_mode = InputMode::Typing;
                    } else {
                        flow.step = Step::Where;
                        let place = flow.place.as_ref().map(Place::id);
                        self.input_mode = InputMode::Navigating;
                        self.select(place);
                    }
                    self.scroll = 0;
                    self.input_scroll = 0;
                    self.notice = None;
                    return KeyOutcome::Continue;
                }
                Step::Name => {
                    flow.step = Step::Where;
                    self.input_mode = InputMode::Navigating;
                    self.select(Some(Place::New.id()));
                    self.scroll = 0;
                    self.input_scroll = 0;
                    self.notice = None;
                    return KeyOutcome::Continue;
                }
                Step::Where => match self.input_mode {
                    InputMode::Typing => {
                        self.input_mode = InputMode::Navigating;
                        return KeyOutcome::Continue;
                    }
                    InputMode::Navigating => {
                        let profile = format!("profile:{}", flow.profile);
                        let query = format!("+{}", flow.profile_query());
                        self.set_query(query);
                        self.select(Some(profile));
                        self.input_mode = InputMode::Navigating;
                        return KeyOutcome::Continue;
                    }
                },
            }
        }
        match self.input_mode {
            InputMode::Typing => {
                self.input_mode = InputMode::Navigating;
                KeyOutcome::Continue
            }
            InputMode::Navigating => KeyOutcome::Close,
        }
    }

    fn clear_field(&mut self) {
        self.input_mode = InputMode::Typing;
        if let Some(flow) = &mut self.flow {
            if !flow.field().is_empty() {
                flow.field().clear();
                self.selected = 0;
                self.scroll = 0;
                self.input_scroll = 0;
                self.notice = None;
            }
            return;
        }
        let prefix = self.mode().prefix().to_owned();
        if self.query != prefix {
            self.set_query(prefix);
        }
    }

    pub(super) fn active_notice(&self) -> Option<Notice> {
        if self.mode() == Mode::New
            && let LaunchDataState::Ready(setup) = &self.launch
            && let Some(flow) = &self.flow
            && flow.step == Step::Name
            && let Some(reason) = setup.name_refusal(flow.name.trim())
        {
            return Some(Notice {
                tone: NoticeTone::Warn,
                text: reason,
            });
        }
        if let Some(notice) = &self.notice {
            return Some(notice.clone());
        }
        if self.mode() == Mode::Commands
            && let RoomState::ReadError(error) = &self.room_state
        {
            return Some(Notice {
                tone: NoticeTone::Alarm,
                text: error.clone(),
            });
        }
        None
    }

    pub(super) fn list_message(&self) -> Option<ListMessage> {
        match self.mode() {
            Mode::Cards | Mode::Worktrees => match &self.room_state {
                RoomState::Unpublished => Some(ListMessage {
                    tone: ListMessageTone::Warn,
                    text: "no sidebar has published this room yet; run `rimz sidebar repair`"
                        .to_owned(),
                }),
                RoomState::ReadError(error) => Some(ListMessage {
                    tone: ListMessageTone::Alarm,
                    text: error.clone(),
                }),
                RoomState::Published => {
                    if self.cards.is_empty() {
                        Some(ListMessage {
                            tone: ListMessageTone::Muted,
                            text: "no cards yet".to_owned(),
                        })
                    } else if self.entries().is_empty() {
                        Some(ListMessage {
                            tone: ListMessageTone::Muted,
                            text: if self.mode() == Mode::Cards {
                                "no matching card"
                            } else {
                                "no matching worktree"
                            }
                            .to_owned(),
                        })
                    } else {
                        None
                    }
                }
            },
            Mode::Commands => self.entries().is_empty().then(|| ListMessage {
                tone: ListMessageTone::Muted,
                text: "no matching command".to_owned(),
            }),
            Mode::New => match &self.launch {
                LaunchDataState::Loading { slow: false } => None,
                LaunchDataState::Loading { slow: true } => Some(ListMessage {
                    tone: ListMessageTone::Muted,
                    text: "loading profiles…".to_owned(),
                }),
                LaunchDataState::NoLiveRoom(message) => Some(ListMessage {
                    tone: ListMessageTone::Warn,
                    text: message.clone(),
                }),
                LaunchDataState::ConfigError(message) => Some(ListMessage {
                    tone: ListMessageTone::Alarm,
                    text: message.clone(),
                }),
                LaunchDataState::Ready(_) => match self.flow.as_ref().map(|flow| flow.step) {
                    None if self.entries().is_empty() => Some(ListMessage {
                        tone: ListMessageTone::Muted,
                        text: "no matching profile".to_owned(),
                    }),
                    Some(Step::Where) if self.entries().is_empty() => Some(ListMessage {
                        tone: ListMessageTone::Muted,
                        text: "no matching place".to_owned(),
                    }),
                    _ => None,
                },
            },
        }
    }

    pub(super) fn clamped_scroll(
        scroll: usize,
        total_rows: usize,
        selected_row: Option<usize>,
        viewport_height: usize,
    ) -> usize {
        if viewport_height == 0 || total_rows == 0 {
            return 0;
        }
        let max_scroll = total_rows.saturating_sub(viewport_height);
        let mut scroll = scroll.min(max_scroll);
        if let Some(selected_row) = selected_row {
            if selected_row < scroll {
                scroll = selected_row;
            } else if selected_row >= scroll + viewport_height {
                scroll = selected_row + 1 - viewport_height;
            }
            scroll = scroll.min(max_scroll);
        }
        scroll
    }

    #[cfg(test)]
    pub(super) fn clamp_scroll(
        &mut self,
        total_rows: usize,
        selected_row: Option<usize>,
        viewport_height: usize,
    ) {
        self.scroll = Self::clamped_scroll(self.scroll, total_rows, selected_row, viewport_height);
    }

    /// Clamps `input_scroll` (character index into `editable_text`) so the cursor at the end stays
    /// visible within `avail_width` display columns (including the leading `…` when scrolled).
    pub(super) fn clamp_input_scroll(&mut self, editable_text: &str, avail_width: usize) {
        if UnicodeWidthStr::width(editable_text) <= avail_width {
            self.input_scroll = 0;
            return;
        }
        let suffix_budget = avail_width.saturating_sub(1);
        let chars: Vec<char> = editable_text.chars().collect();
        let mut width = 0usize;
        let mut start = chars.len();
        for (index, &ch) in chars.iter().enumerate().rev() {
            let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if width + ch_w > suffix_budget {
                break;
            }
            width += ch_w;
            start = index;
        }
        self.input_scroll = start;
    }

    pub(super) fn footer_display(&self) -> FooterCommand {
        if self.mode() == Mode::New {
            match &self.launch {
                LaunchDataState::Loading { .. } => {
                    return FooterCommand {
                        text: "$ rimz agents launch".to_owned(),
                        prompt: None,
                        enabled: false,
                    };
                }
                LaunchDataState::NoLiveRoom(_) | LaunchDataState::ConfigError(_) => {
                    return FooterCommand {
                        text: "nothing to run".to_owned(),
                        prompt: None,
                        enabled: false,
                    };
                }
                LaunchDataState::Ready(setup) => {
                    if let Some(flow) = &self.flow
                        && flow.step == Step::Name
                    {
                        let name = flow.name.trim();
                        let place = flow.place.as_ref().unwrap_or(&Place::New);
                        let action = Action {
                            args: launch_args(&flow.profile, place, name, &flow.prompt),
                            effect: Effect::Launch,
                        };
                        let enabled = setup.name_refusal(name).is_none();
                        return FooterCommand {
                            text: format!("$ {}", action.command_line()),
                            prompt: action.split_trailing_prompt(),
                            enabled,
                        };
                    }
                }
            }
        }
        self.selected_action().map_or_else(
            || FooterCommand {
                text: "nothing to run".to_owned(),
                prompt: None,
                enabled: false,
            },
            |action| FooterCommand {
                text: format!("$ {}", action.command_line()),
                prompt: action.split_trailing_prompt(),
                enabled: true,
            },
        )
    }

    #[cfg(test)]
    pub(super) fn footer_command(&self) -> (String, bool) {
        let display = self.footer_display();
        (display.text, display.enabled)
    }

    /// The `+` step past the profile, which the query no longer drives; `None` on the profile
    /// step and in every other mode.
    #[cfg(test)]
    pub(super) fn launch_step(&self) -> Option<Step> {
        self.flow.as_ref().map(|flow| flow.step)
    }

    pub(super) fn type_char(&mut self, character: char) {
        let Some(flow) = &mut self.flow else {
            let mut query = self.query.clone();
            query.push(character);
            return self.set_query(query);
        };
        flow.field().push(character);
        self.selected = 0;
        self.scroll = 0;
        self.notice = None;
    }

    /// Erases the field's last character; on an empty field, returns to the previous step.
    pub(super) fn backspace(&mut self) {
        let Some(flow) = &mut self.flow else {
            if self.query.is_empty() {
                return;
            }
            let mut query = self.query.clone();
            query.pop();
            return self.set_query(query);
        };
        self.notice = None;
        if flow.field().pop().is_some() {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        match flow.step {
            Step::Prompt if flow.place == Some(Place::New) => flow.step = Step::Name,
            Step::Prompt | Step::Name => {
                flow.step = Step::Where;
                let place = flow.place.as_ref().map(Place::id);
                self.select(place);
            }
            Step::Where => {
                let profile = format!("profile:{}", flow.profile);
                let query = format!("+{}", flow.profile_query());
                self.set_query(query);
                self.select(Some(profile));
            }
        }
        self.scroll = 0;
        self.input_scroll = 0;
    }

    fn select(&mut self, id: Option<String>) {
        self.selected = self
            .entries()
            .iter()
            .position(|entry| Some(&entry.id) == id.as_ref())
            .unwrap_or(0);
    }

    /// Enter: whether to run the selection now rather than move to the next `+` step.
    pub(super) fn advance(&mut self) -> bool {
        if self.mode() != Mode::New {
            return true;
        }
        let Some(setup) = self.launch.ready() else {
            return false;
        };
        let Some(id) = self
            .entries()
            .get(self.selected)
            .filter(|entry| entry.action.is_some())
            .map(|entry| entry.id.clone())
        else {
            return false;
        };
        let current = self.current_checkout();
        let all_places: Vec<PlaceOption> = places(setup, current.as_deref());
        let Some(flow) = &mut self.flow else {
            let profile = id.strip_prefix("profile:").unwrap_or(&id).to_owned();
            let query = self.query.strip_prefix('+').unwrap_or_default().to_owned();
            self.flow = Some(LaunchFlow::new(profile, query));
            self.selected = setup.default_place(&all_places);
            self.scroll = 0;
            self.input_scroll = 0;
            self.input_mode = InputMode::Typing;
            self.notice = None;
            return false;
        };
        match flow.step {
            Step::Where => {
                let place = all_places
                    .into_iter()
                    .map(|option| option.place)
                    .find(|place| place.id() == id);
                flow.step = if place == Some(Place::New) {
                    Step::Name
                } else {
                    Step::Prompt
                };
                flow.place = place;
            }
            Step::Name => flow.step = Step::Prompt,
            Step::Prompt => return true,
        }
        self.selected = 0;
        self.scroll = 0;
        self.input_scroll = 0;
        self.input_mode = InputMode::Typing;
        self.notice = None;
        false
    }

    fn current_checkout(&self) -> Option<PathBuf> {
        let opener = self.opener.as_ref()?;
        self.cards
            .iter()
            .find(|card| card.pane.as_ref() == Some(opener))
            .and_then(|card| card.checkout.clone())
    }

    fn launch_entries(&self, query: &str) -> Vec<Entry> {
        let Some(setup) = self.launch.ready() else {
            return Vec::new();
        };
        let current = self.current_checkout();
        let all_places = places(setup, current.as_deref());
        let launch = |args| {
            Some(Action {
                args,
                effect: Effect::Launch,
            })
        };
        let Some(flow) = &self.flow else {
            let place = &all_places[setup.default_place(&all_places)].place;
            let mut scored = setup
                .profiles
                .iter()
                .filter_map(|profile| {
                    let matched = score_profile(query, profile)?;
                    let rank = matched.rank();
                    let highlight = MatchHighlight::from_indices(
                        MatchField::Profile(matched.field),
                        matched.matched.indices,
                    );
                    let entry = Entry {
                        id: format!("profile:{}", profile.name),
                        label: profile.name.clone(),
                        meta: profile.model.clone(),
                        detail: profile.description.clone(),
                        kind: (!profile.kind.is_empty()).then(|| profile.kind.clone()),
                        group: None,
                        highlight,
                        action: launch(launch_args(&profile.name, place, "", "")),
                    };
                    Some((rank, entry))
                })
                .collect::<Vec<_>>();
            scored.sort_by_key(|(rank, _)| Reverse(*rank));
            return scored.into_iter().map(|(_, entry)| entry).collect();
        };
        let place = flow.place.clone().unwrap_or(Place::Root);
        match flow.step {
            Step::Where => {
                let filter = flow.filter.trim();
                let mut scored = all_places
                    .into_iter()
                    .filter_map(|option| {
                        let matched =
                            score_where(filter, &option.label, &option.detail, &option.branch)?;
                        let rank = matched.rank();
                        let highlight = MatchHighlight::from_indices(
                            MatchField::Where(matched.field),
                            matched.matched.indices,
                        );
                        let entry = Entry {
                            id: option.place.id(),
                            label: option.label,
                            meta: option.detail,
                            detail: option.branch,
                            kind: None,
                            group: None,
                            highlight,
                            action: launch(launch_args(
                                &flow.profile,
                                &option.place,
                                flow.name.trim(),
                                &flow.prompt,
                            )),
                        };
                        Some((rank, entry))
                    })
                    .collect::<Vec<_>>();
                scored.sort_by_key(|(rank, _)| Reverse(*rank));
                scored.into_iter().map(|(_, entry)| entry).collect()
            }
            Step::Name => {
                let name = flow.name.trim();
                let refusal = setup.name_refusal(name);
                let label = if name.is_empty() {
                    "generated name from trunk".to_owned()
                } else {
                    format!("{name} from trunk")
                };
                vec![Entry {
                    id: "launch:name".to_owned(),
                    label,
                    meta: String::new(),
                    detail: String::new(),
                    kind: None,
                    group: None,
                    highlight: None,
                    action: refusal
                        .is_none()
                        .then(|| launch(launch_args(&flow.profile, &place, name, &flow.prompt)))
                        .flatten(),
                }]
            }
            Step::Prompt => vec![Entry {
                id: "launch:prompt".to_owned(),
                label: format!("launch {}", flow.profile),
                meta: String::new(),
                detail: if flow.prompt.trim().is_empty() {
                    "no prompt".to_owned()
                } else {
                    flow.prompt.clone()
                },
                kind: None,
                group: None,
                highlight: None,
                action: launch(launch_args(
                    &flow.profile,
                    &place,
                    flow.name.trim(),
                    &flow.prompt,
                )),
            }],
        }
    }

    pub(super) fn mode(&self) -> Mode {
        Mode::from_query(&self.query)
    }

    pub(super) fn set_query(&mut self, query: String) {
        self.flow = None;
        self.query = query;
        self.selected = 0;
        self.scroll = 0;
        self.input_scroll = 0;
        self.notice = None;
    }

    pub(super) fn refresh(&mut self, cards: Vec<Candidate>, published: bool) {
        let room_state = if published {
            RoomState::Published
        } else {
            RoomState::Unpublished
        };
        self.apply_room_update(cards, room_state);
    }

    fn apply_room_update(&mut self, cards: Vec<Candidate>, room_state: RoomState) {
        let holds_a_choice = self.selected > 0 || !self.cards.is_empty();
        let selected = self
            .entries()
            .get(self.selected)
            .filter(|_| holds_a_choice)
            .map(|entry| entry.id.clone());
        let previous = std::mem::replace(&mut self.cards, cards);
        self.room_state = room_state;
        let selected = selected.map(|id| same_card(&previous, &self.cards, &id).unwrap_or(id));
        // A read error empties the card list without saying the target left, so the chosen
        // target is kept until a good refresh can rule on it; `target` falls back meanwhile.
        let read_error = matches!(self.room_state, RoomState::ReadError(_));
        self.card_target = self
            .card_target
            .take()
            .map(|id| same_card(&previous, &self.cards, &id).unwrap_or(id))
            .filter(|id| read_error || self.cards.iter().any(|card| card.id == *id));
        self.selected = self
            .entries()
            .iter()
            .position(|entry| Some(&entry.id) == selected.as_ref())
            .unwrap_or(0);
        if self.is_direct_esc_close() {
            self.input_mode = InputMode::Typing;
        }
    }

    pub(super) fn entries(&self) -> Vec<Entry> {
        let mode = self.mode();
        let query = self
            .query
            .strip_prefix(mode.prefix())
            .unwrap_or(&self.query)
            .trim();
        match mode {
            Mode::Cards => self.card_entries(query),
            Mode::Commands => ranked_commands(query, command_entries(self.target(), &self.session)),
            Mode::Worktrees => self.worktree_entries(query),
            Mode::New => self.launch_entries(query),
        }
    }

    fn card_entries(&self, query: &str) -> Vec<Entry> {
        let mut cards = self
            .cards
            .iter()
            .filter_map(|card| score_card(query, card).map(|matched| (matched, card)))
            .collect::<Vec<_>>();
        cards.sort_by_key(|(matched, _)| Reverse(matched.rank()));
        cards
            .into_iter()
            .map(|(matched, card)| {
                let highlight = MatchHighlight::from_indices(
                    MatchField::Card(matched.field),
                    matched.matched.indices,
                );
                card_entry(card, highlight)
            })
            .collect()
    }

    pub(super) fn target(&self) -> Option<&Candidate> {
        self.card_target
            .as_ref()
            .and_then(|id| self.cards.iter().find(|card| card.id == *id))
            .or_else(|| {
                self.opener.as_ref().and_then(|pane| {
                    self.cards
                        .iter()
                        .find(|card| card.pane.as_ref() == Some(pane))
                })
            })
    }

    fn worktree_entries(&self, query: &str) -> Vec<Entry> {
        let mut seen = HashSet::new();
        let mut scored = self
            .cards
            .iter()
            .filter(|card| card.pane.is_some() && seen.insert(&card.group_key))
            .filter_map(|card| {
                let label = format!("#{}", card.worktree);
                let meta = match card.pr {
                    Some(pr) => format!("PR #{pr}"),
                    None if card.root_lane => "root".to_owned(),
                    None => String::new(),
                };
                let matched = score_worktree(query, &label, &meta, &card.branch)?;
                let rank = matched.rank();
                let highlight = MatchHighlight::from_indices(
                    MatchField::Worktree(matched.field),
                    matched.matched.indices,
                );
                let mut entry = card_entry(card, highlight);
                entry.id = format!("group:{}", card.group_key);
                entry.label = label;
                entry.meta = meta;
                entry.kind = None;
                Some((rank, entry))
            })
            .collect::<Vec<_>>();
        scored.sort_by_key(|(rank, _)| Reverse(*rank));
        scored.into_iter().map(|(_, entry)| entry).collect()
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        if self.mode() == Mode::New && (self.launch.is_loading() || self.is_text_only_step()) {
            return;
        }
        let entries = self.entries();
        if entries.is_empty() {
            return;
        }
        let next = self
            .selected
            .saturating_add_signed(delta)
            .min(entries.len() - 1);
        if next != self.selected {
            self.selected = next;
            self.notice = None;
        }
        if self.mode() == Mode::Cards {
            self.card_target = Some(entries[self.selected].id.clone());
        }
    }

    pub(super) fn selected_action(&self) -> Option<Action> {
        self.entries()
            .get(self.selected)
            .and_then(|entry| entry.action.clone())
    }

    #[cfg(test)]
    pub(super) fn footer(&self) -> String {
        self.footer_command().0
    }

    pub(super) fn activate(&mut self, runner: impl FnOnce(&Action) -> ChildOutcome) {
        let Some(action) = self.selected_action() else {
            return;
        };
        match runner(&action) {
            ChildOutcome::Success => self.closed = true,
            ChildOutcome::Failure(error) => {
                self.notice = Some(Notice {
                    tone: NoticeTone::Alarm,
                    text: error.lines().next().unwrap_or_default().to_owned(),
                });
                self.closed = matches!(action.effect, Effect::Show | Effect::Launch);
            }
        }
    }
}
