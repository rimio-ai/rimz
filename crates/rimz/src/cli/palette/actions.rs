use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};

use jiff::Timestamp;

use rimz::address::TeamCohort;
use rimz::address::closed::{ClosedBlock, Reopen};
use rimz::agents::AgentState;
use rimz::config::{MachineConfig, effective};
use rimz::ids::{AskId, Lane};
use rimz::store::snapshot::{SidebarRow, SidebarSnapshot, SidebarWorktreeGroup};
use rimz::utils::path::normalize_path_lexical;

use super::launch::{
    ContinuePlan, ContinueSeatStep, PendingLaunch, SeatMatch, resolve_team_seat_specs,
    root_checkout_name, same_path,
};
use super::model::{
    Action, Candidate, ClosedRow, Effect, FooterCommand, RoomGroup, command_line,
    reopen_pending_launch,
};
use super::new_draft::LaunchingSummary;
use crate::cli::agents_cmd::draft::quote_word;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum CardPlace {
    #[default]
    Unknown,
    RoomCheckout {
        name: String,
        path: PathBuf,
    },
    Worktree {
        name: String,
        path: PathBuf,
    },
    OtherCheckout {
        path: PathBuf,
        display: String,
    },
}

impl CardPlace {
    pub(super) fn other_checkout(path: PathBuf) -> Self {
        let display = rimz::theme::fmt::home_relative_path(&path);
        Self::OtherCheckout { path, display }
    }

    pub(super) fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown)
    }

    pub(super) fn is_room_checkout(&self) -> bool {
        matches!(self, Self::RoomCheckout { .. })
    }

    pub(super) fn path(&self) -> Option<&Path> {
        match self {
            Self::RoomCheckout { path, .. }
            | Self::Worktree { path, .. }
            | Self::OtherCheckout { path, .. } => Some(path.as_path()),
            Self::Unknown => None,
        }
    }

    pub(super) fn right_label(&self) -> String {
        match self {
            Self::Worktree { name, .. } => format!("{name} · worktree"),
            Self::RoomCheckout { name, .. } => format!("{name} · room checkout"),
            Self::OtherCheckout { path, .. } => {
                format!("{} · checkout", root_checkout_name(path))
            }
            Self::Unknown => "checkout not published".to_owned(),
        }
    }

    pub(super) fn footer_where(&self) -> Option<String> {
        match self {
            Self::Worktree { name, .. } | Self::RoomCheckout { name, .. } => Some(name.clone()),
            Self::OtherCheckout { path, .. } => Some(root_checkout_name(path)),
            Self::Unknown => None,
        }
    }

    pub(super) fn new_query_seed(&self) -> Option<String> {
        match self {
            Self::Worktree { name, .. } => Some(format!("+ -w {}", quote_word(name))),
            Self::RoomCheckout { .. } => Some("+".to_owned()),
            Self::OtherCheckout { path, .. } => Some(format!(
                "+ --cwd {}",
                quote_word(&path.display().to_string())
            )),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardCohort {
    pub(super) team: String,
    pub(super) lane: Option<String>,
    pub(super) live_roles: Vec<String>,
    pub(super) live_ordinals: Vec<u32>,
    pub(super) live_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeatStatus {
    pub(super) name: String,
    pub(super) is_role: bool,
    pub(super) live: bool,
}

impl CardCohort {
    pub(super) fn instance_label(&self) -> String {
        match &self.lane {
            Some(lane) => format!("{}#{lane}", self.team),
            None => format!("{}#external", self.team),
        }
    }

    pub(super) fn worktree_lane<'a>(&self, place: &'a CardPlace) -> Option<&'a str> {
        let CardPlace::Worktree { name, path } = place else {
            return None;
        };
        let lane = self.lane.as_deref()?;
        if lane == name || path.file_name().and_then(|part| part.to_str()) == Some(lane) {
            Some(name.as_str())
        } else {
            None
        }
    }

    pub(super) fn seat_statuses(&self, seats: &[(&str, SeatMatch)]) -> Vec<SeatStatus> {
        let role_is_live = |role: &str| self.live_roles.iter().any(|live| live == role);
        let live_roles = seats
            .iter()
            .filter(|(name, matcher)| *matcher == SeatMatch::Role && role_is_live(name))
            .count();
        let mut unnumbered_live = self.live_count.saturating_sub(live_roles);
        seats
            .iter()
            .map(|&(name, matcher)| {
                let live = match matcher {
                    SeatMatch::Role => role_is_live(name),
                    SeatMatch::Plain(ordinal) if !self.live_ordinals.is_empty() => {
                        self.live_ordinals.contains(&ordinal)
                    }
                    SeatMatch::Plain(_) => {
                        let live = unnumbered_live > 0;
                        unnumbered_live = unnumbered_live.saturating_sub(1);
                        live
                    }
                };
                SeatStatus {
                    name: name.to_owned(),
                    is_role: matcher == SeatMatch::Role,
                    live,
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TeamSeats {
    Roles(Vec<String>),
    Cells(Vec<String>),
}

impl TeamSeats {
    fn keys(&self) -> Vec<(&str, SeatMatch)> {
        match self {
            Self::Roles(roles) => roles
                .iter()
                .map(|role| (role.as_str(), SeatMatch::Role))
                .collect(),
            Self::Cells(cells) => cells
                .iter()
                .zip(0..)
                .map(|(cell, ordinal)| (cell.as_str(), SeatMatch::Plain(ordinal)))
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TeamSeatLoadOutcome {
    Loaded(TeamSeats),
    NotDefined,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TeamSeatLoadState {
    NotNeeded,
    Loading { team: String },
    Loaded(TeamSeats),
    NotDefined,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardActionRow {
    pub(super) kind: TargetActionKind,
    pub(super) label: String,
    pub(super) right: String,
    pub(super) muted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContinueStatus {
    LaneNotWorktree {
        instance: String,
        in_room_checkout: bool,
    },
    Loading {
        instance: String,
        team: String,
    },
    TeamNotDefined {
        instance: String,
        team: String,
    },
    TeamLoadFailed {
        instance: String,
        team: String,
        error: String,
    },
    AllLive {
        instance: String,
    },
    NoRoles {
        instance: String,
        team: String,
    },
    Available {
        instance: String,
        team: String,
        lane: String,
        live: usize,
        total: usize,
        live_seats: Vec<String>,
        closed_seats: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ActionTarget {
    LiveCard {
        card: Box<Candidate>,
        label: String,
    },
    RowlessGroup(Box<RoomGroup>),
    Closed {
        row: Box<ClosedRow>,
        label: String,
        place: CardPlace,
        cohort: Option<CardCohort>,
    },
}

impl ActionTarget {
    pub(super) fn input_label(&self) -> String {
        match self {
            Self::LiveCard { label, .. } => label.clone(),
            Self::RowlessGroup(group) => format!("#{}", group.label),
            Self::Closed { row, label, .. } => row.display_with_label(label),
        }
    }

    pub(super) fn header_label(&self) -> String {
        match self {
            Self::LiveCard { card, label } if !card.agent => {
                format!("ACTIONS for {label} · process")
            }
            Self::LiveCard { label, .. } => format!("ACTIONS for {label}"),
            Self::RowlessGroup(group) => format!("ACTIONS for #{}", group.label),
            Self::Closed { row, label, .. } => {
                format!("ACTIONS for {} · closed", row.display_with_label(label))
            }
        }
    }

    pub(super) fn place(&self) -> &CardPlace {
        match self {
            Self::LiveCard { card, .. } => &card.place,
            Self::RowlessGroup(group) => &group.place,
            Self::Closed { place, .. } => place,
        }
    }

    pub(super) fn cohort(&self) -> Option<CardCohort> {
        match self {
            Self::LiveCard { card, .. } => card.cohort.clone(),
            Self::RowlessGroup(group) => {
                group
                    .team
                    .as_deref()
                    .filter(|team| !team.is_empty())
                    .map(|team| {
                        let lane = match &group.place {
                            CardPlace::Worktree { name, .. } => name.clone(),
                            _ => group.label.clone(),
                        };
                        CardCohort {
                            team: team.to_owned(),
                            lane: Some(lane),
                            live_roles: Vec::new(),
                            live_ordinals: Vec::new(),
                            live_count: 0,
                        }
                    })
            }
            Self::Closed { cohort, .. } => cohort.clone(),
        }
    }

    pub(super) fn card(&self) -> Option<&Candidate> {
        match self {
            Self::LiveCard { card, .. } => Some(card),
            Self::RowlessGroup(_) | Self::Closed { .. } => None,
        }
    }

    pub(super) fn rowless_group(&self) -> Option<&RoomGroup> {
        match self {
            Self::RowlessGroup(group) => Some(group),
            Self::LiveCard { .. } | Self::Closed { .. } => None,
        }
    }

    pub(super) fn closed_row(&self) -> Option<&ClosedRow> {
        match self {
            Self::Closed { row, .. } => Some(row),
            Self::LiveCard { .. } | Self::RowlessGroup(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TargetActionKind {
    GoToPane,
    NewAgentHere,
    Continue,
    Reopen,
    AskPlan,
    Show,
    Logs,
    Compact,
    Restart,
    Stop,
    PaneCapture,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CardActionInvoke {
    SeedNew(CardPlace),
    ContinueTeam(PendingLaunch),
    RunAction(Action),
    ShowAskPlan { agent_id: String, ask_id: AskId },
    Muted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TargetAction {
    pub(super) kind: TargetActionKind,
    pub(super) in_actions: bool,
    pub(super) label: String,
    pub(super) right: String,
    pub(super) muted: bool,
    pub(super) footer_hint: Option<&'static str>,
    pub(super) for_label: Option<String>,
    pub(super) for_muted_suffix: Option<String>,
    pub(super) invoke: CardActionInvoke,
    pub(super) footer_command: FooterCommand,
    pub(super) details_title: String,
    pub(super) details_body: String,
    pub(super) details_warn: Option<&'static str>,
}

pub(super) fn continue_status_for(
    cohort: &CardCohort,
    place: &CardPlace,
    team_load: &TeamSeatLoadState,
) -> ContinueStatus {
    let instance = cohort.instance_label();
    let Some(lane) = cohort.worktree_lane(place) else {
        return ContinueStatus::LaneNotWorktree {
            instance,
            in_room_checkout: place.is_room_checkout(),
        };
    };
    match team_load {
        TeamSeatLoadState::NotNeeded | TeamSeatLoadState::Loading { .. } => {
            ContinueStatus::Loading {
                instance,
                team: cohort.team.clone(),
            }
        }
        TeamSeatLoadState::NotDefined => ContinueStatus::TeamNotDefined {
            instance,
            team: cohort.team.clone(),
        },
        TeamSeatLoadState::Failed(error) => ContinueStatus::TeamLoadFailed {
            instance,
            team: cohort.team.clone(),
            error: error.clone(),
        },
        TeamSeatLoadState::Loaded(TeamSeats::Cells(_)) => ContinueStatus::NoRoles {
            instance,
            team: cohort.team.clone(),
        },
        TeamSeatLoadState::Loaded(seats) => {
            let statuses = cohort.seat_statuses(&seats.keys());
            let total = statuses.len();
            let mut live_seats = Vec::new();
            let mut closed_seats = Vec::new();
            for seat in statuses {
                if seat.live {
                    live_seats.push(seat.name);
                } else {
                    closed_seats.push(seat.name);
                }
            }
            let live = live_seats.len();
            if closed_seats.is_empty() {
                ContinueStatus::AllLive { instance }
            } else {
                ContinueStatus::Available {
                    instance,
                    team: cohort.team.clone(),
                    lane: lane.to_owned(),
                    live,
                    total,
                    live_seats,
                    closed_seats,
                }
            }
        }
    }
}

fn build_new_here_action(target: &ActionTarget) -> TargetAction {
    let place = target.place();
    let subject = target.input_label();
    let is_rowless = target.rowless_group().is_some();
    let footer_command = match place.footer_where() {
        Some(where_name) => FooterCommand {
            text: format!("opens New in {where_name}"),
            prompt: None,
            muted_suffix: None,
            enabled: false,
        },
        None => FooterCommand {
            text: "nothing to run".to_owned(),
            prompt: None,
            muted_suffix: None,
            enabled: false,
        },
    };
    let invoke = if place.is_known() {
        CardActionInvoke::SeedNew(place.clone())
    } else {
        CardActionInvoke::Muted(format!(
            "{subject}'s checkout is not known; launch from New"
        ))
    };
    let details_body = match place {
        CardPlace::Worktree { name, .. } if is_rowless => format!(
            "Opens New with where set to {name}. Nothing launches until you pick a profile and press ⏎."
        ),
        CardPlace::Worktree { name, .. } => format!(
            "Opens New with where set to {name}, the worktree {subject} works in. Nothing launches until you pick a profile and press ⏎."
        ),
        CardPlace::RoomCheckout { name, .. } if is_rowless => format!(
            "Opens New with where set to {name}. Nothing launches until you pick a profile and press ⏎."
        ),
        CardPlace::RoomCheckout { name, .. } => format!(
            "Opens New with where set to {name}, the room checkout {subject} works in. Nothing launches until you pick a profile and press ⏎."
        ),
        CardPlace::OtherCheckout { path, .. } if is_rowless => format!(
            "Opens New with where set to {}. Nothing launches until you pick a profile and press ⏎.",
            root_checkout_name(path)
        ),
        CardPlace::OtherCheckout { path, .. } => format!(
            "Opens New with where set to {}, the checkout {subject} works in. Nothing launches until you pick a profile and press ⏎.",
            root_checkout_name(path)
        ),
        CardPlace::Unknown => format!(
            "{subject}'s checkout is not published in the room snapshot. Open New directly to choose where to launch."
        ),
    };
    TargetAction {
        kind: TargetActionKind::NewAgentHere,
        in_actions: true,
        label: "New agent here".to_owned(),
        right: place.right_label(),
        muted: !place.is_known(),
        footer_hint: place.is_known().then_some("open"),
        for_label: None,
        for_muted_suffix: None,
        invoke,
        footer_command,
        details_title: "New agent here".to_owned(),
        details_body,
        details_warn: None,
    }
}

fn build_continue_action(
    opener_label: &str,
    cohort: &CardCohort,
    place: &CardPlace,
    team_load: &TeamSeatLoadState,
) -> TargetAction {
    let status = continue_status_for(cohort, place, team_load);
    let (label, right, muted) = match &status {
        ContinueStatus::LaneNotWorktree { instance, .. } => (
            format!("Continue {instance}"),
            "lane not a worktree".to_owned(),
            true,
        ),
        ContinueStatus::Loading { instance, .. } => (
            format!("Continue {instance}"),
            "checking seats…".to_owned(),
            true,
        ),
        ContinueStatus::TeamNotDefined { instance, .. } => (
            format!("Continue {instance}"),
            "team not defined".to_owned(),
            true,
        ),
        ContinueStatus::TeamLoadFailed { instance, .. } => (
            format!("Continue {instance}"),
            "team unavailable".to_owned(),
            true,
        ),
        ContinueStatus::AllLive { instance } => (
            format!("Continue {instance}"),
            "every seat live".to_owned(),
            true,
        ),
        ContinueStatus::NoRoles { instance, .. } => (
            format!("Continue {instance}"),
            "no named roles".to_owned(),
            true,
        ),
        ContinueStatus::Available {
            instance,
            live,
            total,
            ..
        } => (
            format!("Continue {instance}"),
            format!("{live} of {total} seats live"),
            false,
        ),
    };

    let (for_label, for_muted_suffix, footer_command, footer_hint, invoke, details_body) =
        match status {
            ContinueStatus::Available {
                team,
                lane,
                live_seats,
                closed_seats,
                ..
            } => {
                let first = ContinueSeatStep::new(&team, &closed_seats[0], &lane);
                let remaining = closed_seats.len().saturating_sub(1);
                let cmd = command_line(&first.resume_args);
                let stripped = cmd.strip_prefix("rimz ").unwrap_or(&cmd).to_owned();
                let suffix = (remaining > 0).then(|| format!("+{remaining} more"));
                let footer = FooterCommand {
                    text: format!("$ {cmd}"),
                    prompt: None,
                    muted_suffix: suffix.clone(),
                    enabled: true,
                };
                let steps = closed_seats
                    .iter()
                    .map(|role| ContinueSeatStep::new(&team, role, &lane))
                    .collect();
                let plan = ContinuePlan::new(
                    team.clone(),
                    lane.clone(),
                    opener_label.to_owned(),
                    steps,
                    live_seats,
                );
                let pending = PendingLaunch::continue_seats(
                    plan,
                    LaunchingSummary::for_continue(team.clone(), lane.clone()),
                );
                let body = format!(
                    "Resumes {team}'s closed seats in {lane} from their saved sessions, or starts a seat fresh when it has nothing to resume, each in its own background tab. Live seats stay as they are. Sends no prompt."
                );
                (
                    Some(stripped),
                    suffix,
                    footer,
                    Some("continue"),
                    CardActionInvoke::ContinueTeam(pending),
                    body,
                )
            }
            ContinueStatus::AllLive { instance } => (
                None,
                None,
                disabled_footer(),
                None,
                CardActionInvoke::Muted(format!(
                    "every {instance} seat is live; nothing to reopen"
                )),
                format!("Every seat of {instance} is already live. Nothing needs to be reopened."),
            ),
            ContinueStatus::NoRoles { instance, team } => (
                None,
                None,
                disabled_footer(),
                None,
                CardActionInvoke::Muted(format!(
                    "{instance} has no named roles; Continue reopens seats by role"
                )),
                format!(
                    "Team {team} declares no roles, so no command names one seat of {instance}. Continue reopens seats by role."
                ),
            ),
            ContinueStatus::LaneNotWorktree {
                instance,
                in_room_checkout,
            } => {
                let notice = if in_room_checkout {
                    format!("{instance} runs in the room checkout; reopen its seats from CLOSED")
                } else {
                    format!("{instance}'s lane is not a worktree; Continue needs a worktree lane")
                };
                let body = if in_room_checkout {
                    format!("{instance} runs in the room checkout; reopen its seats from CLOSED.")
                } else {
                    format!(
                        "{instance}'s lane is not a RimZ worktree. Continue needs a worktree lane."
                    )
                };
                (
                    None,
                    None,
                    disabled_footer(),
                    None,
                    CardActionInvoke::Muted(notice),
                    body,
                )
            }
            ContinueStatus::Loading { instance, team } => (
                None,
                None,
                disabled_footer(),
                None,
                CardActionInvoke::Muted(format!("still checking {instance} seats; wait a moment")),
                format!(
                    "Loading {team}'s team definition to check which seats of {instance} are closed."
                ),
            ),
            ContinueStatus::TeamNotDefined { instance, team } => (
                None,
                None,
                disabled_footer(),
                None,
                CardActionInvoke::Muted(format!(
                    "team {team} is not defined for this room; cannot continue {instance}"
                )),
                format!("Team {team} is not defined in this room's trusted configuration."),
            ),
            ContinueStatus::TeamLoadFailed { team, error, .. } => (
                None,
                None,
                disabled_footer(),
                None,
                CardActionInvoke::Muted(format!("could not load team {team}: {error}")),
                format!("Could not load team {team}: {error}"),
            ),
        };

    TargetAction {
        kind: TargetActionKind::Continue,
        in_actions: true,
        details_title: label.clone(),
        label,
        right,
        muted,
        footer_hint,
        for_label,
        for_muted_suffix,
        invoke,
        footer_command,
        details_body,
        details_warn: None,
    }
}

fn disabled_footer() -> FooterCommand {
    FooterCommand {
        text: "nothing to run".to_owned(),
        prompt: None,
        muted_suffix: None,
        enabled: false,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "constructs one TargetAction entry shared by ACTIONS and > FOR"
)]
fn command_target_action(
    kind: TargetActionKind,
    in_actions: bool,
    label: &str,
    right: String,
    footer_hint: Option<&'static str>,
    for_label: &str,
    action: Action,
    details_body: String,
    details_warn: Option<&'static str>,
) -> TargetAction {
    let footer_command = FooterCommand::from_action(&action, true);
    TargetAction {
        kind,
        in_actions,
        details_title: label.to_owned(),
        label: label.to_owned(),
        right,
        muted: false,
        footer_hint,
        for_label: Some(for_label.to_owned()),
        for_muted_suffix: None,
        invoke: CardActionInvoke::RunAction(action),
        footer_command,
        details_body,
        details_warn,
    }
}

fn build_reopen_action(row: &ClosedRow, label: &str) -> TargetAction {
    let mute = row.mute();
    let action = row.reopen_action();
    let right = if let Some(mute) = mute {
        mute.footer_hint().to_owned()
    } else if row.is_child() {
        match row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
            Some(parent) => format!("in {parent}'s zone"),
            None => "in its parent's zone".to_owned(),
        }
    } else if let Some(note) = row.solo_list_note() {
        note.strip_prefix("reopens ").unwrap_or(note).to_owned()
    } else if let (Some(team), Some(role)) = (
        row.agent.team.as_deref().filter(|s| !s.is_empty()),
        row.agent.role.as_deref().filter(|s| !s.is_empty()),
    ) {
        match row.agent.worktree.as_deref().filter(|s| !s.is_empty()) {
            Some(wt) => format!("{team}.{role} in {wt}"),
            None => format!("{team}.{role}"),
        }
    } else {
        "in a new tab".to_owned()
    };
    let for_label = if mute.is_some() {
        None
    } else {
        match &row.agent.reopen {
            Reopen::Session { .. } => Some("agents resume".to_owned()),
            Reopen::TeamSeat { .. } => {
                let cmd = command_line(&action.args);
                Some(cmd.strip_prefix("rimz ").unwrap_or(&cmd).to_owned())
            }
        }
    };
    let footer_command = FooterCommand::from_action(&action, mute.is_none());
    let footer_hint = mute.is_none().then_some("reopen");
    let invoke = match mute {
        Some(mute) => CardActionInvoke::Muted(mute.notice(label)),
        None => CardActionInvoke::ContinueTeam(reopen_pending_launch(row, label.to_owned())),
    };
    let display = row.display_with_label(label);
    let details_body = match mute {
        Some(mute) => mute.details_body(row),
        None if row.is_child() => match row.agent.parent.as_deref().filter(|s| !s.is_empty()) {
            Some(parent) => {
                format!("Reopens {display} in {parent}'s subagent zone and focuses it.")
            }
            None => format!("Reopens {display} in its parent's subagent zone and focuses it."),
        },
        None if let Some(clause) = row.solo_clause() => format!(
            "Reopens {display}'s saved session as a solo agent ({clause}) in a new tab and takes you there."
        ),
        None => format!("Reopens {display}'s saved session in a new tab and takes you there."),
    };
    TargetAction {
        kind: TargetActionKind::Reopen,
        in_actions: true,
        label: "Reopen".to_owned(),
        right,
        muted: mute.is_some(),
        footer_hint,
        for_label,
        for_muted_suffix: None,
        invoke,
        footer_command,
        details_title: "Reopen".to_owned(),
        details_body,
        details_warn: None,
    }
}

pub(super) fn target_actions(
    target: &ActionTarget,
    team_load: &TeamSeatLoadState,
) -> Vec<TargetAction> {
    let mut actions = Vec::new();
    match target {
        ActionTarget::Closed {
            row,
            label,
            place,
            cohort,
        } => {
            let display = row.display_with_label(label);
            actions.push(build_reopen_action(row, label));
            if let Some(cohort) = cohort {
                actions.push(build_continue_action(&display, cohort, place, team_load));
            }
            if !row.is_child() && !matches!(row.agent.blocked, Some(ClosedBlock::WorktreeGone)) {
                actions.push(build_new_here_action(target));
            }
            let session_ref = format!("@{}", row.agent.session);
            actions.push(command_target_action(
                TargetActionKind::Show,
                true,
                "Show",
                "shown here".to_owned(),
                Some("show output"),
                "agents show",
                Action {
                    args: vec!["agents".into(), "show".into(), session_ref.clone()],
                    effect: Effect::Show,
                },
                format!(
                    "Shows {display}'s status, asks and its last six turns here; esc returns to the actions."
                ),
                None,
            ));
            actions.push(command_target_action(
                TargetActionKind::Logs,
                true,
                "Logs",
                "last 40 entries".to_owned(),
                Some("show output"),
                "agents logs -n 40",
                Action {
                    args: vec![
                        "agents".into(),
                        "logs".into(),
                        session_ref,
                        "-n".into(),
                        "40".into(),
                    ],
                    effect: Effect::Show,
                },
                format!(
                    "Shows {display}'s last 40 transcript entries here; esc returns to the actions."
                ),
                None,
            ));
        }
        ActionTarget::RowlessGroup(_) => {
            actions.push(build_new_here_action(target));
            if let Some(cohort) = target.cohort() {
                actions.push(build_continue_action(
                    &target.input_label(),
                    &cohort,
                    target.place(),
                    team_load,
                ));
            }
        }
        ActionTarget::LiveCard { card, label } => {
            let focus_right = if card.agent && !card.worktree.is_empty() {
                format!("#{}", card.worktree)
            } else {
                card.pane
                    .as_ref()
                    .map_or_else(String::new, ToString::to_string)
            };
            actions.push(command_target_action(
                TargetActionKind::GoToPane,
                true,
                "Go to pane",
                focus_right,
                Some("go to pane"),
                "pane focus",
                Action {
                    args: vec![
                        "pane".into(),
                        "focus".into(),
                        card.focus_target().to_owned(),
                    ],
                    effect: Effect::Act,
                },
                format!("Focuses {label}'s pane and closes the palette."),
                None,
            ));
            actions.push(build_new_here_action(target));
            if card.agent {
                if let Some(cohort) = card.cohort.as_ref() {
                    actions.push(build_continue_action(label, cohort, &card.place, team_load));
                }
                if let Some(ask_id) = card.plan_ask_id.clone() {
                    actions.push(TargetAction {
                        kind: TargetActionKind::AskPlan,
                        in_actions: true,
                        label: "Plan".to_owned(),
                        right: "full plan".to_owned(),
                        muted: false,
                        footer_hint: Some("show plan"),
                        for_label: None,
                        for_muted_suffix: None,
                        invoke: CardActionInvoke::ShowAskPlan {
                            agent_id: card.id.clone(),
                            ask_id,
                        },
                        footer_command: FooterCommand {
                            text: format!("shows {label}'s full plan here"),
                            prompt: None,
                            muted_suffix: None,
                            enabled: false,
                        },
                        details_title: "Plan".to_owned(),
                        details_body: format!(
                            "Shows {label}'s full plan from the transcript here; esc returns to the actions."
                        ),
                        details_warn: None,
                    });
                }
                actions.push(command_target_action(
                    TargetActionKind::Show,
                    true,
                    "Show",
                    "shown here".to_owned(),
                    Some("show output"),
                    "agents show",
                    Action {
                        args: vec!["agents".into(), "show".into(), card.target.clone()],
                        effect: Effect::Show,
                    },
                    format!(
                        "Shows {label}'s status, asks and its last six turns here; esc returns to the actions."
                    ),
                    None,
                ));
                actions.push(command_target_action(
                    TargetActionKind::Logs,
                    true,
                    "Logs",
                    "last 40 entries".to_owned(),
                    Some("show output"),
                    "agents logs -n 40",
                    Action {
                        args: vec![
                            "agents".into(),
                            "logs".into(),
                            card.target.clone(),
                            "-n".into(),
                            "40".into(),
                        ],
                        effect: Effect::Show,
                    },
                    format!(
                        "Shows {label}'s last 40 transcript entries here; esc returns to the actions."
                    ),
                    None,
                ));
                if card.compact {
                    let right = card
                        .context_percent
                        .map_or_else(String::new, |pct| format!("context {pct}%"));
                    actions.push(command_target_action(
                        TargetActionKind::Compact,
                        true,
                        "Compact",
                        right,
                        Some("compact"),
                        "agents compact",
                        Action {
                            args: vec!["agents".into(), "compact".into(), card.target.clone()],
                            effect: Effect::Act,
                        },
                        format!(
                            "Compacts {label}'s context at its next turn boundary, or now if it is idle."
                        ),
                        None,
                    ));
                }
                actions.push(command_target_action(
                    TargetActionKind::Restart,
                    true,
                    "Restart",
                    "same session, same pane".to_owned(),
                    Some("restart"),
                    "agents restart",
                    Action {
                        args: vec!["agents".into(), "restart".into(), card.target.clone()],
                        effect: Effect::Act,
                    },
                    format!(
                        "Replaces {label}'s process in its pane and resumes the same provider session when it can, else starts fresh."
                    ),
                    None,
                ));
                let stop_body = if card.resumable {
                    format!(
                        "Stops {label} and its children and closes its pane. Its session stays resumable: it moves to CLOSED, where ⏎ reopens it."
                    )
                } else {
                    format!("Stops {label} and its children and closes its pane.")
                };
                let stop_warn =
                    (!card.resumable).then_some("no saved conversation: it cannot be reopened");
                actions.push(command_target_action(
                    TargetActionKind::Stop,
                    true,
                    "Stop",
                    "closes its pane".to_owned(),
                    Some("stop"),
                    "agents stop",
                    Action {
                        args: vec!["agents".into(), "stop".into(), card.target.clone()],
                        effect: Effect::Act,
                    },
                    stop_body,
                    stop_warn,
                ));
            }
            actions.push(command_target_action(
                TargetActionKind::PaneCapture,
                false,
                "Capture pane",
                String::new(),
                Some("show output"),
                "pane capture",
                Action {
                    args: vec!["pane".into(), "capture".into(), card.target.clone()],
                    effect: Effect::Show,
                },
                format!("Shows {label}'s pane contents here; esc returns to the actions."),
                None,
            ));
        }
    }
    actions
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardActionsState {
    pub(super) target: ActionTarget,
    pub(super) selected: usize,
    pub(super) scroll: usize,
    pub(super) team_load: TeamSeatLoadState,
}

impl CardActionsState {
    pub(super) fn open(target: ActionTarget) -> Self {
        let team_load = match target.cohort() {
            Some(cohort) => TeamSeatLoadState::Loading { team: cohort.team },
            None => TeamSeatLoadState::NotNeeded,
        };
        Self {
            target,
            selected: 0,
            scroll: 0,
            team_load,
        }
    }

    pub(super) fn input_label(&self) -> String {
        self.target.input_label()
    }

    pub(super) fn header_label(&self) -> String {
        self.target.header_label()
    }

    fn actions(&self) -> Vec<TargetAction> {
        target_actions(&self.target, &self.team_load)
            .into_iter()
            .filter(|action| action.in_actions)
            .collect()
    }

    pub(super) fn row_count(&self) -> usize {
        self.actions().len()
    }

    pub(super) fn selected_action(&self) -> Option<TargetAction> {
        let actions = self.actions();
        actions.get(self.selected).cloned()
    }

    pub(super) fn pending_team(&self) -> Option<&str> {
        match &self.team_load {
            TeamSeatLoadState::Loading { team } => Some(team.as_str()),
            _ => None,
        }
    }

    fn reselect_kind(&mut self, previous: Option<TargetActionKind>) {
        let actions = self.actions();
        if actions.is_empty() {
            self.selected = 0;
        } else if let Some(kind) = previous
            && let Some(pos) = actions.iter().position(|action| action.kind == kind)
        {
            self.selected = pos;
        } else {
            self.selected = self.selected.min(actions.len() - 1);
        }
    }

    pub(super) fn update_target(&mut self, updated: ActionTarget) {
        let previous = self.selected_action().map(|action| action.kind);
        let old_team = self.target.cohort().map(|cohort| cohort.team);
        let new_team = updated.cohort().map(|cohort| cohort.team);
        match new_team {
            Some(team)
                if old_team.as_deref() != Some(team.as_str())
                    || matches!(self.team_load, TeamSeatLoadState::NotNeeded) =>
            {
                self.team_load = TeamSeatLoadState::Loading { team };
            }
            Some(_) => {}
            None => {
                self.team_load = TeamSeatLoadState::NotNeeded;
            }
        }
        self.target = updated;
        self.reselect_kind(previous);
    }

    pub(super) fn apply_load(&mut self, team: &str, outcome: TeamSeatLoadOutcome) -> bool {
        let expected = self.target.cohort().map(|cohort| cohort.team);
        if expected.as_deref() != Some(team) {
            return false;
        }
        let next = match outcome {
            TeamSeatLoadOutcome::Loaded(seats) => TeamSeatLoadState::Loaded(seats),
            TeamSeatLoadOutcome::NotDefined => TeamSeatLoadState::NotDefined,
            TeamSeatLoadOutcome::Failed(error) => TeamSeatLoadState::Failed(error),
        };
        if self.team_load == next {
            return false;
        }
        let previous = self.selected_action().map(|action| action.kind);
        self.team_load = next;
        self.reselect_kind(previous);
        true
    }

    pub(super) fn seat_statuses(&self) -> Option<Vec<SeatStatus>> {
        let cohort = self.target.cohort()?;
        let TeamSeatLoadState::Loaded(seats) = &self.team_load else {
            return None;
        };
        Some(cohort.seat_statuses(&seats.keys()))
    }

    pub(super) fn continue_status(&self) -> Option<ContinueStatus> {
        let cohort = self.target.cohort()?;
        Some(continue_status_for(
            &cohort,
            self.target.place(),
            &self.team_load,
        ))
    }

    pub(super) fn select_kind(&mut self, kind: TargetActionKind) -> bool {
        let actions = self.actions();
        let Some(pos) = actions.iter().position(|action| action.kind == kind) else {
            return false;
        };
        self.selected = pos;
        true
    }

    pub(super) fn rows(&self) -> Vec<CardActionRow> {
        self.actions()
            .into_iter()
            .map(|action| CardActionRow {
                kind: action.kind,
                label: action.label,
                right: action.right,
                muted: action.muted,
            })
            .collect()
    }

    pub(super) fn footer_command(&self) -> FooterCommand {
        self.selected_action()
            .map_or_else(disabled_footer, |action| action.footer_command)
    }

    pub(super) fn selected_footer_hint(&self) -> Option<&'static str> {
        self.selected_action().and_then(|action| action.footer_hint)
    }

    pub(super) fn invoke_selected(&self) -> Option<CardActionInvoke> {
        self.selected_action().map(|action| action.invoke)
    }

    pub(super) fn cohort_strip_text(&self) -> String {
        if let Some(cohort) = self.target.cohort() {
            let instance = cohort.instance_label();
            return match &self.team_load {
                TeamSeatLoadState::Loaded(seats) => {
                    let statuses = cohort.seat_statuses(&seats.keys());
                    let closed_names: Vec<&str> = statuses
                        .iter()
                        .filter(|seat| !seat.live)
                        .map(|seat| seat.name.as_str())
                        .collect();
                    if closed_names.is_empty() {
                        format!("{instance} · every seat live")
                    } else {
                        format!("{instance} · {} closed", closed_names.join(", "))
                    }
                }
                TeamSeatLoadState::Loading { .. } => format!("{instance} · checking seats…"),
                TeamSeatLoadState::NotDefined => format!("{instance} · team not defined"),
                TeamSeatLoadState::Failed(_) => format!("{instance} · team unavailable"),
                TeamSeatLoadState::NotNeeded => instance,
            };
        }
        self.target.place().right_label()
    }
}

pub(super) struct TeamSeatLoader {
    rx: Option<(String, mpsc::Receiver<TeamSeatLoadOutcome>)>,
}

impl TeamSeatLoader {
    pub(super) fn new() -> Self {
        Self { rx: None }
    }

    pub(super) fn ensure_started(&mut self, project_root: PathBuf, team: &str) {
        if self.rx.as_ref().is_some_and(|(active, _)| active == team) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let req_team = team.to_owned();
        self.rx = Some((req_team.clone(), rx));
        let _ = std::thread::Builder::new()
            .name("rimz-palette-team-seats".to_owned())
            .spawn(move || {
                let _ = tx.send(load_team_seats(&project_root, &req_team));
            });
    }

    pub(super) fn poll(&mut self) -> Option<(String, TeamSeatLoadOutcome)> {
        let (team, rx) = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(outcome) => {
                let team = team.clone();
                self.rx = None;
                Some((team, outcome))
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let team = team.clone();
                self.rx = None;
                Some((
                    team,
                    TeamSeatLoadOutcome::Failed("loader exited".to_owned()),
                ))
            }
        }
    }

    pub(super) fn cancel(&mut self) {
        self.rx = None;
    }

    pub(super) fn is_busy(&self) -> bool {
        self.rx.is_some()
    }
}

pub(super) fn classify_card_place(
    snapshot: &SidebarSnapshot,
    fallback_root: Option<&Path>,
    group: Option<&SidebarWorktreeGroup>,
    lane: Option<&Lane>,
    checkout: Option<&Path>,
) -> CardPlace {
    let Some(checkout) = checkout.filter(|path| !path.as_os_str().is_empty()) else {
        return CardPlace::Unknown;
    };
    let norm_checkout = normalize_path_lexical(checkout);

    let mut matched_worktree: Option<(usize, &PathBuf, &String)> = None;
    for (wt_root, wt_name) in &snapshot.worktree_channels {
        let norm_wt = normalize_path_lexical(wt_root);
        if norm_checkout == norm_wt || norm_checkout.starts_with(&norm_wt) {
            let depth = norm_wt.components().count();
            if matched_worktree.is_none_or(|(best, _, _)| depth > best) {
                matched_worktree = Some((depth, wt_root, wt_name));
            }
        }
    }
    if let Some((_, wt_root, wt_name)) = matched_worktree {
        return CardPlace::Worktree {
            name: wt_name.clone(),
            path: wt_root.clone(),
        };
    }

    let project_root = snapshot.project_root.as_deref().or(fallback_root);
    let is_room_checkout = project_root.is_some_and(|root| same_path(&norm_checkout, root))
        || lane.is_some_and(Lane::is_trunk)
        || group.is_some_and(|g| g.root_lane);
    if is_room_checkout {
        let root_path = project_root.unwrap_or(checkout);
        return CardPlace::RoomCheckout {
            name: root_checkout_name(root_path),
            path: root_path.to_path_buf(),
        };
    }

    if let Some(lane) = lane
        && lane.name().is_none()
        && let Some(pin) = lane.pin_name()
    {
        let path = if lane.path().is_empty() {
            checkout.to_path_buf()
        } else {
            PathBuf::from(lane.path())
        };
        return CardPlace::Worktree {
            name: pin.to_string(),
            path,
        };
    }

    CardPlace::other_checkout(checkout.to_path_buf())
}

fn cohort_member_counts(
    member: &AgentState,
    paned_row_ids: &HashSet<&str>,
    now: Timestamp,
) -> bool {
    if member.session_over() {
        return false;
    }
    member.pane.is_some()
        || paned_row_ids.contains(member.agent_id.as_str())
        || member.is_starting(now)
}

pub(super) fn extract_card_cohort(
    agent: Option<&AgentState>,
    row: &SidebarRow,
    cohorts: &[TeamCohort<'_>],
    paned_row_ids: &HashSet<&str>,
    now: Timestamp,
) -> Option<CardCohort> {
    if let Some(agent) = agent {
        let instance = agent.team_instance()?;
        let team = instance.team().to_owned();
        let lane = instance.lane().map(ToString::to_string);
        let lone = [agent];
        let members = cohorts
            .iter()
            .find(|cohort| cohort.instance == instance || cohort.contains(agent))
            .map_or(&lone[..], |cohort| &cohort.members);
        let mut live_roles = Vec::new();
        let mut live_ordinals = Vec::new();
        let mut live_count = 0usize;
        for member in members {
            if !cohort_member_counts(member, paned_row_ids, now) {
                continue;
            }
            live_count += 1;
            if let Some(role) = member.role.as_deref() {
                if !live_roles.iter().any(|existing| existing == role) {
                    live_roles.push(role.to_owned());
                }
            } else if let Some(ordinal) = member.launch_ordinal
                && !live_ordinals.contains(&ordinal)
            {
                live_ordinals.push(ordinal);
            }
        }
        return Some(CardCohort {
            team,
            lane,
            live_roles,
            live_ordinals,
            live_count,
        });
    }
    let team = row.as_agent().and_then(|card| card.team.as_deref())?;
    let lane = row
        .lane
        .as_ref()
        .and_then(|l| l.pin_name().map(|name| name.to_string()));
    Some(CardCohort {
        team: team.to_owned(),
        lane,
        live_roles: Vec::new(),
        live_ordinals: Vec::new(),
        live_count: 1,
    })
}

pub(super) fn load_team_seats(project_root: &Path, team_name: &str) -> TeamSeatLoadOutcome {
    let machine = match MachineConfig::load() {
        Ok(config) => config,
        Err(error) => return TeamSeatLoadOutcome::Failed(error.to_string()),
    };
    let effective = match effective::load(&machine, project_root) {
        Ok(loaded) => loaded,
        Err(error) => return TeamSeatLoadOutcome::Failed(error.to_string()),
    };
    let Some(team) = effective.teams.0.get(team_name) else {
        return TeamSeatLoadOutcome::NotDefined;
    };
    match resolve_team_seat_specs(
        team_name,
        team,
        &effective.teams,
        &effective.profiles,
        &machine.agents.commands,
    ) {
        Ok(specs) => {
            let roles: Vec<String> = specs
                .iter()
                .filter(|seat| seat.is_role())
                .map(|seat| seat.role.clone())
                .collect();
            if !roles.is_empty() {
                TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(roles))
            } else {
                TeamSeatLoadOutcome::Loaded(TeamSeats::Cells(
                    specs.into_iter().map(|seat| seat.role).collect(),
                ))
            }
        }
        Err(error) => TeamSeatLoadOutcome::Failed(error),
    }
}
