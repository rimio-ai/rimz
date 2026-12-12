use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};

use rimz::address::TeamCohort;
use rimz::agents::AgentState;
use rimz::config::{MachineConfig, effective};
use rimz::harness::spec::resolve_team;
use rimz::ids::Lane;
use rimz::store::snapshot::{SidebarRow, SidebarSnapshot, SidebarWorktreeGroup};
use rimz::utils::path::normalize_path_lexical;

use super::launch::{
    ContinuePlan, ContinueSeatStep, PendingLaunch, layout_seat_label, root_checkout_name, same_path,
};
use super::model::{Candidate, FooterCommand, InputMode, command_line};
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
    },
}

impl CardPlace {
    pub(super) fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown)
    }

    pub(super) fn is_room_checkout(&self) -> bool {
        matches!(self, Self::RoomCheckout { .. })
    }

    pub(super) fn right_label(&self) -> String {
        match self {
            Self::Worktree { name, .. } => format!("{name} · worktree"),
            Self::RoomCheckout { name, .. } => format!("{name} · room checkout"),
            Self::OtherCheckout { path } => format!("{} · checkout", root_checkout_name(path)),
            Self::Unknown => "checkout not published".to_owned(),
        }
    }

    pub(super) fn footer_where(&self) -> Option<String> {
        match self {
            Self::Worktree { name, .. } | Self::RoomCheckout { name, .. } => Some(name.clone()),
            Self::OtherCheckout { path } => Some(root_checkout_name(path)),
            Self::Unknown => None,
        }
    }

    pub(super) fn new_query_seed(&self) -> Option<String> {
        match self {
            Self::Worktree { name, .. } => Some(format!("+ -w {}", quote_word(name))),
            Self::RoomCheckout { .. } => Some("+".to_owned()),
            Self::OtherCheckout { path } => Some(format!(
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

    pub(super) fn seat_statuses(&self, seats: &TeamSeats) -> Vec<SeatStatus> {
        match seats {
            TeamSeats::Roles(roles) => roles
                .iter()
                .map(|role| SeatStatus {
                    name: role.clone(),
                    live: self.live_roles.iter().any(|live| live == role),
                })
                .collect(),
            TeamSeats::Cells(cells) => cells
                .iter()
                .enumerate()
                .map(|(idx, name)| {
                    let live = if self.live_ordinals.is_empty() {
                        idx < self.live_count
                    } else {
                        self.live_ordinals.contains(&(idx as u32))
                    };
                    SeatStatus {
                        name: name.clone(),
                        live,
                    }
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TeamSeats {
    Roles(Vec<String>),
    Cells(Vec<String>),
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
    pub(super) label: String,
    pub(super) right: String,
    pub(super) muted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContinueStatus {
    NotTeamSeat,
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
pub(super) enum CardActionInvoke {
    SeedNew(CardPlace),
    ContinueTeam(PendingLaunch),
    Muted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CardActionsState {
    pub(super) card: Candidate,
    pub(super) selected: usize,
    pub(super) return_input_mode: InputMode,
    pub(super) team_load: TeamSeatLoadState,
}

impl CardActionsState {
    pub(super) fn open(card: Candidate, return_input_mode: InputMode) -> Self {
        let team_load = match card.cohort.as_ref() {
            Some(cohort) => TeamSeatLoadState::Loading {
                team: cohort.team.clone(),
            },
            None => TeamSeatLoadState::NotNeeded,
        };
        Self {
            card,
            selected: 0,
            return_input_mode,
            team_load,
        }
    }

    pub(super) const fn row_count(&self) -> usize {
        2
    }

    pub(super) fn pending_team(&self) -> Option<&str> {
        match &self.team_load {
            TeamSeatLoadState::Loading { team } => Some(team.as_str()),
            _ => None,
        }
    }

    pub(super) fn update_card(&mut self, updated: Candidate) {
        let old_team = self.card.cohort.as_ref().map(|cohort| cohort.team.as_str());
        let new_team = updated.cohort.as_ref().map(|cohort| cohort.team.as_str());
        match new_team {
            Some(team)
                if old_team != Some(team)
                    || matches!(self.team_load, TeamSeatLoadState::NotNeeded) =>
            {
                self.team_load = TeamSeatLoadState::Loading {
                    team: team.to_owned(),
                };
            }
            Some(_) => {}
            None => {
                self.team_load = TeamSeatLoadState::NotNeeded;
            }
        }
        self.card = updated;
    }

    pub(super) fn apply_load(&mut self, team: &str, outcome: TeamSeatLoadOutcome) -> bool {
        let expected = self.card.cohort.as_ref().map(|cohort| cohort.team.as_str());
        if expected != Some(team) {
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
        self.team_load = next;
        true
    }

    pub(super) fn seat_statuses(&self) -> Option<Vec<SeatStatus>> {
        let cohort = self.card.cohort.as_ref()?;
        let TeamSeatLoadState::Loaded(seats) = &self.team_load else {
            return None;
        };
        Some(cohort.seat_statuses(seats))
    }

    pub(super) fn continue_status(&self) -> ContinueStatus {
        let Some(cohort) = self.card.cohort.as_ref() else {
            return ContinueStatus::NotTeamSeat;
        };
        let instance = cohort.instance_label();
        let Some(lane) = cohort.worktree_lane(&self.card.place) else {
            return ContinueStatus::LaneNotWorktree {
                instance,
                in_room_checkout: self.card.place.is_room_checkout(),
            };
        };
        match &self.team_load {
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
                let statuses = cohort.seat_statuses(seats);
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

    pub(super) fn rows(&self) -> [CardActionRow; 2] {
        let new_here = CardActionRow {
            label: "New agent here".to_owned(),
            right: self.card.place.right_label(),
            muted: !self.card.place.is_known(),
        };
        let continue_row = match self.continue_status() {
            ContinueStatus::NotTeamSeat => CardActionRow {
                label: "Continue its cohort".to_owned(),
                right: "not a team seat".to_owned(),
                muted: true,
            },
            ContinueStatus::LaneNotWorktree { instance, .. } => CardActionRow {
                label: format!("Continue {instance}"),
                right: "lane not a worktree".to_owned(),
                muted: true,
            },
            ContinueStatus::Loading { instance, .. } => CardActionRow {
                label: format!("Continue {instance}"),
                right: "checking seats…".to_owned(),
                muted: true,
            },
            ContinueStatus::TeamNotDefined { instance, .. } => CardActionRow {
                label: format!("Continue {instance}"),
                right: "team not defined".to_owned(),
                muted: true,
            },
            ContinueStatus::TeamLoadFailed { instance, .. } => CardActionRow {
                label: format!("Continue {instance}"),
                right: "team unavailable".to_owned(),
                muted: true,
            },
            ContinueStatus::AllLive { instance } => CardActionRow {
                label: format!("Continue {instance}"),
                right: "every seat live".to_owned(),
                muted: true,
            },
            ContinueStatus::NoRoles { instance, .. } => CardActionRow {
                label: format!("Continue {instance}"),
                right: "no named roles".to_owned(),
                muted: true,
            },
            ContinueStatus::Available {
                instance,
                live,
                total,
                ..
            } => CardActionRow {
                label: format!("Continue {instance}"),
                right: format!("{live} of {total} seats live"),
                muted: false,
            },
        };
        [new_here, continue_row]
    }

    pub(super) fn footer_command(&self) -> FooterCommand {
        if self.selected == 0 {
            return match self.card.place.footer_where() {
                Some(place) => FooterCommand {
                    text: format!("opens New in {place}"),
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
        }
        match self.continue_status() {
            ContinueStatus::Available {
                team,
                lane,
                closed_seats,
                ..
            } => {
                let first = ContinueSeatStep::new(&team, &closed_seats[0], &lane);
                let remaining = closed_seats.len().saturating_sub(1);
                FooterCommand {
                    text: format!("$ {}", command_line(&first.resume_args)),
                    prompt: None,
                    muted_suffix: (remaining > 0).then(|| format!("+{remaining} more")),
                    enabled: true,
                }
            }
            _ => FooterCommand {
                text: "nothing to run".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            },
        }
    }

    pub(super) fn selected_footer_hint(&self) -> Option<&'static str> {
        if self.selected == 0 {
            self.card.place.is_known().then_some("open")
        } else {
            matches!(self.continue_status(), ContinueStatus::Available { .. }).then_some("continue")
        }
    }

    pub(super) fn invoke_selected(&self) -> CardActionInvoke {
        if self.selected == 0 {
            return if self.card.place.is_known() {
                CardActionInvoke::SeedNew(self.card.place.clone())
            } else {
                CardActionInvoke::Muted(format!(
                    "{}'s checkout is not known; launch from New",
                    self.card.label
                ))
            };
        }
        match self.continue_status() {
            ContinueStatus::Available {
                team,
                lane,
                live_seats,
                closed_seats,
                ..
            } => {
                let steps = closed_seats
                    .iter()
                    .map(|role| ContinueSeatStep::new(&team, role, &lane))
                    .collect();
                let plan = ContinuePlan::new(
                    team.clone(),
                    lane.clone(),
                    self.card.label.clone(),
                    steps,
                    live_seats,
                );
                CardActionInvoke::ContinueTeam(PendingLaunch::continue_seats(
                    plan,
                    LaunchingSummary::for_continue(team, lane),
                ))
            }
            ContinueStatus::NotTeamSeat => CardActionInvoke::Muted(format!(
                "{} is not a team seat; nothing to continue",
                self.card.label
            )),
            ContinueStatus::AllLive { instance } => {
                CardActionInvoke::Muted(format!("every {instance} seat is live; nothing to reopen"))
            }
            ContinueStatus::NoRoles { instance, .. } => CardActionInvoke::Muted(format!(
                "{instance} has no named roles; Continue reopens seats by role"
            )),
            ContinueStatus::LaneNotWorktree {
                instance,
                in_room_checkout,
            } => {
                let text = if in_room_checkout {
                    format!("{instance} runs in the room checkout; Continue needs a worktree lane")
                } else {
                    format!("{instance}'s lane is not a worktree; Continue needs a worktree lane")
                };
                CardActionInvoke::Muted(text)
            }
            ContinueStatus::Loading { instance, .. } => {
                CardActionInvoke::Muted(format!("still checking {instance} seats; wait a moment"))
            }
            ContinueStatus::TeamNotDefined { instance, team } => CardActionInvoke::Muted(format!(
                "team {team} is not defined for this room; cannot continue {instance}"
            )),
            ContinueStatus::TeamLoadFailed { team, error, .. } => {
                CardActionInvoke::Muted(format!("could not load team {team}: {error}"))
            }
        }
    }

    pub(super) fn details_title_and_body(&self) -> (String, String) {
        if self.selected == 0 {
            let body = match &self.card.place {
                CardPlace::Worktree { name, .. } => format!(
                    "Opens New with where set to {name}, the worktree {} works in. Nothing launches until you pick a profile and press ⏎.",
                    self.card.label
                ),
                CardPlace::RoomCheckout { name, .. } => format!(
                    "Opens New with where set to {name}, the room checkout {} works in. Nothing launches until you pick a profile and press ⏎.",
                    self.card.label
                ),
                CardPlace::OtherCheckout { path } => format!(
                    "Opens New with where set to {}, the checkout {} works in. Nothing launches until you pick a profile and press ⏎.",
                    root_checkout_name(path),
                    self.card.label
                ),
                CardPlace::Unknown => format!(
                    "{}'s checkout is not published in the room snapshot. Open New directly to choose where to launch.",
                    self.card.label
                ),
            };
            return ("New agent here".to_owned(), body);
        }
        let rows = self.rows();
        let title = rows[1].label.clone();
        let body = match self.continue_status() {
            ContinueStatus::Available { team, lane, .. } => format!(
                "Resumes {team}'s closed seats in {lane} from their saved sessions, or starts a seat fresh when it has nothing to resume, each in its own background tab. Live seats stay as they are. Sends no prompt."
            ),
            ContinueStatus::NotTeamSeat => format!(
                "{} is not a team seat; there is no team cohort to continue.",
                self.card.label
            ),
            ContinueStatus::AllLive { instance } => {
                format!("Every seat of {instance} is already live. Nothing needs to be reopened.")
            }
            ContinueStatus::NoRoles { instance, team } => format!(
                "Team {team} declares no roles, so no command names one seat of {instance}. Continue reopens seats by role."
            ),
            ContinueStatus::LaneNotWorktree {
                instance,
                in_room_checkout,
            } => {
                if in_room_checkout {
                    format!(
                        "{instance} runs in the room checkout, not a RimZ worktree. Continue needs a worktree lane."
                    )
                } else {
                    format!(
                        "{instance}'s lane is not a RimZ worktree. Continue needs a worktree lane."
                    )
                }
            }
            ContinueStatus::Loading { instance, team } => {
                format!(
                    "Loading {team}'s team definition to check which seats of {instance} are closed."
                )
            }
            ContinueStatus::TeamNotDefined { team, .. } => {
                format!("Team {team} is not defined in this room's trusted configuration.")
            }
            ContinueStatus::TeamLoadFailed { team, error, .. } => {
                format!("Could not load team {team}: {error}")
            }
        };
        (title, body)
    }

    pub(super) fn strip_text(&self) -> String {
        if let Some(cohort) = self.card.cohort.as_ref() {
            let instance = cohort.instance_label();
            return match &self.team_load {
                TeamSeatLoadState::Loaded(seats) => {
                    let statuses = cohort.seat_statuses(seats);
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
        self.card.place.right_label()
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

    CardPlace::OtherCheckout {
        path: checkout.to_path_buf(),
    }
}

pub(super) fn extract_card_cohort(
    agent: Option<&AgentState>,
    row: &SidebarRow,
    cohorts: &[TeamCohort<'_>],
) -> Option<CardCohort> {
    if let Some(agent) = agent {
        let instance = agent.team_instance()?;
        let team = instance.team().to_owned();
        let lane = instance.lane().map(ToString::to_string);
        if let Some(cohort) = cohorts
            .iter()
            .find(|cohort| cohort.instance == instance || cohort.contains(agent))
        {
            let mut live_roles = Vec::new();
            let mut live_ordinals = Vec::new();
            for member in &cohort.members {
                if let Some(role) = member.role.as_deref()
                    && !live_roles.iter().any(|existing| existing == role)
                {
                    live_roles.push(role.to_owned());
                }
                if let Some(ordinal) = member.launch_ordinal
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
                live_count: cohort.members.len(),
            });
        }
        let mut live_roles = Vec::new();
        if let Some(role) = agent.role.as_deref() {
            live_roles.push(role.to_owned());
        }
        let mut live_ordinals = Vec::new();
        if let Some(ordinal) = agent.launch_ordinal {
            live_ordinals.push(ordinal);
        }
        return Some(CardCohort {
            team,
            lane,
            live_roles,
            live_ordinals,
            live_count: usize::from(agent.ended_at.is_none()),
        });
    }
    let team = row.as_agent().and_then(|card| card.team.as_deref())?;
    let lane = row
        .lane
        .as_ref()
        .and_then(|l| l.pin_name().map(|name| name.to_string()))
        .or_else(|| row.channel.clone());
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
    if !team.roles.is_empty() {
        return TeamSeatLoadOutcome::Loaded(TeamSeats::Roles(
            team.roles
                .iter()
                .map(|binding| binding.role.clone())
                .collect(),
        ));
    }
    match resolve_team(
        team_name,
        &effective.teams,
        &effective.profiles,
        &machine.agents.commands,
    ) {
        Ok(layout) => {
            let cells = layout.agent_cells().map(layout_seat_label).collect();
            TeamSeatLoadOutcome::Loaded(TeamSeats::Cells(cells))
        }
        Err(error) => TeamSeatLoadOutcome::Failed(error.to_string()),
    }
}
