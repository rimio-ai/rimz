//! Team lifecycle reactions and stage transitions: subscription retirement and arming, lifecycle signals, locked board edits, owner delivery, and hand-off compaction; the typed `StageSignal` payload and `stage_flips`, the read side `rimz transcript` renders.
//!
//! A change to a stage flip or to what it queues also runs the live test
//! `backend::tmux::team_stage::flip_and_registration_rewake_reach_receiver_after_done`
//! (`tests/integration/backend/tmux/team_stage.rs`), which `gate` does not run: it runs
//! under the nextest `live` profile.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::{debug, warn};

use crate::Store;
use crate::agents::{AgentState, LifecycleSignal};
use crate::config::{DONE_STAGE, MachineConfig, Team};
use crate::ids::{AgentKind, AgentSessionId, EventId, MessageId, MuxName, PaneId, TeamInstanceId};
use crate::message::compact::{self, CompactErr, CompactOutcome, CompactRequest};
use crate::message::dispatch::{self, DispatchMode, DispatchOutcome, DispatchRequest};
use crate::store::event::{EventKind, SignalSource};
use crate::store::message::{
    AutoCompact, DeliveryGate, HarnessNotice, MessageBody, MessageRecord, MessageSender,
    MessageStatus, Premise,
};
use crate::store::snapshot::{SidebarSnapshot, find_agent};
use crate::store::writer::AgentLifecycleReceipt;
use crate::workspace::ResolvedWorkspace;

use super::assist_log::{self, Assist, AssistRecord};
use super::board::{BoardErr, LockedBoard, rewrite_board, stamp};
use super::run::report::ReportErr;
use super::run::{TeamReportOutcome, team_report_on_flip};
use super::schedule::signal::{fire_signal, lifecycle_signal, team_lifecycle_signals};
use super::schedule::{arm, catalog::TaskCatalog, pending::pending_waits_by_session, team};
use super::scratch::{parse_board_run, parse_board_stage};
use super::signal::Signal;

const STAGE_SIGNAL: &str = "team.stage";
const REWAKE_BY: &str = "rimz";

/// The `team.stage` signal payload one stage opening appends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSignal {
    pub team: String,
    pub instance: TeamInstanceId,
    pub to: String,
    /// The flipping role, `user`, or `rimz` for a registration re-wake.
    pub by: String,
    pub board: PathBuf,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl StageSignal {
    pub fn channel(&self) -> &str {
        self.instance.lane_text()
    }

    /// A registration re-wake reopens the current stage without a flip.
    fn is_rewake(&self) -> bool {
        self.by == REWAKE_BY
    }

    fn payload(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(payload)) => payload,
            // A struct of strings, a path, and a timestamp always serializes to an object.
            _ => unreachable!("stage signal serializes to a JSON object"),
        }
    }
}

/// Every stage flip in the workspace's active event log, oldest first.
/// Re-wakes are skipped; flips rotated into the event-log archive are not read.
pub fn stage_flips(store: &Store) -> Result<Vec<StageSignal>, crate::store::StoreErr> {
    let mut flips = store
        .read_events()?
        .iter()
        .filter_map(|event| match event.kind() {
            EventKind::Signal(signal) if signal.name.as_str() == STAGE_SIGNAL => {
                serde_json::from_value::<StageSignal>(Value::Object(signal.payload)).ok()
            }
            _ => None,
        })
        .filter(|stage| !stage.is_rewake())
        .collect::<Vec<_>>();
    flips.sort_by_key(|stage| stage.at);
    Ok(flips)
}

pub enum Flipper<'a> {
    Member {
        role: &'a str,
        agent: &'a AgentState,
        pane: Option<PaneId>,
    },
    User,
}

impl Flipper<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Member { role, .. } => role,
            Self::User => "user",
        }
    }

    fn agent_name(&self) -> Option<&str> {
        match self {
            Self::Member { agent, .. } => agent.name.as_deref(),
            Self::User => None,
        }
    }
}

pub struct FlipRequest<'a> {
    pub workspace: &'a ResolvedWorkspace,
    pub store: &'a Store,
    pub instance: &'a TeamInstanceId,
    pub team: &'a Team,
    pub worktree: &'a Path,
    pub members: &'a [AgentState],
    pub to: &'a str,
    pub note: &'a str,
    pub flip_compact: Option<AutoCompact>,
    pub by: Flipper<'a>,
    pub mux: Option<MuxName>,
    pub now: Timestamp,
}

#[derive(Debug)]
pub struct FlipReceipt {
    pub board: PathBuf,
    pub from: Option<String>,
    pub to: String,
    pub owner: Option<String>,
    pub delivery: Delivery,
    pub compaction: Compaction,
    pub signal_event: EventId,
}

#[derive(Debug)]
pub enum Delivery {
    Sent { label: String },
    Queued { label: String },
    OwnerNotLive { owner: String },
    SelfOwned,
    Terminal,
}

#[derive(Debug)]
pub enum Compaction {
    NotConfigured,
    Ineligible,
    BelowThreshold,
    Sent {
        message_id: MessageId,
        occupied_tokens: u64,
        threshold: u64,
    },
    Queued {
        message_id: MessageId,
        occupied_tokens: u64,
        threshold: u64,
    },
    Skipped {
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
enum FlipCompactErr {
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Compact(#[from] CompactErr),
}

#[derive(Debug, thiserror::Error)]
pub enum FlipErr {
    #[error("team `{team}` has no stage owners; add owns = [\"Stage\"] to its roles")]
    NoOwners { team: String },
    #[error("unknown stage `{to}`; choose one of {declared:?} or Done")]
    UnknownStage { to: String, declared: Vec<String> },
    #[error("stage `{to}` has no owner; add it to a role's owns list")]
    UnownedStage { to: String },
    #[error(
        "worktree {} has uncommitted changes: {}; commit or discard them, then flip again",
        worktree.display(),
        paths.join(", ")
    )]
    DirtyWorktree {
        worktree: PathBuf,
        paths: Vec<String>,
    },
    #[error("cannot read git status of {}: {stderr}", worktree.display())]
    GitStatus { worktree: PathBuf, stderr: String },
    #[error(transparent)]
    Config(#[from] super::spec::LayoutErr),
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Board(#[from] BoardErr),
    #[error(transparent)]
    Store(#[from] crate::store::StoreErr),
    #[error(transparent)]
    Dispatch(#[from] dispatch::DispatchErr),
    #[error(
        "completed {done}; {source}; re-run `{rerun} \"<progress note>\"` to repeat the signal and delivery"
    )]
    PartialFlip {
        done: &'static str,
        rerun: String,
        /// The board the flip wrote, and the stage it left.
        board: PathBuf,
        from: Option<String>,
        #[source]
        source: Box<FlipErr>,
    },
}

impl FlipErr {
    fn after(self, done: &'static str, opening: &StageOpening<'_>) -> Self {
        let address = opening.instance.to_string();
        // Team, lane, and stage names come from config and argv, which carry no NUL byte.
        let rerun = shlex::try_join(["rimz", "teams", "flip", address.as_str(), opening.to])
            .expect("flip words carry no NUL byte");
        Self::PartialFlip {
            done,
            rerun,
            board: opening.board.to_path_buf(),
            from: opening.from.map(str::to_owned),
            source: Box::new(self),
        }
    }
}

/// One flip of a live or held cohort's board: by `member`, the caller when it is one of the
/// cohort's members, or else by the user.
pub struct CohortFlipRequest<'a> {
    pub workspace: &'a ResolvedWorkspace,
    pub store: &'a Store,
    /// The rows the caller was resolved from, which name each member's live pane.
    pub snapshot: &'a SidebarSnapshot,
    pub cohort: &'a crate::address::TeamCohort<'a>,
    /// The checkout the cohort's board lives in.
    pub worktree: &'a Path,
    pub member: Option<&'a AgentState>,
    pub to: &'a str,
    pub note: &'a str,
    pub mux: Option<MuxName>,
    pub now: Timestamp,
}

/// A cohort flip that landed: its receipt, the team's pipeline stages, and what it did for the
/// team's launcher. The board already flipped, so a report that failed is the caller's warning,
/// never a failed flip.
pub struct CohortFlip {
    pub receipt: FlipReceipt,
    pub pipeline: Vec<String>,
    pub report: Result<TeamReportOutcome, ReportErr>,
}

#[derive(Debug, thiserror::Error)]
pub enum CohortFlipErr {
    #[error(
        "team `{team}` has multiple live cohorts in worktree {place} in lanes {}; stop the extra cohorts with `rimz teams stop {team}#<lane>` before flipping",
        lanes.join(", ")
    )]
    SharedBoard {
        team: String,
        place: String,
        lanes: Vec<String>,
    },
    #[error(transparent)]
    Machine(#[from] crate::config::ConfigErr),
    /// The room's config failed to load, or refuses the team while the project is untrusted.
    #[error(transparent)]
    Config(#[from] crate::config::effective::EffectiveConfigErr),
    #[error("{0}")]
    TeamUnconfigured(String),
    #[error("calling team member has no role")]
    NoRole,
    #[error(transparent)]
    Flip(#[from] FlipErr),
}

/// Refuse a flip of the board at `place` while `cohorts`, the live cohorts working on it, are
/// several of one team: the board holds one stage, and every other cohort would read a stage it
/// never handed off.
pub fn refuse_shared_board(
    cohorts: &[crate::address::TeamCohort<'_>],
    place: &str,
) -> Result<(), CohortFlipErr> {
    let [first, rest @ ..] = cohorts else {
        return Ok(());
    };
    if rest.is_empty() || rest.iter().any(|cohort| cohort.team() != first.team()) {
        return Ok(());
    }
    Err(CohortFlipErr::SharedBoard {
        team: first.team().to_owned(),
        place: place.to_owned(),
        lanes: cohorts
            .iter()
            .map(|cohort| format!("#{}", cohort.channel()))
            .collect(),
    })
}

/// Flip the cohort's board under the team as the room's config now defines it, refused while
/// the project is untrusted, with the flipping member's hand-off compaction, then settle the
/// team run for the flip (and its `TEAM_REPORT` when the team reports to its launcher), also
/// when it failed after its board write.
pub fn flip_cohort(request: CohortFlipRequest<'_>) -> Result<CohortFlip, CohortFlipErr> {
    let cohort = request.cohort;
    let team_name = cohort.team();
    let machine = MachineConfig::load()?;
    let effective = crate::config::effective::load(&machine, &request.workspace.project_root)?;
    effective.block_untrusted_reference(
        crate::config::effective::ProfileScope::Agents,
        Some(team_name),
        &machine.agents.commands,
    )?;
    let team = effective.teams.0.get(team_name).ok_or_else(|| {
        CohortFlipErr::TeamUnconfigured(
            effective
                .definition_failure_for(team_name)
                .unwrap_or_else(|| format!("team `{team_name}` is no longer configured")),
        )
    })?;
    let by = match request.member {
        Some(agent) => {
            let role = agent.role.as_deref().ok_or(CohortFlipErr::NoRole)?;
            let pane = request
                .snapshot
                .live_agent_pane(&agent.kind, &agent.agent_id);
            Flipper::Member { role, agent, pane }
        }
        None => Flipper::User,
    };
    let flip_compact = match &by {
        Flipper::Member { role, .. } => team.flip_compact(role, machine.harness.flip_compact),
        Flipper::User => None,
    };
    let members = cohort
        .members
        .iter()
        .map(|agent| (*agent).clone())
        .collect::<Vec<_>>();
    let receipt = flip(FlipRequest {
        workspace: request.workspace,
        store: request.store,
        instance: &cohort.instance,
        team,
        worktree: request.worktree,
        members: &members,
        to: request.to,
        note: request.note,
        flip_compact,
        by,
        mux: request.mux,
        now: request.now,
    })
    .inspect_err(|error| {
        // The board flipped before the step that failed, so the team run follows it now: the
        // printed retry flips from the stage this flip opened.
        if let FlipErr::PartialFlip { board, from, .. } = error
            && let Err(error) = team_report_on_flip(
                request.workspace,
                request.store,
                &cohort.instance,
                board,
                from.as_deref(),
                request.to,
            )
        {
            warn!(%error, instance = %cohort.instance, "team report failed");
        }
    })?;
    let report = team_report_on_flip(
        request.workspace,
        request.store,
        &cohort.instance,
        &receipt.board,
        receipt.from.as_deref(),
        &receipt.to,
    );
    Ok(CohortFlip {
        receipt,
        pipeline: team.pipeline_stages(),
        report,
    })
}

pub fn flip(request: FlipRequest<'_>) -> Result<FlipReceipt, FlipErr> {
    let team_name = request.instance.team();
    let owner = resolve_owner(team_name, request.team, request.to)?;
    let locked = LockedBoard::open(request.store, request.worktree, Some(team_name))?;
    let worktree = locked.worktree.clone();
    let board = locked.path.clone();
    let text = &locked.text;
    let from = parse_board_stage(text).map(|stage| stage.name);
    if hands_off(&request.by, request.team, from.as_deref(), owner) {
        let paths = uncommitted_paths(&worktree)?;
        if !paths.is_empty() {
            return Err(FlipErr::DirtyWorktree { worktree, paths });
        }
    }
    let ledger = ledger_line(
        request.now,
        request.by.name(),
        from.as_deref(),
        request.to,
        request.note,
    );
    let rewritten = rewrite_board(text, request.to, owner, &ledger);
    locked.write(&rewritten)?;
    let visit = stage_visit(&worktree, &rewritten);
    withdraw_ended_visits(
        request.store,
        &request.workspace.session_name,
        visit.as_ref(),
    );
    let opening = StageOpening {
        workspace: request.workspace,
        store: request.store,
        instance: request.instance,
        members: request.members,
        worktree: &worktree,
        board: &board,
        from: from.as_deref(),
        to: request.to,
        owner,
        leader: request.team.leader.as_deref(),
        by: request.by.name(),
        by_name: request.by.agent_name(),
        self_owned: matches!(&request.by, Flipper::Member { role, .. } if Some(*role) == owner),
        note: Some(request.note),
        mux: request.mux,
        now: request.now,
        rewake: false,
        premises: visit.into_iter().collect(),
    };
    let (signal_event, delivery) = open_stage(&opening, "board")?;
    let compaction = compact_flipper(&request, from.as_deref(), owner);
    Ok(FlipReceipt {
        board,
        from,
        to: request.to.to_owned(),
        owner: owner.map(str::to_owned),
        delivery,
        compaction,
        signal_event,
    })
}

/// Whether `record` is a Stage notice to `member`'s card.
fn is_stage_notice(record: &MessageRecord, member: &AgentState) -> bool {
    record.sender
        == MessageSender::Harness {
            notice: HarnessNotice::Stage,
        }
        && record.same_agent_card(member)
}

/// What re-wakes a stage owner, which decides the Stage notices that already cover it.
#[derive(Clone, Copy, Debug)]
enum RewakeCause {
    /// The exec wrapper resumed the member's session; `since` is captured before the
    /// provider could start, so a notice delivered from then on belongs to this attempt.
    /// `last_prompt_at` is the card's prompt stamp read at the same moment, `None` when that
    /// read failed: a member prompted after it needs no re-wake.
    Resume {
        since: Timestamp,
        last_prompt_at: Option<Option<Timestamp>>,
    },
    /// The member's root session registered, a resume or a fresh start alike.
    Registration,
}

impl RewakeCause {
    /// Whether a Stage notice already wakes `member`: one still in the live queue, or one
    /// delivered to it since the resume attempt began (a provider can register and take its
    /// notice before the wrapper's own check) or, for a registration, within a delivery window
    /// of `now` (Codex registers in the same turn a typed notice starts). A notice withdrawn in
    /// that window because the member was prompted counts too, since that prompt woke it. A
    /// resume ignores a notice from an earlier attempt, so a member that dies again right after
    /// it is re-woken.
    fn already_woken(
        self,
        live: &[MessageRecord],
        history: &[MessageRecord],
        member: &AgentState,
        now: Timestamp,
    ) -> bool {
        if live.iter().any(|record| is_stage_notice(record, member)) {
            return true;
        }
        let cutoff = self.cutoff(now);
        history
            .iter()
            .filter(|record| is_stage_notice(record, member))
            .any(|record| match record.status {
                MessageStatus::Delivered => record
                    .delivered_at
                    .is_some_and(|delivered| delivered >= cutoff),
                MessageStatus::Canceled => {
                    record.updated_at >= cutoff
                        && record
                            .premises
                            .iter()
                            .any(|premise| matches!(premise, Premise::NotPromptedSince { .. }))
                }
                _ => false,
            })
    }

    /// Whether a `rimz teams resume` prompt stands in for this re-wake: one that names
    /// `member`'s launch at its epoch among the members its return brings back, and that is
    /// still on its way to the leader or was delivered since [`Self::cutoff`]. A delivered one
    /// thus stands in for a resume that began no later than its delivery, and for a registration
    /// within a delivery window of it, so a member that registers or resumes again later is
    /// woken again. A withdrawn or failed one stands in for nothing.
    fn return_prompted(
        self,
        live: &[MessageRecord],
        history: &[MessageRecord],
        member: &AgentState,
        now: Timestamp,
    ) -> bool {
        let launch = member.launch_key();
        live.iter()
            .chain(history)
            .filter(|record| {
                record.team_return.iter().any(|returning| {
                    &returning.launch_id == launch && returning.epoch == member.epoch
                })
            })
            .any(|record| match record.status {
                MessageStatus::Queued | MessageStatus::Claimed | MessageStatus::Sent => true,
                MessageStatus::Delivered => record
                    .delivered_at
                    .is_some_and(|delivered| delivered >= self.cutoff(now)),
                _ => false,
            })
    }

    /// Since when a notice or a prompt counts as this re-wake's own.
    fn cutoff(self, now: Timestamp) -> Timestamp {
        match self {
            Self::Resume { since, .. } => since,
            Self::Registration => now - MessageBody::Prompt.delivery_window(),
        }
    }

    /// Whether `member` was prompted since this re-wake's cause, so the prompt stands in for a
    /// recovery notice: after the wrapper's pre-spawn copy of its stamp, or for a registration
    /// within the window `cutoff` reads and after `newest_notice`, when the member's card has
    /// a Stage notice recorded: a prompt that predates the notice cannot stand in for it.
    fn prompted(
        self,
        member: &AgentState,
        newest_notice: Option<Timestamp>,
        now: Timestamp,
    ) -> bool {
        match self {
            Self::Resume {
                last_prompt_at: Some(copy),
                ..
            } => member.last_prompt_at > copy,
            Self::Resume { .. } => false,
            Self::Registration => member.last_prompt_at.is_some_and(|at| {
                at >= self.cutoff(now) && newest_notice.is_none_or(|notice| at > notice)
            }),
        }
    }

    /// The prompt stamp the recovery notice is not to outlive.
    fn prompt_copy(self, member: &AgentState) -> Option<Option<Timestamp>> {
        match self {
            Self::Resume { last_prompt_at, .. } => last_prompt_at,
            Self::Registration => Some(member.last_prompt_at),
        }
    }
}

/// What [`with_rewake`] found for a member.
enum Rewake<T> {
    /// A Stage notice was queued for the member.
    Woken(T),
    /// No stage is open: the team owns no stages, its board is unlinked or another team's, or
    /// the board has no `Stage:` line.
    Closed,
    /// A stage is open and this member is not to be woken: `Done`, another role's stage, a
    /// notice or prompt already covers it, or its return's `rimz teams resume` prompt stands in.
    Skipped,
}

#[allow(clippy::too_many_arguments)]
fn with_rewake<T>(
    workspace: &ResolvedWorkspace,
    store: &Store,
    team_name: &str,
    team: &Team,
    member: &AgentState,
    members: &[AgentState],
    worktree: &Path,
    mux: Option<MuxName>,
    now: Timestamp,
    cause: RewakeCause,
    apply: impl FnOnce(&StageOpening<'_>, &'static str) -> Result<T, FlipErr>,
) -> Result<Rewake<T>, FlipErr> {
    if team.owned_stages().next().is_none() {
        return Ok(Rewake::Closed);
    }
    // The board lock serializes the check below with the enqueue, so a wrapper and a
    // registration racing for one member cannot both find it un-woken.
    let locked = match LockedBoard::open(store, worktree, Some(team_name)) {
        Ok(board) => board,
        Err(super::board::BoardErr::Unlinked(_) | super::board::BoardErr::WrongTeam { .. }) => {
            return Ok(Rewake::Closed);
        }
        Err(error) => return Err(error.into()),
    };
    let board = locked.path.clone();
    let text = &locked.text;
    let Some(stage) = parse_board_stage(text) else {
        return Ok(Rewake::Closed);
    };
    if stage.name == DONE_STAGE
        || team.owner_of(&stage.name) != member.role.as_deref()
        || member.role.is_none()
    {
        return Ok(Rewake::Skipped);
    }
    let (live, history) = store.list_messages_and_history()?;
    if cause.return_prompted(&live, &history, member, now) {
        return Ok(Rewake::Skipped);
    }
    let newest_notice = live
        .iter()
        .chain(&history)
        .filter(|record| is_stage_notice(record, member))
        .map(|record| record.enqueued_at)
        .max();
    if cause.prompted(member, newest_notice, now) {
        return Ok(Rewake::Skipped);
    }
    if cause.already_woken(&live, &history, member, now) {
        return Ok(Rewake::Skipped);
    }
    let owner = resolve_owner(team_name, team, &stage.name)?;
    let Ok(instance) = TeamInstanceId::new(team_name, member.lane_name()) else {
        return Ok(Rewake::Skipped);
    };
    let premises = stage_visit(&locked.worktree, text)
        .into_iter()
        .chain(
            cause
                .prompt_copy(member)
                .map(|last_prompt_at| Premise::NotPromptedSince { last_prompt_at }),
        )
        .collect();
    apply(
        &StageOpening {
            workspace,
            store,
            instance: &instance,
            members,
            worktree: &locked.worktree,
            board: &board,
            from: Some(&stage.name),
            to: &stage.name,
            owner,
            leader: team.leader.as_deref(),
            by: REWAKE_BY,
            by_name: None,
            self_owned: false,
            note: None,
            mux,
            now,
            rewake: true,
            premises,
        },
        match cause {
            RewakeCause::Resume { .. } => "resume",
            RewakeCause::Registration => "registration",
        },
    )
    .map(Rewake::Woken)
}

/// What a resumed root team member's re-wake leaves for the exec wrapper to do.
#[derive(Debug)]
pub enum ResumeWake {
    /// A Stage notice was queued for the member, which owns the board's open stage.
    Stage(Box<FlipReceipt>),
    /// No stage is open and the member holds its team's leader seat
    /// (`leads_resumed_team`): the wrapper queues it the resume continue.
    Leader,
    /// Nothing is owed to the member: another role owns the open stage, the board is at
    /// `Done`, a notice or prompt already covers it, its return's `rimz teams resume` prompt
    /// stands in, or it is no root team member.
    Nobody,
}

/// Decide the one wake a resumed root team member is owed, so that a team coming back wakes
/// one member. A member whose role owns the board's open stage gets a Stage notice, unless a
/// Stage notice for its card is still queued or was delivered at or after `since`, which the
/// exec wrapper captures before its provider could start, or the member was prompted after
/// `last_prompt_at`, its prompt stamp read at the same moment (`None` when that read failed),
/// or a `rimz teams resume` prompt names the member among those its return brings back
/// ([`MessageRecord::team_return`]) and is pending or was delivered at or after `since`.
/// The notice is withdrawn once the member is prompted or the stage visit ends. While no stage
/// is open, the member in the seat that leads the team (`leads_resumed_team`, the seat a
/// launch prompt goes to) is answered [`ResumeWake::Leader`]. The wrapper calls it on every
/// resume, after the resume stamp has revived the card; a team that no longer loads is logged
/// and wakes nobody.
#[allow(clippy::too_many_arguments)]
pub fn rewake_resumed(
    workspace: &ResolvedWorkspace,
    store: &Store,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    mux: Option<MuxName>,
    now: Timestamp,
    since: Timestamp,
    last_prompt_at: Option<Option<Timestamp>>,
) -> Result<ResumeWake, FlipErr> {
    let audit = store.runtime_projection(crate::store::runtime::RuntimeScope::Audit)?;
    let Some(member) =
        find_agent(&audit.agents, kind, agent_id).filter(|member| member.parent_agent_id.is_none())
    else {
        return Ok(ResumeWake::Nobody);
    };
    let (Some(name), Some(worktree)) = (member.team.as_deref(), member.worktree_path.as_deref())
    else {
        return Ok(ResumeWake::Nobody);
    };
    let team = match load_member_team(workspace, name) {
        Ok(team) => team,
        Err(err) => {
            warn!(error = %err, "resume: failed to load team configuration");
            return Ok(ResumeWake::Nobody);
        }
    };
    let members = cohort_members(&audit.agents, member)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let rewake = with_rewake(
        workspace,
        store,
        name,
        &team,
        member,
        &members,
        Path::new(worktree),
        mux,
        now,
        RewakeCause::Resume {
            since,
            last_prompt_at,
        },
        |opening, completed| {
            let (signal_event, delivery) = open_stage(opening, completed)?;
            Ok(FlipReceipt {
                board: opening.board.to_path_buf(),
                from: opening.from.map(str::to_owned),
                to: opening.to.to_owned(),
                owner: opening.owner.map(str::to_owned),
                delivery,
                compaction: Compaction::Ineligible,
                signal_event,
            })
        },
    )?;
    Ok(match rewake {
        Rewake::Woken(receipt) => ResumeWake::Stage(Box::new(receipt)),
        Rewake::Closed
            if leads_resumed_team(&team, || written_leader_index(workspace, name), member) =>
        {
            ResumeWake::Leader
        }
        Rewake::Closed | Rewake::Skipped => ResumeWake::Nobody,
    })
}

/// Whether resumed `member` holds `team`'s leader seat. A team with roles is led by the role its
/// `leader` names. A roleless team's member records the kind `--harness` or `--tier` routed its cell
/// to, not the cell as written, so it leads when its launch ordinal (its agent-cell index) is
/// `written_leader`, the leader cell's index in the layout as written. A member with no ordinal
/// leads nobody, nor does any member while that layout does not resolve.
fn leads_resumed_team(
    team: &Team,
    written_leader: impl FnOnce() -> Option<usize>,
    member: &AgentState,
) -> bool {
    if !team.roles.is_empty() {
        return member.role.is_some() && member.role == team.leader;
    }
    member.launch_ordinal.is_some_and(|ordinal| {
        written_leader().is_some_and(|index| usize::try_from(ordinal) == Ok(index))
    })
}

/// The agent-cell index of team `name`'s leader in its layout as written, resolved with no
/// `--harness` or flags; `None`, logged, when the team no longer resolves.
fn written_leader_index(workspace: &ResolvedWorkspace, name: &str) -> Option<usize> {
    let resolve = || -> Result<usize, MemberTeamErr> {
        let machine = MachineConfig::load()?;
        let effective = crate::config::effective::load(&machine, &workspace.project_root)?;
        if !effective.teams.0.contains_key(name) {
            return Err(MemberTeamErr::Effective(
                crate::config::effective::EffectiveConfigErr::FailedDefinition(format!(
                    "team `{name}` is no longer configured"
                )),
            ));
        }
        let layout = super::spec::resolve_team(
            name,
            &effective.teams,
            &effective.profiles,
            &machine.agents.commands,
        )?;
        Ok(super::spec::prompt_leader(&layout)?)
    };
    resolve()
        .inspect_err(|err| warn!(error = %err, "resume: failed to resolve the team's leader seat"))
        .ok()
}

/// The live members of `member`'s team cohort on its channel.
fn cohort_members<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    member: &AgentState,
) -> Vec<&'a AgentState> {
    let instance = member.team_instance();
    crate::address::team_cohorts(agents)
        .into_iter()
        .find(|cohort| Some(&cohort.instance) == instance.as_ref())
        .map(|cohort| cohort.members)
        .unwrap_or_default()
}

/// React to a committed lifecycle receipt: retire subscriptions, arm registered members, fire signals, and re-wake stage owners.
pub fn react_to_lifecycle(
    workspace: &ResolvedWorkspace,
    store: &Store,
    receipt: &AgentLifecycleReceipt,
    mux: Option<MuxName>,
) {
    react_lifecycle(workspace, store, receipt, mux, false);
}

/// Re-run keyed lifecycle repairs without arming subscriptions or firing signals.
pub fn replay_lifecycle(
    workspace: &ResolvedWorkspace,
    store: &Store,
    receipt: &AgentLifecycleReceipt,
    mux: Option<MuxName>,
) {
    react_lifecycle(workspace, store, receipt, mux, true);
}

fn react_lifecycle(
    workspace: &ResolvedWorkspace,
    store: &Store,
    receipt: &AgentLifecycleReceipt,
    mux: Option<MuxName>,
    replay: bool,
) {
    // The receipt's commit publishes and runs the session reaper only when it
    // appended an event, and it appends one exactly when the receipt carries a
    // primary id or a derived event. So an observation with neither found no
    // end that was not already there, and pays for neither the projection nor
    // the reconcile below: the repeat side-conversation hook and the read-only
    // tool use, the two frequent ones, both land here.
    if receipt.primary_event_id.is_none() && receipt.events.is_empty() {
        return;
    }
    let rows = store
        .audit_rows()
        .inspect_err(|err| {
            warn!(error = %err, "lifecycle: failed to read team member state");
        })
        .ok();
    // Every durable end in this workspace retires its rows here, whichever
    // producer stamped it: the store reaper, the exec wrapper, and rebirth
    // append `Ended` without ever reaching a hook. It sits above the side
    // conversation's return because that conversation's own first hook appends
    // its registration, and that commit reaps like any other.
    if let Some(rows) = &rows
        && let Err(err) = arm::retire_ended_sessions(&workspace.project_root, || rows.clone())
    {
        warn!(error = %err, "lifecycle: failed to retire ended session deliveries");
    }
    // A replaced session's events arm, signal, and re-wake nothing for its
    // agent; the reconcile above already took its session-level cleanup.
    if receipt.side_conversation.is_some() || receipt.replaced {
        return;
    }
    let audit = if receipt.events.iter().any(|event| {
        matches!(event.signal, LifecycleSignal::Registered) && event.parent_agent_id.is_none()
    }) {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .inspect_err(|err| {
                warn!(error = %err, "lifecycle: failed to read registration state");
            })
            .ok()
    } else {
        None
    };
    let pending = if replay {
        None
    } else {
        store
            .list_pending_messages()
            .inspect_err(|err| {
                warn!(error = %err, "lifecycle: failed to read team signal state");
            })
            .ok()
    };
    let signal_snapshot = std::cell::OnceCell::new();
    for event in &receipt.events {
        let member = rows
            .as_ref()
            .and_then(|rows| rows.find(&event.kind, &event.agent_id));
        let registered_member = audit
            .as_ref()
            .and_then(|audit| find_agent(&audit.agents, &event.kind, &event.agent_id))
            .filter(|member| {
                matches!(event.signal, LifecycleSignal::Registered)
                    && event.parent_agent_id.is_none()
                    && member.parent_agent_id.is_none()
            });
        let registered_team = registered_member.and_then(|member| {
            load_member_team(workspace, member.team.as_deref()?)
                .inspect_err(|err| {
                    warn!(error = %err, "lifecycle: failed to load team configuration");
                })
                .ok()
        });
        let member = member.filter(|member| member.team.is_some());
        if let (Some(audit), Some(member), Some(team)) =
            (&audit, registered_member, registered_team.as_ref())
            && let Err(err) = team::arm_member(workspace, &audit.agents, member, team)
        {
            warn!(error = %err, "lifecycle: failed to arm team signal bindings");
        }
        if !replay {
            let mut signals: Vec<_> = lifecycle_signal(event).into_iter().collect();
            if let (Some(rows), Some(member), Some(pending)) = (&rows, member, &pending) {
                let cohort = || {
                    let sleeping = pending_waits_by_session(
                        &TaskCatalog::load_lenient(Some(&workspace.project_root)),
                        &workspace.project_root,
                    )
                    .into_keys()
                    .collect();
                    (cohort_members(rows.iter(), member), sleeping)
                };
                let addressable = || {
                    signal_snapshot
                        .get_or_init(|| {
                            store
                                .snapshot_cached()
                                .inspect_err(|err| {
                                    warn!(
                                        error = %err,
                                        "lifecycle: failed to read team signal addresses"
                                    );
                                })
                                .ok()
                        })
                        .as_ref()
                        .map(crate::address::addressable_agents)
                        .unwrap_or_default()
                };
                for signal in
                    team_lifecycle_signals(event, member, pending, rows, cohort, addressable)
                {
                    match store.append_signal(&workspace.session_name, (&signal).into()) {
                        Ok(_) => signals.push(signal),
                        Err(err) => {
                            warn!(signal = %signal.name, error = %err, "lifecycle: failed to append team signal")
                        }
                    }
                }
            }
            for signal in signals {
                if let Err(err) =
                    fire_signal(store.runtime_paths(), &workspace.project_root, &signal)
                {
                    warn!(
                        signal = %signal.name,
                        error = %err,
                        "lifecycle: failed to fire matching loop tasks",
                    );
                }
            }
        }
        if let (Some(audit), Some(member), Some(team)) =
            (&audit, registered_member, registered_team.as_ref())
            && let (Some(name), Some(worktree)) =
                (member.team.as_deref(), member.worktree_path.as_deref())
        {
            let members = cohort_members(&audit.agents, member)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>();
            match with_rewake(
                workspace,
                store,
                name,
                team,
                member,
                &members,
                Path::new(worktree),
                mux,
                event.at,
                RewakeCause::Registration,
                |opening, completed| {
                    if replay {
                        return deliver_stage(opening, completed);
                    }
                    open_stage(opening, completed).map(|(_, delivery)| delivery)
                },
            ) {
                Ok(Rewake::Woken(delivery)) => {
                    debug!(?delivery, "lifecycle: re-woke team stage owner");
                }
                Ok(Rewake::Closed | Rewake::Skipped) => {}
                Err(err) => {
                    warn!(error = %err, "lifecycle: failed to re-wake team stage owner");
                }
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum MemberTeamErr {
    #[error(transparent)]
    Machine(#[from] crate::config::ConfigErr),
    #[error(transparent)]
    Effective(#[from] crate::config::effective::EffectiveConfigErr),
    #[error(transparent)]
    Layout(#[from] super::spec::LayoutErr),
}

pub(super) fn load_member_team(
    workspace: &ResolvedWorkspace,
    name: &str,
) -> Result<Team, MemberTeamErr> {
    let machine = MachineConfig::load()?;
    let effective = crate::config::effective::load(&machine, &workspace.project_root)?;
    effective.block_untrusted_reference(
        crate::config::effective::ProfileScope::Agents,
        Some(name),
        &machine.agents.commands,
    )?;
    let team = effective.teams.0.get(name).ok_or_else(|| {
        crate::config::effective::EffectiveConfigErr::FailedDefinition(
            effective
                .definition_failure_for(name)
                .unwrap_or_else(|| format!("team `{name}` is no longer configured")),
        )
    })?;
    Ok(team.clone())
}

/// The pipeline as every human surface prints it: `A → [current] → Done`, terminal stage included.
pub fn stage_strip(stages: &[String], current: Option<&str>) -> String {
    stages
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(DONE_STAGE))
        .map(|stage| {
            if current == Some(stage) {
                format!("[{stage}]")
            } else {
                stage.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

fn resolve_owner<'a>(
    team_name: &str,
    team: &'a Team,
    to: &str,
) -> Result<Option<&'a str>, FlipErr> {
    super::spec::validate_team_stages(team_name, team)?;
    if team.owned_stages().next().is_none() {
        return Err(FlipErr::NoOwners {
            team: team_name.to_owned(),
        });
    }
    if to == DONE_STAGE {
        return Ok(None);
    }
    let declared = team.pipeline_stages();
    if !declared.iter().any(|stage| stage == to) {
        return Err(FlipErr::UnknownStage {
            to: to.to_owned(),
            declared,
        });
    }
    team.owner_of(to)
        .map(Some)
        .ok_or_else(|| FlipErr::UnownedStage { to: to.to_owned() })
}

struct StageOpening<'a> {
    workspace: &'a ResolvedWorkspace,
    store: &'a Store,
    instance: &'a TeamInstanceId,
    members: &'a [AgentState],
    worktree: &'a Path,
    board: &'a Path,
    from: Option<&'a str>,
    to: &'a str,
    owner: Option<&'a str>,
    /// The declared leader; `None` when the team declares none, so no seat gets a channel rule.
    leader: Option<&'a str>,
    by: &'a str,
    /// The flipping member's name, paired with `by` in the notice's prose.
    by_name: Option<&'a str>,
    self_owned: bool,
    note: Option<&'a str>,
    mux: Option<MuxName>,
    now: Timestamp,
    rewake: bool,
    /// What the Stage notice is delivered under: the stage visit, and for a re-wake the
    /// member's prompt stamp.
    premises: Vec<Premise>,
}

fn open_stage(
    opening: &StageOpening<'_>,
    completed: &'static str,
) -> Result<(EventId, Delivery), FlipErr> {
    let stage = StageSignal {
        team: opening.instance.team().to_owned(),
        instance: opening.instance.clone(),
        to: opening.to.to_owned(),
        by: opening.by.to_owned(),
        board: opening.board.to_path_buf(),
        at: opening.now,
        from: opening.from.map(ToOwned::to_owned),
        owner: opening.owner.map(ToOwned::to_owned),
        note: opening.note.map(ToOwned::to_owned),
    };
    let signal = Signal {
        // A fixed reserved signal name always satisfies the signal grammar.
        name: STAGE_SIGNAL.parse().expect("static signal name"),
        payload: stage.payload(),
        source: SignalSource::Team,
        watch: None,
    };
    let event = opening
        .store
        .append_signal(&opening.workspace.session_name, (&signal).into())
        .map_err(|err| FlipErr::from(err).after(completed, opening))?;
    if let Err(err) = fire_signal(
        opening.store.runtime_paths(),
        &opening.workspace.project_root,
        &signal,
    ) {
        tracing::warn!(error = %err, "failed to fire team.stage subscriptions");
    }
    deliver_stage(
        opening,
        if opening.rewake {
            "signal"
        } else {
            "board, signal"
        },
    )
    .map(|delivery| (event, delivery))
}

fn deliver_stage(opening: &StageOpening<'_>, completed: &'static str) -> Result<Delivery, FlipErr> {
    let Some(owner) = opening.owner else {
        if let Err(error) = crate::lsp::registry::stop_checkout(
            opening.worktree,
            crate::lsp::registry::StopReason::TeamDone,
        ) {
            tracing::debug!(%error, "failed to stop language servers at Done");
        }
        return Ok(Delivery::Terminal);
    };
    if opening.self_owned {
        return Ok(Delivery::SelfOwned);
    }
    let cohort = opening
        .members
        .iter()
        .filter(|member| member.team_instance().as_ref() == Some(opening.instance));
    let Some(member) = crate::address::role_holders(cohort, owner)
        .into_iter()
        .next()
    else {
        return Ok(Delivery::OwnerNotLive {
            owner: owner.to_owned(),
        });
    };
    let result = dispatch::dispatch(
        opening.workspace,
        opening.store,
        DispatchRequest {
            about_run: None,
            selected: Vec::new(),
            reply_wanted: false,
            resuming_recipient: None,
            target: format!("@{}", member.agent_id),
            text: stage_open_body(
                opening.from,
                opening.to,
                opening.by,
                opening.by_name,
                opening.note,
                opening.rewake,
                opening.leader.filter(|leader| *leader != owner),
            ),
            target_scope: None,
            current_channel: crate::address::AddressContext {
                channel: opening.instance.lane().cloned(),
                origin: crate::address::ChannelOrigin::Stamped,
            },
            caller: None,
            sender: MessageSender::Harness {
                notice: HarnessNotice::Stage,
            },
            automated: true,
            allow_fanout: false,
            mux: opening.mux,
            force: false,
            auto_compact: None,
            mode: DispatchMode::Boundary {
                gate: DeliveryGate::Done,
                not_before: None,
                after: Vec::new(),
                when: Vec::new(),
            },
            premises: opening.premises.clone(),
        },
    )
    .map_err(|err| FlipErr::from(err).after(completed, opening))?;
    // A single durable session target with fanout disabled has exactly one outcome.
    let outcome = result
        .outcomes
        .into_iter()
        .next()
        .expect("single stage recipient");
    let delivery = match outcome {
        DispatchOutcome::Sent { label, .. } => Delivery::Sent { label },
        DispatchOutcome::Queued { label, .. }
        | DispatchOutcome::CompactionPending { label, .. }
        | DispatchOutcome::SkippedWaiting { label, .. } => Delivery::Queued { label },
    };
    Ok(delivery)
}

/// The stage visit `board` (the text of `checkout`'s board) is open on, as a premise.
fn stage_visit(checkout: &Path, board: &str) -> Option<Premise> {
    let run = parse_board_run(board, &MachineConfig::load_time_zone_lenient())?;
    Some(Premise::StageVisit {
        checkout: checkout.to_path_buf(),
        stage: run.stage.name,
        started_at: run.stage_started_at,
    })
}

/// Withdraw every message sent for a visit to `visit`'s board other than `visit`, the one a
/// flip just opened. A failure only warns: the write check withdraws them at their write.
fn withdraw_ended_visits(store: &Store, session_name: &str, visit: Option<&Premise>) {
    let Some(Premise::StageVisit {
        checkout,
        stage,
        started_at,
    }) = visit
    else {
        return;
    };
    if let Err(error) = store.withdraw_messages(session_name, |message| {
        message.ended_stage_visit(checkout, stage, *started_at)
    }) {
        warn!(%error, "flip: failed to withdraw the ended stage visit's messages");
    }
}

/// `leader` is set only for an owner who is not the leader: the seat's channel rule rides on
/// every stage open so it is the freshest text in the turn, launch reminder or not.
fn stage_open_body(
    from: Option<&str>,
    to: &str,
    by: &str,
    by_name: Option<&str>,
    note: Option<&str>,
    rewake: bool,
    leader: Option<&str>,
) -> String {
    let by = crate::address::handle_with_name(&format!("@{by}"), by_name);
    let mut body = if rewake {
        format!(
            "The team resumed at stage {to}, which is yours. Nothing flipped since the board's last Progress line: reread .rimz/team/blackboard.md and continue from where it stops."
        )
    } else {
        match from {
            Some(from) if from == to => {
                format!(
                    "{by} re-opened {to}. It is still yours: pick it up from .rimz/team/blackboard.md."
                )
            }
            Some(from) => format!(
                "{by} flipped the stage {from} -> {to}. {to} is yours: pick it up from .rimz/team/blackboard.md."
            ),
            None => {
                format!(
                    "{by} opened the stage {to}. {to} is yours: pick it up from .rimz/team/blackboard.md."
                )
            }
        }
    };
    if let Some(note) = note {
        body.push_str("\n\nNote: ");
        body.push_str(note);
    }
    if let Some(leader) = leader {
        body.push_str(&format!(
            "\n\nYour report goes in your stage file and anything for the user to @{leader}; end the turn with the flip and no pane text."
        ));
    }
    body
}

/// A member leaving a stage its role owns for one it does not own, `Done` included.
fn hands_off(by: &Flipper<'_>, team: &Team, from: Option<&str>, owner: Option<&str>) -> bool {
    let Flipper::Member { role, .. } = by else {
        return false;
    };
    from.and_then(|stage| team.owner_of(stage)) == Some(*role) && owner != Some(*role)
}

/// Every path under the worktree `git status` reports, untracked files included, except the board
/// flip itself writes. A worktree outside any git repository has nothing to commit and reports none.
fn uncommitted_paths(worktree: &Path) -> Result<Vec<String>, FlipErr> {
    let status = crate::proc::git_command(worktree)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .args(["--", "."])
        .arg(format!(":(exclude){}", super::scratch::TEAM_LINK))
        .env("LC_ALL", "C")
        .output()
        .map_err(|source| FlipErr::Io {
            path: worktree.to_path_buf(),
            source,
        })?;
    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        // `LC_ALL=C` pins git's wording; other failures inside a repo, dubious ownership included, refuse.
        if stderr.contains("not a git repository") {
            return Ok(Vec::new());
        }
        return Err(FlipErr::GitStatus {
            worktree: worktree.to_path_buf(),
            stderr: stderr.trim().to_owned(),
        });
    }
    let mut paths = Vec::new();
    let mut entries = status.stdout.split(|byte| *byte == 0);
    while let Some(entry) = entries.next() {
        let Some(path) = entry.get(3..) else {
            continue;
        };
        paths.push(String::from_utf8_lossy(path).into_owned());
        // A rename or copy entry is followed by its source path.
        if entry[..2].iter().any(|code| matches!(code, b'R' | b'C')) {
            entries.next();
        }
    }
    Ok(paths)
}

fn compact_flipper(
    request: &FlipRequest<'_>,
    from: Option<&str>,
    owner: Option<&str>,
) -> Compaction {
    let Flipper::Member { role, agent, pane } = &request.by else {
        return Compaction::NotConfigured;
    };
    let Some(policy) = request.flip_compact else {
        return Compaction::NotConfigured;
    };
    // Compaction serves the work that continues after the hand-off; `Done` has no owner and no next turn.
    if owner.is_none() || !hands_off(&request.by, request.team, from, owner) {
        return Compaction::Ineligible;
    }
    let occupied = agent.occupied_context_tokens();
    let window = agent.resolved_context_window();
    let Some(occupied_tokens) = occupied.filter(|occupied| policy.reached(*occupied, window))
    else {
        return Compaction::BelowThreshold;
    };
    let threshold = match policy {
        AutoCompact::Tokens(tokens) => tokens,
        // A reached percentage threshold proves the window is known and nonzero.
        AutoCompact::Percent(percent) => (u128::from(window.expect("reached percentage window"))
            * u128::from(percent))
        .div_ceil(100)
        .try_into()
        .unwrap_or(u64::MAX),
    };
    let message_id = MessageId::new();
    let outcome = (|| {
        let pane = pane
            .as_ref()
            .ok_or_else(|| FlipCompactErr::Unavailable("no bound pane".to_owned()))?;
        let machine = MachineConfig::load_lenient();
        let command = crate::agents::compact_command(agent, &machine.harness).ok_or_else(|| {
            FlipCompactErr::Unavailable(format!("{} does not support compaction", agent.kind))
        })?;
        compact::send_compact(
            request.workspace,
            request.store,
            CompactRequest {
                // A hand-off compaction ranks ahead of queued prompts; only the row at typing,
                // under the limit or past its cache, withdraws it.
                premises: vec![Premise::OverHandOffLimit { threshold }],
                idle: false,
                message_id: message_id.clone(),
                agent,
                pane_id: pane.clone(),
                command,
                sender: MessageSender::System,
                automated: true,
                continue_text: None,
                hard: false,
            },
        )
        .map_err(FlipCompactErr::from)
    })();
    assist_log::append(&AssistRecord {
        at: request.now,
        assist: Assist::FlipCompact {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            role: (*role).to_owned(),
            threshold,
            from: from.map(str::to_owned),
            to: request.to.to_owned(),
            occupied_tokens: occupied,
            message_id: match &outcome {
                Err(
                    FlipCompactErr::Unavailable(_)
                    | FlipCompactErr::Compact(
                        CompactErr::Compacting
                        | CompactErr::Pending { .. }
                        | CompactErr::Repeated { .. },
                    ),
                ) => None,
                // Store failures can precede or follow publication; retain the attempted ID.
                Ok(_)
                | Err(FlipCompactErr::Compact(
                    CompactErr::Store(_) | CompactErr::Deliver(_) | CompactErr::Settled { .. },
                )) => Some(message_id.to_string()),
            },
            delivered: matches!(outcome, Ok(CompactOutcome::Sent { .. })),
            error: outcome.as_ref().err().map(ToString::to_string),
        },
    });
    match outcome {
        Ok(CompactOutcome::Sent { .. }) => Compaction::Sent {
            message_id,
            occupied_tokens,
            threshold,
        },
        Ok(CompactOutcome::Queued { .. }) => Compaction::Queued {
            message_id,
            occupied_tokens,
            threshold,
        },
        Err(reason) => Compaction::Skipped {
            reason: match reason {
                FlipCompactErr::Compact(error) => error.live_message(Timestamp::now()),
                FlipCompactErr::Unavailable(reason) => reason,
            },
        },
    }
}

pub(super) fn ledger_line(
    now: Timestamp,
    by: &str,
    from: Option<&str>,
    to: &str,
    note: &str,
) -> String {
    let transition = match from {
        Some(from) => format!("{from} -> {to}"),
        None => format!("opened {to}"),
    };
    format!(
        "- {} @{by}: {transition} — {}",
        stamp(now),
        note.replace(['\r', '\n'], " ")
    )
}

#[cfg(test)]
mod tests;
