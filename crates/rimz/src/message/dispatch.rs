//! Resolve one owned message request, persist it, and order target fan-out.
//!
//! This module owns live-plus-durable target resolution, rollup-only selection,
//! context folding, condition binding, hook preflight, turn causality, record
//! construction, and the park-vs-live decision. Live attempts delegate receiver
//! recovery to [`super::deliver`]. Agent-originated broadcasts exclude the
//! caller after address resolution, before any fan-out work begins.

use std::collections::BTreeMap;
use std::path::Path;

use super::DeliveryKind;
use jiff::Timestamp;

use crate::Store;
use crate::address::{AddressContext, TargetErr};
use crate::agents::{AgentState, AgentStatus};
use crate::config::effective::ConfiguredSeat;
use crate::config::{HarnessConfig, MachineConfig};
use crate::harness::auto_continue::CardStatus;
use crate::ids::LaneName;
use crate::ids::{AgentKind, MessageId, MuxName};
use crate::message::{MessageDraft, Recipient};
use crate::store::message::{
    AfterCondition, AutoCompact, DeliveryGate, MessageBody, MessageRecord, MessageSender, Premise,
    WhenCondition, env_ms, fresh_boundary_blocker, sender_notice,
};
use crate::store::snapshot::{PaneAgent, SidebarSnapshot, count_rows_materialized};
use crate::store::writer::{BoundaryClaim, ResumeAttempt};
use crate::workspace::ResolvedWorkspace;

use super::{deliver, send};

const RESUME_REGISTER_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);
const RESUME_REGISTER_LIMIT_ENV: &str = "RIMZ_MESSAGE_REGISTER_TIMEOUT_MS";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhenRequest {
    pub address: String,
    pub status: AgentStatus,
    pub dwell_secs: u64,
    pub expression: String,
}

#[derive(Clone, Debug)]
pub enum DispatchMode {
    Interrupt,
    Steer,
    Boundary {
        gate: DeliveryGate,
        not_before: Option<Timestamp>,
        after: Vec<String>,
        when: Vec<WhenRequest>,
    },
}

impl DispatchMode {
    pub fn kind(&self) -> DeliveryKind {
        match self {
            Self::Boundary { .. } => DeliveryKind::Boundary,
            Self::Steer => DeliveryKind::Steer,
            Self::Interrupt => DeliveryKind::Interrupt,
        }
    }

    fn gate(&self) -> DeliveryGate {
        match self {
            Self::Steer | Self::Interrupt => DeliveryGate::Any,
            Self::Boundary { gate, .. } => *gate,
        }
    }
}

pub struct DispatchRequest {
    /// The address the dispatch resolves; unread when `selected` names the
    /// recipients.
    pub target: String,
    pub text: String,
    pub target_scope: Option<String>,
    pub current_channel: AddressContext,
    pub caller: Option<crate::harness::ancestry::CallerIdentity>,
    pub sender: MessageSender,
    pub automated: bool,
    pub allow_fanout: bool,
    pub mux: Option<MuxName>,
    pub force: bool,
    /// An explicit threshold for this dispatch; `None` inherits the
    /// recipient's seat line at enqueue, falling back to `[harness] smart_compact`.
    pub auto_compact: Option<AutoCompact>,
    pub mode: DispatchMode,
    pub resuming_recipient: Option<AgentState>,
    /// Stamped on every recipient's record for its header to say the sender
    /// wants a message back; nothing else reads it.
    pub reply_wanted: bool,
    /// What must still hold for the text to be worth delivering; [`Premise::NONE`] when it
    /// stays true until delivered.
    pub premises: Vec<Premise>,
    /// The run the text is about; delivery withdraws it once that run ends.
    pub about_run: Option<crate::ids::RunId>,
    /// Recipients chosen one by one (`message --filter`, or addresses on
    /// stdin), each resolved here to exactly one agent and sent as one send:
    /// no fan-out consent, no group prefix. Empty for a send to `target`.
    pub selected: Vec<crate::address::selector::Selected>,
}

pub struct DispatchResult {
    pub outcomes: Vec<DispatchOutcome>,
    pub compacted: Vec<String>,
    /// Each recipient the send left out, with why: a selected address that resolved to no
    /// single agent it named, a receiver `drop_unacknowledged_targets` refused, or a
    /// per-target preflight or pane failure inside `dispatch_targets` while the other
    /// targets proceeded.
    pub missed: Vec<(String, String)>,
    /// Each recipient whose message was queued in a fan-out or selection, with why waking
    /// its hibernating pane failed while the other targets proceeded.
    pub wake_warnings: Vec<(String, String)>,
}

/// Each outcome carries the target's bare address as `label` and the agent's name,
/// `None` for a pane-only target, beside it for a receipt to print the two together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    Sent {
        label: String,
        name: Option<String>,
        message_id: MessageId,
        interrupt: super::InterruptConfirmation,
    },
    Queued {
        label: String,
        name: Option<String>,
        message_id: MessageId,
        reason: Option<ParkReason>,
    },
    CompactionPending {
        label: String,
        name: Option<String>,
        message_id: MessageId,
    },
    SkippedWaiting {
        label: String,
        name: Option<String>,
        message_id: MessageId,
        reason: super::InputWait,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParkReason {
    TypingHeld {
        until: Timestamp,
    },
    Status(AgentStatus),
    WaitingOnPrompt,
    PaneHeld,
    /// The provider refuses the receiver's model, or a refusal awaits its usage read.
    ModelHeld(crate::agents::ModelHold),
    ProviderStarting,
    WakeRefused {
        next_at: Timestamp,
    },
    Resuming {
        register_by: Timestamp,
        attempt: ResumeAttempt,
        start: ResumeStart,
    },
    Scheduled(Timestamp),
    After(String),
    When {
        address: String,
        status: AgentStatus,
        dwell_secs: u64,
    },
    Behind(MessageId),
    NoPane,
    /// The hosting lookup does not answer the receiver's bound pane; `blocker` says why.
    NotHosted {
        blocker: String,
    },
    /// An interrupt's receiver left the claim's pane before its text: `cause` says how, and
    /// `pressed` whether the interrupt key went first.
    InterruptWithheld {
        cause: &'static str,
        pressed: bool,
    },
}

impl ParkReason {
    /// The park a fresh send takes for a lookup's no-pane wait.
    fn from_verdict(verdict: deliver::DeliveryVerdict) -> Self {
        match verdict {
            deliver::DeliveryVerdict::NotHosted { blocker } => Self::NotHosted { blocker },
            _ => Self::NoPane,
        }
    }

    fn provider_wait(agent: &AgentState, now: Timestamp) -> Self {
        agent
            .wake_refused_until(now)
            .map_or(Self::ProviderStarting, |next_at| Self::WakeRefused {
                next_at,
            })
    }
}

/// When a resumed child's follow-up is typed, by what the receiver's kind reports on resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeStart {
    /// The kind reports its provider's session start, so delivery waits for it until
    /// `register_by`.
    Reported,
    /// The follow-up is typed one delivery window after the resumed pane is up, or once its
    /// provider reports sooner.
    Timed,
}

impl ResumeStart {
    fn of(kind: &AgentKind) -> Self {
        let Some(definition) = crate::agents::spec_by_kind(kind.as_str()) else {
            return Self::Timed;
        };
        if definition.capabilities.reports_start_on_resume {
            Self::Reported
        } else {
            Self::Timed
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionKind {
    After,
    When,
}

#[derive(Debug, thiserror::Error)]
pub enum ConditionErr {
    #[error("condition target `{address}` cannot be a broadcast")]
    Broadcast {
        kind: ConditionKind,
        address: String,
        expression: String,
    },
    #[error("condition target `{address}` resolved to {matched} agents")]
    Arity {
        kind: ConditionKind,
        address: String,
        expression: String,
        matched: usize,
    },
    #[error("condition target `{address}` has no lifecycle state")]
    NoLifecycle {
        kind: ConditionKind,
        address: String,
        expression: String,
    },
    #[error("after condition names the message recipient")]
    RecipientSelfReference { address: String },
    #[error("cannot resolve condition target `{address}`: {source}")]
    Target {
        kind: ConditionKind,
        address: String,
        expression: String,
        #[source]
        source: Box<TargetErr>,
    },
}

type Result<T> = std::result::Result<T, DispatchErr>;

#[derive(Debug)]
pub struct FanoutMatch {
    /// What the user pastes in place of the target: an agent's paste address or a sessionless
    /// pane's id.
    pub address: String,
    pub agent: Option<AgentState>,
}

#[derive(Debug, thiserror::Error)]
pub enum DispatchErr {
    #[error("the resuming recipient became live before enqueue")]
    RecipientBecameLive,
    #[error(transparent)]
    Recipient(#[from] TargetErr),
    #[error(
        "no other agents in the current channel{suffix}",
        suffix = channel
            .as_ref()
            .map(|channel| format!(" (`#{channel}`)"))
            .unwrap_or_default()
    )]
    NoPeers { channel: Option<String> },
    #[error("target `{target}` matched multiple agents")]
    Fanout {
        target: String,
        matches: Vec<FanoutMatch>,
        /// The matches came from the durable (audit) fallback, not the live snapshot.
        recorded: bool,
    },
    #[error(transparent)]
    Condition(#[from] ConditionErr),
    #[error(transparent)]
    Resolution(#[from] crate::sidebar::produce::ProduceErr),
    #[error(transparent)]
    Store(#[from] crate::store::StoreErr),
    #[error(transparent)]
    Deliver(#[from] deliver::DeliverErr),
    #[error("unknown agent kind `{0}`")]
    UnknownAgentKind(AgentKind),
    #[error(
        "cannot deliver messages to {kind}: it declares no `turn_start` event to confirm delivery; type in the agent's pane instead"
    )]
    NoTurnStartEvent { kind: AgentKind },
    #[error(
        "queued delivery cannot wait for {kind} turn boundaries ({reason}); send when the agent is idle or type in its pane"
    )]
    TurnLifecycleUnsupported { kind: AgentKind, reason: String },
    #[error(
        "queued delivery requires {kind} hooks so messages can deliver at turn boundaries; run `rimz hooks install {kind}`"
    )]
    HooksMissing { kind: AgentKind },
    #[error("{kind} hooks are installed but not trusted ({hooks}); {fix}")]
    HooksUntrusted {
        kind: AgentKind,
        hooks: String,
        fix: String,
    },
    #[error("queued delivery cannot reach {kind}: {reason}; {fix}")]
    HooksDisabled {
        kind: AgentKind,
        reason: String,
        fix: String,
    },
    #[error("`{label}` cannot receive now and has no durable session to park")]
    NoDurableSession { label: String },
    #[error("{label} {reason}")]
    WaitingOnInput {
        label: String,
        reason: super::InputWait,
    },
    #[error(transparent)]
    Login(#[from] crate::agents::RoomLoginErr),
}

pub fn dispatch(
    workspace: &ResolvedWorkspace,
    store: &Store,
    request: DispatchRequest,
) -> Result<DispatchResult> {
    dispatch_inner(workspace, store, request, false)
}

pub(crate) fn dispatch_with_wake_warnings(
    workspace: &ResolvedWorkspace,
    store: &Store,
    request: DispatchRequest,
) -> Result<DispatchResult> {
    dispatch_inner(workspace, store, request, true)
}

fn dispatch_inner(
    workspace: &ResolvedWorkspace,
    store: &Store,
    request: DispatchRequest,
    soft_wake: bool,
) -> Result<DispatchResult> {
    let resuming = request.resuming_recipient.is_some();
    let boundary = request.mode.kind() == DeliveryKind::Boundary || resuming;
    let pending = if boundary {
        store.list_messages()?
    } else {
        Vec::new()
    };
    let selecting = !request.selected.is_empty();
    let cached_snapshot = boundary
        .then(|| {
            store.snapshot_cached().map(|mut snapshot| {
                crate::harness::hibernate::project_hibernation(
                    &mut snapshot,
                    store.paths(),
                    store.runtime_paths(),
                );
                snapshot
            })
        })
        .transpose()?;
    // A selection resolves each address on its own, over the live read.
    let rollup_only = resuming
        || !selecting
            && cached_snapshot.as_ref().is_some_and(|snapshot| {
                targets_all_park_without_live(
                    snapshot,
                    &request.target,
                    request.target_scope.as_deref(),
                    &request.current_channel,
                    &pending,
                    request.mode.gate(),
                    request.force,
                    &CardStatus::new(store),
                )
            });
    let mut snapshot = if rollup_only {
        // Both rollup-only paths require the boundary snapshot above.
        cached_snapshot.expect("rollup-only proof requires cached snapshot")
    } else {
        crate::sidebar::produce::resolution_snapshot(workspace, store, request.mux)?
    };
    // The live read attaches rest certificates only; a limit pause, like every other status
    // the gate reads, needs the context records whoever sends.
    if !rollup_only || resuming {
        snapshot = snapshot
            .with_agent_context(crate::store::agent_context::read_all(store.runtime_paths()));
    }
    // Ordinary delivery excludes ended rows; only the resume doorway names one explicitly.
    snapshot.agents = snapshot
        .agents
        .iter()
        .filter(|agent| agent.ended_at.is_none())
        .chain(request.resuming_recipient.iter())
        .cloned()
        .collect::<Vec<_>>()
        .into();
    count_rows_materialized(snapshot.agents.len() as u64);

    let durable_agents = durable_target_agents(store)?;
    let resolution = ResolutionView {
        snapshot: &snapshot,
        card_status: CardStatus::new(store),
        durable_agents: &durable_agents,
        scope: request.target_scope.as_deref(),
        channel: &request.current_channel,
        project_root: Some(workspace.project_root.as_path()),
        rollup_only,
    };
    let mut missed = Vec::new();
    let (mut targets, recorded) = match request.resuming_recipient.as_ref() {
        Some(child) => (
            vec![ResolvedTarget {
                pane: None,
                agent: Some(child.clone()),
            }],
            true,
        ),
        None if selecting => (
            resolution.resolve_selected(&request.selected, &mut missed),
            false,
        ),
        None => resolution.resolve(&request.target)?,
    };
    if selecting && targets.is_empty() {
        return Ok(DispatchResult {
            outcomes: Vec::new(),
            compacted: Vec::new(),
            missed,
            wake_warnings: Vec::new(),
        });
    }
    let caller_lane = request
        .target_scope
        .as_deref()
        .or(request
            .current_channel
            .channel
            .as_ref()
            .map(LaneName::as_str))
        .map(str::to_owned);
    exclude_broadcast_caller(
        &request.target,
        &mut targets,
        &durable_agents,
        request.caller.as_ref(),
        caller_lane.as_deref(),
    )?;
    if !selecting
        && targets.len() > 1
        && !request.allow_fanout
        && !crate::address::is_broadcast(&request.target)
    {
        return Err(DispatchErr::Fanout {
            target: request.target,
            matches: targets
                .iter()
                .map(|target| target.fanout_match(&snapshot, &request.current_channel))
                .collect(),
            recorded,
        });
    }

    // Decided before a refused receiver leaves: the rest still read a group message.
    let grouped =
        !selecting && (targets.len() > 1 || crate::address::is_broadcast(&request.target));
    let mut refusal = drop_unacknowledged_targets(&mut targets, &snapshot, &mut missed);
    if targets.is_empty() {
        return match refusal {
            Some(refusal) if !selecting => Err(refusal),
            _ => Ok(DispatchResult {
                outcomes: Vec::new(),
                compacted: Vec::new(),
                missed,
                wake_warnings: Vec::new(),
            }),
        };
    }

    let compact_defaults = request
        .auto_compact
        .is_none()
        .then(|| CompactDefaults::load(&workspace.project_root, &snapshot, &targets));
    let mode = prepare_mode(&request, &resolution, &targets, &pending)?;
    let text = if grouped {
        crate::address::group_prefixed(&request.target, &request.text)
    } else {
        request.text
    };
    let in_reply_to = turn_openers_for_sender(&snapshot, &request.sender);
    let state = DispatchState {
        workspace,
        store,
        snapshot: &snapshot,
        card_status: &resolution.card_status,
        pending: &pending,
        scope_channel: request.current_channel.channel.as_ref(),
        in_reply_to: &in_reply_to,
        compact_defaults: compact_defaults.as_ref(),
        soft_wake,
    };
    let batch = dispatch_targets(&state, &targets, &text, &mode, selecting, &mut missed)?;
    if let Some(dispatch_refusal) = batch.refusal {
        refusal = Some(dispatch_refusal);
    }
    if batch.outcomes.is_empty()
        && !selecting
        && let Some(refusal) = refusal
    {
        return Err(refusal);
    }
    Ok(DispatchResult {
        outcomes: batch.outcomes,
        compacted: batch.compacted,
        missed,
        wake_warnings: batch.wake_warnings,
    })
}

#[derive(Clone, Debug)]
struct ResolvedTarget {
    pane: Option<PaneAgent>,
    agent: Option<AgentState>,
}

impl ResolvedTarget {
    fn fanout_match(&self, snapshot: &SidebarSnapshot, reader: &AddressContext) -> FanoutMatch {
        let address = match &self.agent {
            Some(agent) => crate::address::paste_address(agent, snapshot, reader),
            // combine_targets always supplies an agent or a pane.
            None => self
                .pane
                .as_ref()
                .expect("resolved pane target")
                .pane_id
                .to_string(),
        };
        FanoutMatch {
            address,
            agent: self.agent.clone(),
        }
    }

    /// The target's full address. The send receipt prints it, and the record stores it as
    /// `MessageRecord.address` and as the address of each after/when condition, so it stays a
    /// bare, resolvable address: a reader-facing name goes beside it, never inside it.
    fn label(&self, snapshot: &SidebarSnapshot) -> String {
        if let Some(agent) = self.agent.as_ref() {
            let peers = crate::address::addressable_agents(snapshot);
            crate::address::agent_handle(agent, &peers, true)
        } else if let Some(pane) = self.pane.as_ref() {
            format!("@{}", pane.label())
        } else {
            "@agent".to_owned()
        }
    }

    fn name(&self) -> Option<String> {
        self.agent.as_ref().and_then(|agent| agent.name.clone())
    }

    fn bound<'a>(&self, snapshot: &'a SidebarSnapshot) -> Option<&'a AgentState> {
        self.pane
            .as_ref()
            .and_then(|pane| crate::address::pane_binding(snapshot, pane))
            .and_then(|binding| binding.exact_agent)
    }
}

fn exclude_broadcast_caller(
    raw: &str,
    targets: &mut Vec<ResolvedTarget>,
    durable_agents: &[AgentState],
    caller_env: Option<&crate::harness::ancestry::CallerIdentity>,
    channel: Option<&str>,
) -> Result<()> {
    if !crate::address::is_broadcast(raw) {
        return Ok(());
    }
    let Some(caller) = caller_env.and_then(|caller| {
        crate::harness::ancestry::resolve_launch_caller(durable_agents, caller).ok()
    }) else {
        return Ok(());
    };
    let caller_pane = caller.pane.as_ref().map(|pane| &pane.pane_id);
    targets.retain(|target| {
        if target
            .agent
            .as_ref()
            .is_some_and(|agent| caller.card_ref().matches(agent.card_ref()))
        {
            return false;
        }
        target.agent.is_some()
            || !target
                .pane
                .as_ref()
                .is_some_and(|pane| Some(&pane.pane_id) == caller_pane)
    });
    if targets.is_empty() {
        return Err(DispatchErr::NoPeers {
            channel: channel.map(ToOwned::to_owned),
        });
    }
    Ok(())
}

fn durable_target_agents(store: &Store) -> Result<Vec<AgentState>> {
    Ok(store
        .runtime_projection(crate::RuntimeScope::Audit)?
        .agents
        .into_iter()
        .filter(|agent| !agent.is_provider_subagent() && agent.ended_at.is_none())
        .collect())
}

#[expect(
    clippy::too_many_arguments,
    reason = "target resolution carries its snapshot-local status reader"
)]
fn targets_all_park_without_live(
    snapshot: &SidebarSnapshot,
    raw: &str,
    scope: Option<&str>,
    channel: &AddressContext,
    pending: &[MessageRecord],
    gate: DeliveryGate,
    force: bool,
    card_status: &CardStatus,
) -> bool {
    if crate::address::is_broadcast(raw) || crate::address::is_leader(raw) {
        return false;
    }
    let Ok(agents) = crate::address::resolve_many(snapshot, raw, scope, channel) else {
        return false;
    };
    let now = Timestamp::now();
    agents.iter().all(|agent| {
        !agent_needs_live_resolution(pending, agent, gate, force, now, snapshot, card_status)
    })
}

fn agent_needs_live_resolution(
    pending: &[MessageRecord],
    agent: &AgentState,
    gate: DeliveryGate,
    force: bool,
    now: Timestamp,
    snapshot: &SidebarSnapshot,
    card_status: &CardStatus,
) -> bool {
    agent.agent_id.is_provisional()
        || crate::agents::spec_by_kind(agent.kind.as_str())
            .is_some_and(|definition| definition.capabilities.registers_lazily)
        || (deliver::receiver_readiness(agent, gate, force, now, snapshot, card_status)
            .accepts_prompt()
            && fresh_boundary_blocker(pending.iter(), agent.card_ref(), now).is_none())
}

struct PreparedMode {
    kind: DeliveryKind,
    draft: MessageDraft,
    resuming: bool,
}

struct ResolutionView<'a> {
    snapshot: &'a SidebarSnapshot,
    card_status: CardStatus,
    durable_agents: &'a [AgentState],
    scope: Option<&'a str>,
    channel: &'a AddressContext,
    project_root: Option<&'a Path>,
    rollup_only: bool,
}

impl ResolutionView<'_> {
    fn resolve(&self, raw: &str) -> std::result::Result<(Vec<ResolvedTarget>, bool), TargetErr> {
        if crate::address::is_leader(raw) {
            let mut machine = None;
            let project_root = self.project_root.or(self.snapshot.project_root.as_deref());
            let agent = crate::address::resolve_leader(
                self.snapshot,
                raw,
                self.scope,
                self.channel,
                |cohort| {
                    let machine =
                        machine.get_or_insert_with(crate::config::MachineConfig::load_lenient);
                    crate::config::effective::load_team_leader_seat(
                        machine,
                        project_root,
                        cohort.team(),
                        cohort
                            .members
                            .iter()
                            .map(|member| member.profile.as_deref()),
                    )
                },
            )?;
            let pane = (!self.rollup_only)
                .then(|| {
                    crate::address::bind_agent(self.snapshot, agent)
                        .map(|binding| binding.pane.clone())
                })
                .flatten();
            return Ok((
                vec![ResolvedTarget {
                    pane,
                    agent: Some(agent.clone()),
                }],
                false,
            ));
        }
        if self.rollup_only {
            let (agents, recorded) =
                match crate::address::resolve_many(self.snapshot, raw, self.scope, self.channel) {
                    Ok(agents) => (agents, false),
                    Err(_) => (self.durable_targets(raw)?, true),
                };
            return Ok((self.combine_targets(agents, Vec::new()), recorded));
        }
        let agent_result =
            crate::address::resolve_many(self.snapshot, raw, self.scope, self.channel);
        let pane_result =
            crate::address::resolve_targets(self.snapshot, raw, self.scope, self.channel);
        match (agent_result, pane_result) {
            (Ok(agents), Ok(panes)) => Ok((self.combine_targets(agents, panes), false)),
            (Ok(agents), Err(_)) => Ok((self.combine_targets(agents, Vec::new()), false)),
            (Err(_), Ok(panes)) => Ok((self.combine_targets(Vec::new(), panes), false)),
            (Err(_), Err(_)) => self
                .durable_targets(raw)
                .map(|agents| (self.combine_targets(agents, Vec::new()), true)),
        }
    }

    /// Resolve each selected address to exactly one target, the agent it was
    /// selected as when one was named, once per agent; every other address
    /// lands in `missed` with why.
    fn resolve_selected(
        &self,
        selected: &[crate::address::selector::Selected],
        missed: &mut Vec<(String, String)>,
    ) -> Vec<ResolvedTarget> {
        let mut targets: Vec<ResolvedTarget> = Vec::new();
        for recipient in selected {
            let address = &recipient.address;
            let resolved = match self.resolve(address) {
                Ok((resolved, _)) => resolved,
                Err(err) => {
                    missed.push((address.clone(), err.to_string()));
                    continue;
                }
            };
            let [target] = resolved.as_slice() else {
                let reason = format!("names {} agents, not one", resolved.len());
                missed.push((address.clone(), reason));
                continue;
            };
            if let Err(moved) = recipient.check(target.agent.as_ref()) {
                missed.push((address.clone(), moved.to_string()));
                continue;
            }
            let key = target
                .agent
                .as_ref()
                .map(|agent| (&agent.kind, &agent.agent_id));
            let seen = targets.iter().any(|seen| {
                seen.agent
                    .as_ref()
                    .map(|agent| (&agent.kind, &agent.agent_id))
                    == key
                    && (key.is_some() || seen.pane == target.pane)
            });
            if !seen {
                targets.push(target.clone());
            }
        }
        targets
    }

    fn durable_targets<'a>(
        &'a self,
        raw: &str,
    ) -> std::result::Result<Vec<&'a AgentState>, TargetErr> {
        let candidates = self
            .durable_agents
            .iter()
            .filter(|agent| !crate::address::shadowed_by_pane_owner(self.snapshot, agent))
            .collect::<Vec<_>>();
        crate::address::resolve_agents(raw, self.scope, self.channel, &candidates)
    }

    fn combine_targets(
        &self,
        agents: Vec<&AgentState>,
        panes: Vec<&PaneAgent>,
    ) -> Vec<ResolvedTarget> {
        let mut used_panes = vec![false; panes.len()];
        let mut targets = Vec::new();
        for agent in agents {
            let pane_index = panes
                .iter()
                .enumerate()
                .find(|(index, pane)| {
                    !used_panes[*index]
                        && crate::address::pane_binding(self.snapshot, pane)
                            .is_some_and(|binding| binding.matches_agent(agent))
                })
                .map(|(index, _)| index);
            let pane = pane_index.map(|index| {
                used_panes[index] = true;
                panes[index].clone()
            });
            targets.push(ResolvedTarget {
                pane,
                agent: Some(agent.clone()),
            });
        }
        for (index, pane) in panes.into_iter().enumerate() {
            if used_panes[index] {
                continue;
            }
            let binding = crate::address::pane_binding(self.snapshot, pane);
            targets.push(ResolvedTarget {
                pane: Some(pane.clone()),
                agent: binding.and_then(|binding| binding.agent).cloned(),
            });
        }
        targets
    }

    fn condition_target(
        &self,
        kind: ConditionKind,
        address: &str,
        expression: &str,
    ) -> Result<ResolvedTarget> {
        if crate::address::is_broadcast(address) {
            return Err(ConditionErr::Broadcast {
                kind,
                address: address.to_owned(),
                expression: expression.to_owned(),
            }
            .into());
        }
        let (targets, _) = self
            .resolve(address)
            .map_err(|source| ConditionErr::Target {
                kind,
                address: address.to_owned(),
                expression: expression.to_owned(),
                source: Box::new(source),
            })?;
        if targets.len() != 1 {
            return Err(ConditionErr::Arity {
                kind,
                address: address.to_owned(),
                expression: expression.to_owned(),
                matched: targets.len(),
            }
            .into());
        }
        // Arity was checked immediately above.
        let target = targets.into_iter().next().expect("one condition target");
        if target.agent.is_none() {
            return Err(ConditionErr::NoLifecycle {
                kind,
                address: address.to_owned(),
                expression: expression.to_owned(),
            }
            .into());
        }
        Ok(target)
    }
}

fn prepare_mode(
    request: &DispatchRequest,
    resolution: &ResolutionView<'_>,
    recipients: &[ResolvedTarget],
    pending: &[MessageRecord],
) -> Result<PreparedMode> {
    let resuming = request.resuming_recipient.is_some();
    let kind = request.mode.kind();
    if kind == DeliveryKind::Interrupt && !resuming {
        for target in recipients {
            let label = target.label(resolution.snapshot);
            let agent = if target.pane.is_some() {
                target.bound(resolution.snapshot)
            } else {
                target.agent.as_ref()
            }
            .ok_or_else(|| DispatchErr::NoDurableSession {
                label: label.clone(),
            })?;
            if !request.force
                && (agent.effective_status(resolution.snapshot.now) == AgentStatus::Waiting
                    || agent.is_reviewing_permission(resolution.snapshot.now))
            {
                return Err(DispatchErr::WaitingOnInput {
                    label: crate::address::handle_with_name(&label, agent.name.as_deref()),
                    reason: super::InputWait::for_agent(agent, resolution.snapshot.now),
                });
            }
        }
    }
    let gate = request.mode.gate();
    let (not_before, after, when) = match &request.mode {
        DispatchMode::Boundary {
            not_before,
            after,
            when,
            ..
        } => (*not_before, after.as_slice(), when.as_slice()),
        _ => (None, &[][..], &[][..]),
    };
    Ok(PreparedMode {
        kind,
        resuming,
        draft: MessageDraft {
            body: MessageBody::Prompt,
            gate,
            sender: request.sender.clone(),
            automated: request.automated,
            force: request.force,
            auto_compact: request.auto_compact,
            not_before,
            after: resolve_after(resolution, recipients, after, gate, pending)?,
            when: resolve_when(resolution, when)?,
            about_run: request.about_run.clone(),
            reply_wanted: request.reply_wanted,
            premises: request.premises.clone(),
        },
    })
}

fn resolve_after(
    resolution: &ResolutionView<'_>,
    recipients: &[ResolvedTarget],
    addresses: &[String],
    gate: DeliveryGate,
    pending: &[MessageRecord],
) -> Result<Vec<AfterCondition>> {
    let now = Timestamp::now();
    addresses
        .iter()
        .map(|address| {
            let target = resolution.condition_target(ConditionKind::After, address, address)?;
            // Condition target resolution rejects pane-only targets.
            let agent = target.agent.as_ref().expect("condition target validated");
            if recipients.iter().any(|recipient| {
                recipient
                    .agent
                    .as_ref()
                    .is_some_and(|recipient| agent.card_ref().matches(recipient.card_ref()))
            }) {
                return Err(ConditionErr::RecipientSelfReference {
                    address: address.clone(),
                }
                .into());
            }
            let mut condition = AfterCondition {
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                agent_name: agent.name.clone(),
                launch_id: agent.launch_id.clone(),
                address: target.label(resolution.snapshot),
                met_at: None,
            };
            if deliver::evaluate_after_condition(
                &condition,
                gate,
                pending,
                resolution.snapshot,
                now,
                &resolution.card_status,
            )
            .check
            .met
            {
                condition.met_at = Some(now);
            }
            Ok(condition)
        })
        .collect()
}

fn resolve_when(
    resolution: &ResolutionView<'_>,
    requests: &[WhenRequest],
) -> Result<Vec<WhenCondition>> {
    let now = Timestamp::now();
    let delivery_window = MessageBody::Prompt.delivery_window();
    requests
        .iter()
        .map(|request| {
            let target = resolution.condition_target(
                ConditionKind::When,
                &request.address,
                &request.expression,
            )?;
            // Condition target resolution rejects pane-only targets.
            let agent = target.agent.as_ref().expect("condition target validated");
            let mut condition = WhenCondition {
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                agent_name: agent.name.clone(),
                launch_id: agent.launch_id.clone(),
                address: target.label(resolution.snapshot),
                status: request.status,
                dwell_secs: request.dwell_secs,
                met_at: None,
            };
            if deliver::evaluate_when_condition(
                &condition,
                resolution.snapshot,
                now,
                delivery_window,
            )
            .check
            .met
            {
                condition.met_at = Some(now);
            }
            Ok(condition)
        })
        .collect()
}

#[derive(Default)]
struct CompactDefaults {
    harness: HarnessConfig,
    launch: Option<crate::config::effective::LaunchAgents>,
}

impl CompactDefaults {
    fn load(root: &Path, snapshot: &SidebarSnapshot, targets: &[ResolvedTarget]) -> Self {
        Self::load_with(
            root,
            snapshot,
            targets,
            HarnessConfig::load_smart_compact_lenient,
            MachineConfig::load_lenient,
        )
    }

    fn load_with<M: std::borrow::Borrow<MachineConfig>>(
        root: &Path,
        snapshot: &SidebarSnapshot,
        targets: &[ResolvedTarget],
        load_smart_compact: impl FnOnce() -> Option<AutoCompact>,
        load_machine: impl FnOnce() -> M,
    ) -> Self {
        let has_agent = targets
            .iter()
            .any(|target| target.agent.is_some() || target.bound(snapshot).is_some());
        if !has_agent {
            let mut defaults = Self::default();
            defaults.harness.smart_compact = load_smart_compact();
            return defaults;
        }
        let machine = load_machine();
        let machine = machine.borrow();
        let launch = crate::config::effective::load_seat_tables(machine, Some(root));
        Self {
            harness: machine.harness.clone(),
            launch: Some(launch),
        }
    }

    fn resolve_for(
        &self,
        target: &ResolvedTarget,
        snapshot: &SidebarSnapshot,
    ) -> Option<AutoCompact> {
        target
            .agent
            .as_ref()
            .or_else(|| target.bound(snapshot))
            .map_or(self.harness.smart_compact, |agent| {
                agent.tune.smart_compact().unwrap_or_else(|| {
                    let Some(launch) = &self.launch else {
                        return self.harness.smart_compact;
                    };
                    let teams = launch.teams_for_agent(agent, snapshot.agents.iter());
                    ConfiguredSeat::from(agent).smart_compact(
                        teams,
                        &launch.profiles,
                        &launch.subagent_profiles,
                        &self.harness,
                    )
                })
            })
    }
}

struct DispatchState<'a> {
    workspace: &'a ResolvedWorkspace,
    store: &'a Store,
    snapshot: &'a SidebarSnapshot,
    card_status: &'a CardStatus,
    pending: &'a [MessageRecord],
    scope_channel: Option<&'a LaneName>,
    in_reply_to: &'a [MessageId],
    compact_defaults: Option<&'a CompactDefaults>,
    soft_wake: bool,
}

impl DispatchState<'_> {
    fn enqueue(
        &self,
        target: &ResolvedTarget,
        pane: Option<&PaneAgent>,
        text: &str,
        mode: &PreparedMode,
        handle: &str,
    ) -> Result<(MessageRecord, Option<ParkReason>)> {
        let recipient = match (target.agent.as_ref(), pane) {
            (Some(agent), pane) => Recipient::Agent { agent, pane },
            (None, Some(pane)) => Recipient::Pane {
                pane,
                bound: target.bound(self.snapshot),
            },
            (None, None) => {
                return Err(DispatchErr::NoDurableSession {
                    label: handle.to_owned(),
                });
            }
        };
        let mut message = mode
            .draft
            .record(
                self.workspace.workspace_id.clone(),
                recipient,
                self.scope_channel,
                text,
                Some(handle),
            )
            .with_in_reply_to(self.in_reply_to.to_vec());
        // The steer itself is forced by its `LiveSend`. Its retry, or its delivery to a child it
        // resumes, is a boundary send, whose keys could answer a prompt the steer's chord spares,
        // so the record keeps no force.
        if mode.kind == DeliveryKind::Steer && super::prompt_chord(&message.kind).is_some() {
            message.force = false;
        }
        if let Some(defaults) = self.compact_defaults {
            message.auto_compact = defaults.resolve_for(target, self.snapshot);
        }
        if mode.resuming {
            message.register_by = Some(
                message.enqueued_at
                    + env_ms(RESUME_REGISTER_LIMIT_ENV).unwrap_or(RESUME_REGISTER_LIMIT),
            );
            let Some((message, attempt)) = self
                .store
                .queue_resuming_message(&message, &self.workspace.session_name)?
            else {
                return Err(DispatchErr::RecipientBecameLive);
            };
            let reason = message.register_by.map(|register_by| ParkReason::Resuming {
                register_by,
                attempt,
                start: ResumeStart::of(&message.kind),
            });
            return Ok((message, reason));
        }
        if pane.is_some() {
            #[cfg(feature = "testkit")]
            crate::testkit::rendezvous("RIMZ_TEST_FRESH_SEND_BEFORE_CLAIM");
            if mode.kind == DeliveryKind::Boundary && target.agent.is_some() {
                let claim = self.store.queue_boundary_message(
                    &message,
                    &self.workspace.session_name,
                    Timestamp::now(),
                )?;
                return Ok(match claim {
                    BoundaryClaim::Claimed(message) => (message, None),
                    BoundaryClaim::Parked { message, blocker } => {
                        (message, Some(ParkReason::Behind(blocker)))
                    }
                });
            }
            let claimed = self.store.queue_claimed_message(
                &message,
                &self.workspace.session_name,
                Timestamp::now(),
            )?;
            return Ok((claimed, None));
        }
        self.store
            .queue_message(&message, &self.workspace.session_name)?;
        Ok((message, None))
    }
}

/// Moves each target whose kind lacks a native `turn_started` signal out of `targets` and into
/// `missed`, and returns the last refusal: no hook acknowledges the pane write, so the record
/// would stay unconfirmed and be typed again on every retry.
fn drop_unacknowledged_targets(
    targets: &mut Vec<ResolvedTarget>,
    snapshot: &SidebarSnapshot,
    missed: &mut Vec<(String, String)>,
) -> Option<DispatchErr> {
    let mut refusal = None;
    targets.retain(|target| {
        let kind = target
            .agent
            .as_ref()
            .map(|agent| &agent.kind)
            .or_else(|| target.pane.as_ref().map(|pane| &pane.kind));
        let Some(spec) = kind.and_then(|kind| crate::agents::spec_by_kind(kind.as_str())) else {
            return true;
        };
        if spec.capabilities.native_signals.turn_started {
            return true;
        }
        let err = DispatchErr::NoTurnStartEvent {
            kind: spec.kind_id(),
        };
        missed.push((target.label(snapshot), err.to_string()));
        refusal = Some(err);
        false
    });
    refusal
}

enum PreflightMiss {
    Error(DispatchErr),
    Cached(String),
}

fn preflight_parked_target(
    target: &ResolvedTarget,
    handle: &str,
    preflighted_logins: &mut BTreeMap<crate::ids::LoginKey, std::result::Result<(), String>>,
) -> std::result::Result<(), PreflightMiss> {
    let Some(agent) = target.agent.as_ref() else {
        return Err(PreflightMiss::Error(DispatchErr::NoDurableSession {
            label: handle.to_owned(),
        }));
    };
    let key = agent.login_key();
    if let Some(cached) = preflighted_logins.get(&key) {
        return cached.clone().map_err(PreflightMiss::Cached);
    }
    let result = crate::agents::session_login_env(&agent.kind, agent.login.as_ref())
        .map_err(DispatchErr::from)
        .and_then(|login_env| preflight_queue_hooks(agent, &login_env));
    match result {
        Ok(()) => {
            preflighted_logins.insert(key, Ok(()));
            Ok(())
        }
        Err(err) => {
            preflighted_logins.insert(key, Err(err.to_string()));
            Err(PreflightMiss::Error(err))
        }
    }
}

fn is_per_target_err(err: &DispatchErr) -> bool {
    match err {
        DispatchErr::NoDurableSession { .. } => true,
        DispatchErr::Deliver(deliver::DeliverErr::Send(send_err)) => match send_err {
            send::SendErr::Mux(_)
            | send::SendErr::TypingHeld { .. }
            | send::SendErr::Deferred { .. }
            | send::SendErr::Unsupported { .. } => true,
            send::SendErr::Hibernate(err) => matches!(
                err,
                crate::harness::hibernate::HibernateErr::ReleaseFrozen(_)
                    | crate::harness::hibernate::HibernateErr::StopTimeout
            ),
            send::SendErr::Store(_) => false,
        },
        _ => false,
    }
}

fn wake_parked_pane(
    state: &DispatchState<'_>,
    pane_id: &crate::ids::PaneId,
    mode: &PreparedMode,
    outcome: &mut DispatchOutcome,
) -> Result<()> {
    match crate::harness::hibernate::wake_pane(
        state.store,
        pane_id,
        crate::harness::hibernate::WakeCause::Message,
    )
    .map_err(|err| deliver::DeliverErr::from(send::SendErr::from(err)))?
    {
        crate::harness::hibernate::Woken::Resuming { .. } => {}
        crate::harness::hibernate::Woken::NotHibernating => {
            if let DispatchOutcome::Queued {
                label,
                name,
                message_id,
                ..
            } = outcome
                && let deliver::DeliveryReport::Sent { interrupt } = deliver::deliver_one_report(
                    state.workspace,
                    state.store,
                    message_id,
                    Some(pane_id.mux()),
                    fallback_delivery_policy(mode),
                )?
            {
                *outcome = DispatchOutcome::Sent {
                    label: label.clone(),
                    name: name.clone(),
                    message_id: message_id.clone(),
                    interrupt,
                };
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct DispatchBatch {
    outcomes: Vec<DispatchOutcome>,
    compacted: Vec<String>,
    wake_warnings: Vec<(String, String)>,
    refusal: Option<DispatchErr>,
}

fn dispatch_targets(
    state: &DispatchState<'_>,
    targets: &[ResolvedTarget],
    text: &str,
    mode: &PreparedMode,
    selecting: bool,
    missed: &mut Vec<(String, String)>,
) -> Result<DispatchBatch> {
    dispatch_targets_with_wake(
        state,
        targets,
        text,
        mode,
        selecting,
        missed,
        wake_parked_pane,
    )
}

fn dispatch_targets_with_wake(
    state: &DispatchState<'_>,
    targets: &[ResolvedTarget],
    text: &str,
    mode: &PreparedMode,
    selecting: bool,
    missed: &mut Vec<(String, String)>,
    mut wake: impl FnMut(
        &DispatchState<'_>,
        &crate::ids::PaneId,
        &PreparedMode,
        &mut DispatchOutcome,
    ) -> Result<()>,
) -> Result<DispatchBatch> {
    let now = Timestamp::now();
    let fanout = targets.len() > 1 || !missed.is_empty() || selecting;
    let decisions = targets
        .iter()
        .map(|target| {
            dispatch_decision(
                state.snapshot,
                state.pending,
                target,
                mode,
                now,
                state.card_status,
            )
        })
        .collect::<Vec<_>>();
    let mut live_send = send::LiveSend::new(mode.draft.force, mode.kind);
    let mut preflighted_logins = BTreeMap::new();
    let mut outcomes = Vec::with_capacity(targets.len());
    let mut compacted = Vec::new();
    let mut wake_warnings = Vec::new();
    let mut refusal = None;
    for (target, decision) in targets.iter().zip(decisions) {
        let bound = target.bound(state.snapshot);
        let mut wake_after_park: Option<crate::ids::PaneId> = None;
        let decision = match (decision, &target.pane) {
            (DispatchDecision::Live, Some(pane)) => {
                // Read before the enqueue-and-claim: a receiver the lookup does not answer in
                // its bound pane parks, as one with no pane does.
                if let Some(wait) = deliver::hosting_wait(state.workspace, state.store, pane, bound)
                {
                    DispatchDecision::Parked {
                        reason: Some(ParkReason::from_verdict(wait)),
                    }
                } else {
                    DispatchDecision::Live
                }
            }
            (
                DispatchDecision::Parked {
                    reason: Some(ParkReason::ProviderStarting),
                },
                Some(pane),
            ) => {
                if let Some(wait) = deliver::hosting_wait(state.workspace, state.store, pane, bound)
                {
                    DispatchDecision::Parked {
                        reason: Some(ParkReason::from_verdict(wait)),
                    }
                } else {
                    if bound
                        .or(target.agent.as_ref())
                        .is_some_and(AgentState::is_hibernating)
                    {
                        wake_after_park = Some(pane.pane_id.clone());
                    }
                    DispatchDecision::Parked {
                        reason: Some(ParkReason::ProviderStarting),
                    }
                }
            }
            (decision, _) => decision,
        };
        let handle = target.label(state.snapshot);
        let outcome_result = match decision {
            DispatchDecision::Parked { reason } => {
                if let Err(miss) = preflight_parked_target(target, &handle, &mut preflighted_logins)
                {
                    let reason = match miss {
                        PreflightMiss::Error(err) => {
                            let reason = err.to_string();
                            refusal = Some(err);
                            reason
                        }
                        PreflightMiss::Cached(reason) => reason,
                    };
                    missed.push((handle, reason));
                    continue;
                }
                dispatch_parked(state, target, text, mode, handle.clone(), reason)
            }
            DispatchDecision::Live => dispatch_live(
                state,
                &mut live_send,
                &mut compacted,
                target,
                handle.clone(),
                text,
                mode,
            ),
        };
        let mut outcome = match outcome_result {
            Ok(outcome) => outcome,
            Err(err) if is_per_target_err(&err) => {
                missed.push((handle, err.to_string()));
                refusal = Some(err);
                continue;
            }
            Err(err) => return Err(err),
        };
        if let Some(pane_id) = wake_after_park
            && let Err(err) = wake(state, &pane_id, mode, &mut outcome)
        {
            if (fanout && is_per_target_err(&err)) || state.soft_wake {
                let reason = match &outcome {
                    DispatchOutcome::Queued { message_id, .. } => {
                        format!("queued ({}), wake failed: {err}", message_id.shown())
                    }
                    _ => format!("wake failed: {err}"),
                };
                wake_warnings.push((handle, reason));
            } else {
                return Err(err);
            }
        }
        outcomes.push(outcome);
    }
    Ok(DispatchBatch {
        outcomes,
        compacted,
        wake_warnings,
        refusal,
    })
}

fn fallback_delivery_policy(mode: &PreparedMode) -> deliver::DeliveryPolicy {
    match mode.kind {
        DeliveryKind::Boundary => deliver::DeliveryPolicy::Boundary,
        DeliveryKind::Steer => deliver::DeliveryPolicy::Steer {
            force: mode.draft.force,
        },
        DeliveryKind::Interrupt => deliver::DeliveryPolicy::Interrupt {
            force: mode.draft.force,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DispatchDecision {
    Live,
    Parked { reason: Option<ParkReason> },
}

fn dispatch_decision(
    snapshot: &SidebarSnapshot,
    pending: &[MessageRecord],
    target: &ResolvedTarget,
    mode: &PreparedMode,
    now: Timestamp,
    card_status: &CardStatus,
) -> DispatchDecision {
    if mode.resuming {
        return DispatchDecision::Parked { reason: None };
    }
    if mode.kind != DeliveryKind::Boundary {
        if target.pane.is_none() {
            return DispatchDecision::Parked {
                reason: Some(ParkReason::NoPane),
            };
        }
        if let Some(agent) = target
            .bound(snapshot)
            .or(target.agent.as_ref())
            .filter(|agent| super::provider_start_pending(agent, mode.kind, false, now))
        {
            return DispatchDecision::Parked {
                reason: Some(ParkReason::provider_wait(agent, now)),
            };
        }
        return DispatchDecision::Live;
    }
    if let Some(not_before) = mode.draft.not_before {
        return DispatchDecision::Parked {
            reason: Some(ParkReason::Scheduled(not_before)),
        };
    }
    if let Some(condition) = mode
        .draft
        .after
        .iter()
        .find(|condition| condition.met_at.is_none())
    {
        return DispatchDecision::Parked {
            reason: Some(ParkReason::After(condition.address.clone())),
        };
    }
    if let Some(condition) = mode
        .draft
        .when
        .iter()
        .find(|condition| condition.met_at.is_none())
    {
        return DispatchDecision::Parked {
            reason: Some(ParkReason::When {
                address: condition.address.clone(),
                status: condition.status,
                dwell_secs: condition.dwell_secs,
            }),
        };
    }
    let readiness_agent = if target.pane.is_some() {
        target.bound(snapshot)
    } else {
        target.agent.as_ref()
    };
    if let Some(agent) = readiness_agent {
        let readiness = deliver::receiver_readiness(
            agent,
            mode.draft.gate,
            mode.draft.force,
            now,
            snapshot,
            card_status,
        );
        if !readiness.accepts_prompt() {
            let reason = if let Some(hold) = readiness.held {
                ParkReason::ModelHeld(hold)
            } else if !readiness.waiting {
                ParkReason::Status(readiness.status)
            } else if super::InputWait::for_agent(agent, now) == super::InputWait::TurnEnded {
                ParkReason::PaneHeld
            } else {
                ParkReason::WaitingOnPrompt
            };
            return DispatchDecision::Parked {
                reason: Some(reason),
            };
        }
        if super::provider_start_pending(agent, DeliveryKind::Boundary, false, now) {
            return DispatchDecision::Parked {
                reason: Some(ParkReason::provider_wait(agent, now)),
            };
        }
    }
    if let Some(agent) = target.agent.as_ref()
        && let Some(blocker) = fresh_boundary_blocker(pending.iter(), agent.card_ref(), now)
    {
        return DispatchDecision::Parked {
            reason: Some(ParkReason::Behind(blocker.message_id.clone())),
        };
    }
    if target.pane.is_none() {
        return DispatchDecision::Parked {
            reason: Some(ParkReason::NoPane),
        };
    }
    DispatchDecision::Live
}

fn dispatch_live(
    state: &DispatchState<'_>,
    live_send: &mut send::LiveSend,
    compacted: &mut Vec<String>,
    target: &ResolvedTarget,
    handle: String,
    text: &str,
    mode: &PreparedMode,
) -> Result<DispatchOutcome> {
    let Some(pane) = target.pane.as_ref() else {
        return Err(DispatchErr::NoDurableSession { label: handle });
    };
    let bound = target.bound(state.snapshot);
    let (message, reason) = state.enqueue(target, Some(pane), text, mode, &handle)?;
    if reason.is_some() {
        return Ok(DispatchOutcome::Queued {
            label: handle,
            name: target.name(),
            message_id: message.message_id,
            reason,
        });
    }
    let message_id = message.message_id.clone();
    match deliver::execute_attempt(
        deliver::Attempt {
            workspace: state.workspace,
            store: state.store,
            snapshot: state.snapshot,
            target: pane,
            bound,
            card_status: state.card_status,
            records: std::slice::from_ref(&message),
            source: deliver::AttemptSource::Fresh {
                durable_receiver: target.agent.is_some(),
            },
        },
        live_send,
    )? {
        deliver::AttemptOutcome::Sent {
            compacted: was_compacted,
            interrupt,
        } => {
            if was_compacted {
                compacted.push(handle.clone());
            }
            Ok(DispatchOutcome::Sent {
                label: handle,
                name: target.name(),
                message_id,
                interrupt,
            })
        }
        deliver::AttemptOutcome::SkippedWaiting(reason) => Ok(DispatchOutcome::SkippedWaiting {
            label: handle,
            name: target.name(),
            message_id,
            reason,
        }),
        deliver::AttemptOutcome::Queued => Ok(DispatchOutcome::Queued {
            label: handle,
            name: target.name(),
            message_id,
            reason: None,
        }),
        deliver::AttemptOutcome::InterruptWithheld { cause, pressed } => {
            Ok(DispatchOutcome::Queued {
                label: handle,
                name: target.name(),
                message_id,
                reason: Some(ParkReason::InterruptWithheld { cause, pressed }),
            })
        }
        deliver::AttemptOutcome::TypingHeld { until } => Ok(DispatchOutcome::Queued {
            label: handle,
            name: target.name(),
            message_id,
            reason: Some(ParkReason::TypingHeld { until }),
        }),
        deliver::AttemptOutcome::Deferred(deferral) => Ok(DispatchOutcome::Queued {
            label: handle,
            name: target.name(),
            message_id,
            reason: Some(match deferral {
                send::Deferral::Status(status) => ParkReason::Status(status),
                send::Deferral::ProviderStarting => ParkReason::ProviderStarting,
                send::Deferral::ModelHeld(hold) => ParkReason::ModelHeld(hold),
            }),
        }),
        deliver::AttemptOutcome::CompactionPending => Ok(DispatchOutcome::CompactionPending {
            label: handle,
            name: target.name(),
            message_id,
        }),
    }
}

fn dispatch_parked(
    state: &DispatchState<'_>,
    target: &ResolvedTarget,
    text: &str,
    mode: &PreparedMode,
    handle: String,
    reason: Option<ParkReason>,
) -> Result<DispatchOutcome> {
    let (message, queued_reason) = state.enqueue(target, None, text, mode, &handle)?;
    Ok(DispatchOutcome::Queued {
        label: handle,
        name: target.name(),
        message_id: message.message_id,
        reason: queued_reason.or(reason),
    })
}

fn preflight_queue_hooks(agent: &AgentState, login_env: &BTreeMap<String, String>) -> Result<()> {
    let Some(adapter) = crate::agents::find_definition(agent.kind.as_str()) else {
        return Err(DispatchErr::UnknownAgentKind(agent.kind.clone()));
    };
    match crate::agents::preflight_hooks(
        adapter,
        login_env,
        crate::agents::TurnLifecycleNeed::Required,
    ) {
        Ok(()) => Ok(()),
        Err(crate::agents::HookPreflightErr::HooksMissing) => Err(DispatchErr::HooksMissing {
            kind: agent.kind.clone(),
        }),
        Err(crate::agents::HookPreflightErr::HooksUntrusted { hooks, fix }) => {
            Err(DispatchErr::HooksUntrusted {
                kind: agent.kind.clone(),
                hooks,
                fix,
            })
        }
        Err(crate::agents::HookPreflightErr::HooksDisabled { reason, fix }) => {
            Err(DispatchErr::HooksDisabled {
                kind: agent.kind.clone(),
                reason,
                fix,
            })
        }
        Err(crate::agents::HookPreflightErr::TurnLifecycleUnsupported { reason }) => {
            Err(DispatchErr::TurnLifecycleUnsupported {
                kind: agent.kind.clone(),
                reason,
            })
        }
    }
}

fn turn_openers_for_sender(snapshot: &SidebarSnapshot, sender: &MessageSender) -> Vec<MessageId> {
    sender_notice::resolve_sender(sender, &snapshot.agents)
        .and_then(|agent| agent.context.as_ref())
        .map(|context| context.turn_opened_by.clone())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "dispatch/tests.rs"]
mod tests;
