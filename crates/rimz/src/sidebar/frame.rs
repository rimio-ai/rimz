//! Typed live pane topology published by the sidebar producer.
//!
//! The mux seam remains a flat [`PaneRef`] list because
//! non-sidebar callers route by pane. The sidebar producer lifts that list into
//! tabs/windows, keeps process state as one record, and publishes the topology
//! as cache-class `snapshot.json`. The frame admits every rendered sidebar
//! card; store, sidecars, and realtime events only enrich cards whose pane is
//! present here.

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::diag::focus_trace::FocusOrigin;
use crate::diag::record::DiagEvent;
use crate::ids::{AgentKind, AgentSessionId, PaneId, ViewId, ViewKind};
use crate::pane::{ElevatedAgent, PaneRef};
use crate::store::snapshot::{PresenceSample, SidebarOwnView};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneFrame {
    pub produced_at_ms: u64,
    /// When the pane source observed the topology. A zero value can appear
    /// only when an old build's frame is read once across a reload; cache reads
    /// normalize it to `produced_at_ms`.
    #[serde(default)]
    pub observed_at_ms: u64,
    /// Monotonic identity of the topology-bearing frame section, bumped only by
    /// topology publications; the tab-rename memo keys on it. Missing on a
    /// mixed-build legacy frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology_stamp_ms: Option<u64>,
    /// Build id of the producer that assembled this frame
    /// ([`crate::build_id`]); absent when the running image is unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub session_name: String,
    pub tabs: Vec<TabFrame>,
    /// Panes retained from the prior published frame because the latest pane
    /// source omitted them while process liveness still proved them alive.
    /// Empty on healthy frames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_panes: Vec<CarriedPane>,
    /// Panes attached clients are currently viewing, one per client. Assembly
    /// uses this as focus-register input before publishing it for snapshot
    /// enrichment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub viewed_panes: Vec<PaneId>,
    /// Full native attached-client observations retained for action fences.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_views: Vec<crate::pane::ClientPaneView>,
    /// Non-normal room modes per attached client; absence means normal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_modes: Vec<crate::pane::ClientRoomMode>,
    /// Clients that draw pane output but route no view (tmux's read-only
    /// share); only the renderer's client attach count reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) unrouted_clients: Vec<crate::ids::MuxClientId>,
    /// Session-global latest focused pane resolved from fresh client views or
    /// a backend register derived from those views.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_pane: Option<PaneId>,
    #[serde(default)]
    pub(crate) focus_origin: FocusOrigin,
    #[serde(default)]
    pub(crate) client_view_fresh: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) client_sample_withheld: bool,
    /// When the source behind `viewed_panes` and `client_views` observed them;
    /// absent when carried over (`!client_view_fresh`) or withheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) client_view_at_ms: Option<u64>,
    /// When the source behind `presence.client_views` observed them; absent
    /// when carried over without a fresh observation or withheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) presence_views_at_ms: Option<u64>,
    /// Producer-sampled session presence. Absent on fallback paths that could
    /// not read the per-client mux state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<PresenceSample>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarriedPane {
    pub pane_id: PaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ticks: Option<u64>,
    pub carried_since_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabFrame {
    pub view_id: ViewId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    pub kind: ViewKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub naming: crate::mux::tab_name::ViewNaming,
    pub panes: Vec<PaneState>,
    /// The non-sidebar pane of this tab the host most recently saw holding a
    /// client's focus: set by a fresh client view at assembly, a presence
    /// re-sample, or a recorded focus event; carried by pane id across
    /// assemblies while that pane stays a non-sidebar pane of the tab that
    /// holds it, and dropped once it closes or turns sidebar. Absent when no
    /// focus was seen. Split, zoom, and return from the sidebar go here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_pane: Option<PaneId>,
    /// When the pull or event behind `work_pane` was taken, so an event older
    /// than a pull never overrides it. Memory-only: a frame read from disk
    /// starts at zero.
    #[serde(skip)]
    pub(crate) work_pane_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneState {
    pub pane_id: PaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at_ms: Option<u64>,
    /// Non-advancing TTL anchor for a hosted-agent stamp restored from the
    /// prior frame after a transient process scan miss.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_carry_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_floating: bool,
    pub current: PaneProcess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PaneProcess>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<u32>,
    #[serde(default, skip_serializing_if = "PaneMetrics::is_empty")]
    pub metrics: PaneMetrics,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneProcess {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Full `/proc` cmdline of the matched foreground process when the mux
    /// reports only a program basename. Display-only; never an identity key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_cmdline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// Known agent kind proven from a single-child process-tree walk below the
    /// pane root. This identity stays separate from the mux command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_process_start: Option<Timestamp>,
    /// Pid of the hosted CLI the walk proved: the pane root itself or a process
    /// below it. Stamped, carried and cleared with the hosted kind and start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_session_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevated_agent: Option<ElevatedAgent>,
}

/// Producer-sampled resource figures for one pane's process tree —
/// display-only, written by the metrics cadence and projected onto process
/// rows. The CPU/memory/IO figures publish together once two same-tenant
/// `/proc` samples complete them, never as a partial set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneMetrics {
    /// The sampler's stuck verdict only — `Some(Stuck)` when `/proc` reported a
    /// repeated zombie or uninterruptible sleep, else `None`. Idle-vs-busy is
    /// never carried here; the fold classifies it from the pane's program
    /// (`store::snapshot::process`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_state: Option<crate::store::snapshot::ProcessState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_bps: Option<u64>,
}

impl PaneMetrics {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl PaneFrame {
    /// Views holding two or more sidebar chrome panes, by the predicate
    /// [`SidebarOwnView::from_frame`] tells siblings apart with.
    pub(crate) fn duplicate_sidebar_views(&self) -> impl Iterator<Item = &ViewId> {
        self.tabs
            .iter()
            .filter(|tab| {
                tab.panes
                    .iter()
                    .filter(|pane| pane_is_sidebar_chrome(pane))
                    .nth(1)
                    .is_some()
            })
            .map(|tab| &tab.view_id)
    }

    /// Each tab's remembered work pane ([`TabFrame::work_pane`]).
    pub fn work_panes(&self) -> impl Iterator<Item = &PaneId> {
        self.tabs.iter().filter_map(|tab| tab.work_pane.as_ref())
    }

    /// Remember `pane` as its tab's work pane, seen focused at `at_ms`. A
    /// sidebar, a pane no tab holds, and an observation older than the one
    /// behind the tab's current value change nothing. Returns whether the
    /// remembered pane changed.
    pub(super) fn remember_work_pane(&mut self, pane: &PaneId, at_ms: u64) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|tab| {
            tab.panes
                .iter()
                .any(|state| state.pane_id == *pane && !pane_is_sidebar_chrome(state))
        }) else {
            return false;
        };
        if at_ms < tab.work_pane_at_ms {
            return false;
        }
        tab.work_pane_at_ms = at_ms;
        tab.work_pane.replace(pane.clone()).as_ref() != Some(pane)
    }

    pub fn to_pane_refs(&self) -> Vec<PaneRef> {
        #[cfg(any(test, feature = "testkit"))]
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::PaneFrameToRefs);
        self.tabs
            .iter()
            .flat_map(|tab| {
                tab.panes
                    .iter()
                    .map(move |pane| self.pane_ref_for_state(tab, pane))
            })
            .collect()
    }

    pub(super) fn pane_metrics(&self) -> impl Iterator<Item = (PaneId, PaneMetrics)> + '_ {
        self.pane_states()
            .map(|pane| (pane.pane_id.clone(), pane.metrics))
    }

    pub(super) fn pane_states(&self) -> impl Iterator<Item = &PaneState> {
        self.tabs.iter().flat_map(|tab| tab.panes.iter())
    }

    pub(super) fn pane_states_mut(&mut self) -> impl Iterator<Item = &mut PaneState> {
        self.tabs.iter_mut().flat_map(|tab| tab.panes.iter_mut())
    }

    pub(super) fn rotate_against_prior(&mut self, prior: &PaneFrame) {
        let prior_by_pane: HashMap<PaneId, &PaneState> = prior
            .pane_states()
            .map(|pane| (pane.pane_id.clone(), pane))
            .collect();
        for pane in self.pane_states_mut() {
            if let Some(prior) = prior_by_pane.get(&pane.pane_id) {
                pane.rotate_on_process_change(prior);
            }
        }
    }

    fn pane_ref_for_state(&self, tab: &TabFrame, pane: &PaneState) -> PaneRef {
        PaneRef {
            pane_id: pane.pane_id.clone(),
            session_name: self.session_name.clone(),
            view_id: Some(tab.view_id.to_string()),
            view_kind: Some(tab.kind),
            view_name: tab.name.clone(),
            title: pane.title.clone(),
            is_floating: pane.is_floating,
            command: pane.current.command.clone(),
            foreground_cmdline: pane.current.foreground_cmdline.clone(),
            spawn_command: pane.current.spawn_command.clone(),
            cwd: pane.current.cwd.clone(),
            pane_pid: pane.current.pid,
            pane_process_start: pane.current.started_at,
            hosted_agent_kind: pane.current.hosted_agent_kind.clone(),
            hosted_agent_process_start: pane.current.hosted_agent_process_start,
            resumed_session_id: pane.current.resumed_session_id.clone(),
            elevated_agent: pane.current.elevated_agent.clone(),
            first_seen_at_ms: pane.first_seen_at_ms,
        }
    }
}

impl PaneState {
    /// Join this fresh pane state to the prior frame's state for the same pane
    /// id. A changed spawn command, pid, or process start is a new tenant: the
    /// prior current process rotates to `previous` and the fresh record stands
    /// clean. A stable identity repairs raced-null mux fields (`spawn_command`,
    /// `cwd`, `started_at`) from the prior read and carries `previous` along.
    /// Foreground command repair is narrower: idle commands and agent hosts may
    /// be restored freely, but active commands require a known same pane-root
    /// pid. Zellij topology carries the plugin-probed root pid when available,
    /// and tmux reports its stable pane root. The producer reconciles carried
    /// active commands against the root process tree so an exited task does
    /// not keep rendering as busy.
    ///
    /// `current.pid` is never backfilled here: when the mux supplies no root
    /// pid, only the metrics layer's `starttime` pid-reuse guard may restore a
    /// cached binding ([`super::produce`]'s metrics module). A rotation carry
    /// would republish a stale binding without ever revalidating it.
    fn rotate_on_process_change(&mut self, prior: &PaneState) {
        let spawn_changed = match (
            self.current.spawn_command.as_deref(),
            prior.current.spawn_command.as_deref(),
        ) {
            (Some(fresh), Some(previous)) => fresh != previous,
            _ => false,
        };
        let pid_changed = match (self.current.pid, prior.current.pid) {
            (Some(fresh), Some(previous)) => fresh != previous,
            _ => false,
        };
        let start_changed = match (self.current.started_at, prior.current.started_at) {
            (Some(fresh), Some(previous)) => fresh != previous,
            _ => false,
        };
        if spawn_changed || pid_changed || start_changed {
            self.previous = Some(prior.current.clone());
            return;
        }

        self.first_seen_at_ms = prior.first_seen_at_ms;
        self.previous = prior.previous.clone();
        if self.current.command.is_none() {
            let prior_is_idle = prior
                .current
                .command
                .as_deref()
                .is_none_or(|command| !crate::store::snapshot::process_is_active(command));
            let same_known_pid = matches!(
                (self.current.pid, prior.current.pid),
                (Some(fresh), Some(previous)) if fresh == previous
            );
            if prior_is_idle || same_known_pid {
                self.current.command = prior.current.command.clone();
                self.current.foreground_cmdline = prior.current.foreground_cmdline.clone();
            }
        }
        if self.current.spawn_command.is_none() {
            self.current.spawn_command = prior.current.spawn_command.clone();
        }
        if self.current.cwd.is_none() {
            self.current.cwd = prior.current.cwd.clone();
        }
        if self.current.started_at.is_none() {
            self.current.started_at = prior.current.started_at;
        }
    }
}

// The constructor lives here, beside the frame it consumes, rather than with
// the `SidebarOwnView` type in `store/snapshot` — the store read path stays
// free of sidebar imports; projection and its cheap preview share this rule.
impl SidebarOwnView {
    pub(crate) fn from_frame(own: &PaneId, frame: &PaneFrame) -> Option<Self> {
        let tab = frame
            .tabs
            .iter()
            .find(|tab| tab.panes.iter().any(|pane| pane.pane_id == *own))?;
        let siblings = tab
            .panes
            .iter()
            .filter(|pane| pane.pane_id != *own)
            .collect::<Vec<_>>();
        let non_sidebar_siblings = siblings
            .iter()
            .copied()
            .filter(|pane| !pane_is_sidebar_chrome(pane))
            .collect::<Vec<_>>();
        let working_pane_ids = non_sidebar_siblings
            .iter()
            .map(|pane| pane.pane_id.clone())
            .collect::<Vec<_>>();
        let own_view_is_daemon = !non_sidebar_siblings.is_empty()
            && non_sidebar_siblings
                .iter()
                .all(|pane| crate::pane::pane_is_host(&frame.pane_ref_for_state(tab, pane)));
        Some(Self {
            sibling_count: siblings.len(),
            working_pane_ids,
            own_view_is_daemon,
        })
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub(super) struct FrameInputs<'a> {
    pub panes: Vec<PaneRef>,
    pub positions: Vec<(String, u32)>,
    pub views: Vec<(String, crate::mux::tab_name::ViewNaming)>,
    pub produced_at_ms: u64,
    pub observed_at_ms: u64,
    pub session_name: String,
    pub session_focus: Option<PaneId>,
    pub client_viewed: &'a [PaneId],
    pub client_views: &'a [crate::pane::ClientPaneView],
    /// When `client_views` were sampled: the listing's own instant when the
    /// listing carried them, else the start of the direct client read.
    pub client_view_at_ms: u64,
    pub client_view_fresh: bool,
    pub client_sample_withheld: bool,
    pub prior: Option<&'a PaneFrame>,
}

pub fn assemble_frame(
    panes: Vec<PaneRef>,
    produced_at_ms: u64,
    session_name: impl Into<String>,
) -> PaneFrame {
    assemble_frame_from_inputs(FrameInputs {
        panes,
        views: Vec::new(),
        positions: Vec::new(),
        produced_at_ms,
        observed_at_ms: produced_at_ms,
        session_name: session_name.into(),
        session_focus: None,
        client_viewed: &[],
        client_views: &[],
        client_view_at_ms: produced_at_ms,
        client_view_fresh: false,
        client_sample_withheld: false,
        prior: None,
    })
    .0
}

pub(super) fn assemble_frame_from_inputs(inputs: FrameInputs<'_>) -> (PaneFrame, Vec<DiagEvent>) {
    let FrameInputs {
        positions,
        panes,
        views,
        produced_at_ms,
        observed_at_ms,
        session_name,
        session_focus,
        client_viewed,
        client_views,
        client_view_at_ms,
        client_view_fresh,
        client_sample_withheld,
        prior,
    } = inputs;
    let topology_stamp_ms = prior.and_then(|frame| frame.topology_stamp_ms);
    let mut tabs: BTreeMap<ViewId, TabFrame> = BTreeMap::new();
    let views = views.into_iter().collect::<HashMap<_, _>>();
    let positions = positions.into_iter().collect::<HashMap<_, _>>();
    let mut seen_panes = HashSet::new();
    let mut diagnostics = Vec::new();
    for pane in panes {
        if !seen_panes.insert(pane.pane_id.clone()) {
            diagnostics.push(DiagEvent::DuplicatePaneId {
                pane_id: pane.pane_id,
            });
            continue;
        }
        let view_id = pane
            .view_id
            .clone()
            .map(ViewId::new_unchecked)
            .unwrap_or_else(|| ViewId::new_unchecked(format!("pane:{}", pane.pane_id)));
        let kind = pane
            .view_kind
            .unwrap_or_else(|| crate::mux::view_kind(pane.pane_id.mux()));
        let tab = tabs.entry(view_id.clone()).or_insert_with(|| TabFrame {
            position: positions.get(view_id.as_str()).copied(),
            naming: views.get(view_id.as_str()).cloned().unwrap_or_default(),
            view_id,
            kind,
            name: pane.view_name.clone(),
            panes: Vec::new(),
            work_pane: None,
            work_pane_at_ms: 0,
        });
        if tab.name.is_none() {
            tab.name = pane.view_name.clone();
        }
        let resumed_session_id = pane.resumed_session_id.or_else(|| {
            pane.command
                .as_deref()
                .and_then(crate::agents::resumed_session_id_from_cmdline)
        });
        tab.panes.push(PaneState {
            pane_id: pane.pane_id,
            title: pane.title,
            first_seen_at_ms: pane.first_seen_at_ms,
            hosted_carry_since_ms: None,
            is_floating: pane.is_floating,
            current: PaneProcess {
                pid: pane.pane_pid,
                command: pane.command,
                foreground_cmdline: pane.foreground_cmdline,
                spawn_command: pane.spawn_command,
                cwd: pane.cwd,
                started_at: pane.pane_process_start,
                hosted_agent_kind: pane.hosted_agent_kind,
                hosted_agent_process_start: pane.hosted_agent_process_start,
                hosted_agent_pid: None,
                resumed_session_id,
                elevated_agent: pane.elevated_agent,
            },
            previous: None,
            children: Vec::new(),
            metrics: PaneMetrics::default(),
        });
    }
    let live = tabs
        .values()
        .flat_map(|tab| tab.panes.iter().map(|pane| pane.pane_id.clone()))
        .collect::<HashSet<_>>();
    let mut frame_tabs = tabs.into_values().collect::<Vec<_>>();
    carry_work_panes(&mut frame_tabs, prior);
    let (focused_pane, focus_origin) = resolve_session_focus(
        session_focus.as_ref(),
        prior,
        client_viewed,
        client_views,
        client_view_fresh,
        client_sample_withheld,
        &live,
    );
    // A withheld sample is remembered only where the focus ladder admitted it.
    let admitted_while_withheld = focused_pane
        .clone()
        .filter(|_| focus_origin == FocusOrigin::ClientView);
    let mut frame = PaneFrame {
        produced_at_ms,
        observed_at_ms,
        topology_stamp_ms,
        build: crate::build_id::current().map(str::to_owned),
        session_name,
        tabs: frame_tabs,
        carried_panes: Vec::new(),
        viewed_panes: client_viewed.to_vec(),
        client_views: client_views.to_vec(),
        client_modes: Vec::new(),
        unrouted_clients: Vec::new(),
        focused_pane,
        focus_origin,
        client_view_fresh,
        client_sample_withheld,
        client_view_at_ms: (client_view_fresh && !client_sample_withheld)
            .then_some(client_view_at_ms),
        presence_views_at_ms: None,
        presence: None,
    };
    if client_view_fresh {
        for client in client_views {
            if !client_sample_withheld || admitted_while_withheld.as_ref() == Some(&client.pane_id)
            {
                frame.remember_work_pane(&client.pane_id, client_view_at_ms);
            }
        }
    }
    (frame, diagnostics)
}

/// Carry a prior tab's work pane to each tab that now holds it, while it is
/// still a non-sidebar pane there. When several prior tabs' panes land in one
/// tab, the prior tab of the same view wins, then the newer observation.
fn carry_work_panes(tabs: &mut [TabFrame], prior: Option<&PaneFrame>) {
    let prior_tabs = prior.map_or(&[][..], |prior| prior.tabs.as_slice());
    for tab in tabs {
        let Some(prior_tab) = prior_tabs
            .iter()
            .filter(|prior_tab| {
                prior_tab.work_pane.as_ref().is_some_and(|work_pane| {
                    tab.panes
                        .iter()
                        .any(|pane| pane.pane_id == *work_pane && !pane_is_sidebar_chrome(pane))
                })
            })
            .max_by_key(|prior_tab| (prior_tab.view_id == tab.view_id, prior_tab.work_pane_at_ms))
        else {
            continue;
        };
        tab.work_pane = prior_tab.work_pane.clone();
        tab.work_pane_at_ms = prior_tab.work_pane_at_ms;
    }
}

fn resolve_session_focus(
    session_focus: Option<&PaneId>,
    prior: Option<&PaneFrame>,
    client_viewed: &[PaneId],
    client_views: &[crate::pane::ClientPaneView],
    client_view_fresh: bool,
    client_sample_withheld: bool,
    live: &HashSet<PaneId>,
) -> (Option<PaneId>, FocusOrigin) {
    if let Some(pane) = session_focus
        && live.contains(pane)
    {
        return (Some(pane.clone()), FocusOrigin::SessionFocus);
    }

    let prior_live = prior
        .filter(|_| client_sample_withheld || !client_view_fresh)
        .map(|prior| {
            prior
                .pane_states()
                .map(|pane| pane.pane_id.clone())
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    let prior_focus = prior
        .and_then(|prior| prior.focused_pane.as_ref())
        .filter(|pane| live.contains(*pane));
    if client_view_fresh {
        let pane = crate::mux::ClientView::unique_live_focus(client_views, client_viewed, live);
        if client_sample_withheld
            && let Some(prior_focus) = prior_focus
            && pane.as_ref().is_none_or(|pane| prior_live.contains(pane))
        {
            return (Some(prior_focus.clone()), FocusOrigin::Prior);
        }
        let origin = if pane.is_some() {
            FocusOrigin::ClientView
        } else {
            FocusOrigin::None
        };
        return (pane, origin);
    }

    let pane = prior_focus
        .filter(|_| client_sample_withheld || &prior_live == live)
        .cloned();
    let origin = if pane.is_some() {
        FocusOrigin::Prior
    } else {
        FocusOrigin::None
    };
    (pane, origin)
}

fn pane_is_sidebar_chrome(pane: &PaneState) -> bool {
    pane.current
        .command
        .as_deref()
        .is_some_and(crate::pane::command_is_sidebar_chrome)
}

#[cfg(test)]
mod tests;
