//! The point-of-use agent lookup: where an agent is hosted, as the multiplexer answers.
//!
//! [`read_hosting`] picks the backend hosting the room's session, lists its panes at
//! `RequireAuthoritative` with no prior frame, and folds that listing over a single-pass Audit
//! store rollup (`assemble` with `RuntimeScope::Audit`). It never answers from a cached topology, a
//! carried pane, a held frame, the published snapshot, or a pane stored on a record: when the mux
//! cannot answer, the read is a [`HostingErr`] naming the failure.
//!
//! Non-destructive sidebar card focus instead vets through
//! `read_card_focus_hosting_with_cursor` on the warm focus worker's `RollupCursor`: on Zellij
//! it first folds a fresh pushed `pane-topology.json` repaired against live `/proc` and confirms
//! once at `RequireAuthoritative` when topology is absent or stale or before refusing a
//! runtime-visible agent.
//!
//! A read answers four questions. [`HostingRead::agent_hosting`] takes an agent, a kind and
//! its launch key, and answers the session holding it, the row `address::launch_row` picks,
//! with that row's pane. [`HostingRead::session_hosting`] takes one exact session, so a
//! session a swap replaced still answers its own pane while it is listed, unless its
//! launch's holder stands in that pane.
//! [`HostingRead::agent_hosting_of_session`] takes the session a caller holds (a sidebar
//! card's key) and answers the agent that caller acts on: that session while no swap replaced
//! it, else its launch's holder. [`HostingRead::pane_owner`] takes a pane a close names and
//! answers the agent that close stops, or none for a raw pane. From the same listing,
//! [`HostingRead::closing_empties_tab`] says whether closing a pane leaves its tab without a
//! working pane, [`HostingRead::tab_panes`] lists a pane's tab's tiled non-sidebar panes, and
//! [`HostingRead::tab_anchor`] picks a listed pane to close a tab by.

use crate::agents::AgentState;
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::sidebar::consumer::RollupCursor;
use crate::sidebar::frame::{PaneFrame, assemble_frame};
use crate::store::runtime::{RuntimeScope, agent_is_runtime_visible};
use crate::store::snapshot::{SidebarSnapshot, assemble, find_agent};
use crate::utils::time::unix_now_ms;
use crate::{ResolvedWorkspace, RuntimePaths, Store};

use super::ProduceErr;

/// Where one session is hosted, by [`HostingRead::session_hosting`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hosting {
    /// The pane binder ties the agent's unended row to this listed pane, and its process
    /// is not known dead.
    Pane {
        pane_id: PaneId,
        session_name: String,
    },
    /// No listed pane hosts the agent.
    Nowhere,
}

/// Where an agent is hosted, by [`HostingRead::agent_hosting`].
#[derive(Clone, Debug, PartialEq)]
pub struct AgentHosting<'a> {
    /// The session holding the agent in this read; `None` when no row answers to the launch key.
    pub holder: Option<&'a AgentState>,
    /// Where `holder` is hosted; `Nowhere` without one.
    pub hosting: Hosting,
}

/// One read of the room: the mux's own pane listing at the time of the call, folded
/// over the store rollup read by the same call.
#[derive(Debug)]
pub struct HostingRead {
    mux: MuxName,
    session_name: String,
    notices: Vec<String>,
    /// Every stored row, ended and dead-owner rows included, for judging a stop; live
    /// rows carry their rest certificates, so the holder pick orders them as the resolver
    /// does.
    audit: Vec<AgentState>,
    /// The fold over runtime-visible rows only, so no ended or dead row takes a pane.
    snapshot: SidebarSnapshot,
    /// The listing this read folded, which tab each pane is in.
    panes: Vec<PaneRef>,
}

/// A pane [`HostingRead::pane_owner`] or [`HostingRead::tab_panes`] was asked about that its
/// listing does not hold.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("pane {pane} is not in session {session}")]
pub struct PaneUnlisted {
    pane: PaneId,
    session: String,
}

/// The lookup could not get the multiplexer's own answer; the backend pick's notices
/// travel with it.
#[derive(Debug, thiserror::Error)]
#[error("the multiplexer could not be read: {source}")]
pub struct HostingErr {
    pub notices: Vec<String>,
    #[source]
    pub source: ProduceErr,
}

impl HostingRead {
    /// The agent `(kind, launch)`: its current occupant among the launch's holder rows, and
    /// that row's pane.
    ///
    /// One launch can be live in two panes after a revival, and the answer is the occupant,
    /// which need not be the session the caller resolved: a caller that acts on a session it
    /// resolved itself compares `AgentHosting::holder` with that session and refuses when they
    /// differ. Its test stages two live rows of one launch in two listed panes and acts on the
    /// non-occupant, as
    /// `message::pane_acts::answer_refuses_when_another_session_of_the_launch_holds_the_pane`
    /// does.
    pub fn agent_hosting(&self, kind: &AgentKind, launch: &AgentSessionId) -> AgentHosting<'_> {
        let holder = crate::address::launch_row(&self.audit, kind, launch);
        AgentHosting {
            holder,
            hosting: holder.map_or(Hosting::Nowhere, |holder| {
                self.session_hosting(&holder.kind, &holder.agent_id)
            }),
        }
    }

    /// The agent a caller holding the session `(kind, session)` acts on: that session while
    /// no swap replaced it, with its own pane even beside a live occupant of its launch;
    /// else its launch's holder; and with no row for the key, the row that answers to it
    /// as a launch id (the row that adopted a provisional key), or no holder.
    pub fn agent_hosting_of_session(
        &self,
        kind: &AgentKind,
        session: &AgentSessionId,
    ) -> AgentHosting<'_> {
        let Some(row) = self.agent(kind, session) else {
            return self.agent_hosting(kind, session);
        };
        let members =
            crate::agents::state::launch_members(&self.audit, &row.kind, row.launch_key());
        if crate::agents::state::LaunchHolders::new(members.iter().copied()).replaced(row) {
            return self.agent_hosting(kind, row.launch_key());
        }
        AgentHosting {
            holder: Some(row),
            hosting: self.session_hosting(kind, session),
        }
    }

    /// Where the session `(kind, agent_id)` is hosted: an exact key, so a namesake's
    /// pane never answers for it, and an ended row or one whose known process is dead
    /// is hosted nowhere even while a pane it held is listed.
    pub fn session_hosting(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Hosting {
        if !self
            .agent(kind, agent_id)
            .is_some_and(agent_is_runtime_visible)
        {
            return Hosting::Nowhere;
        }
        match self.snapshot.live_agent_pane(kind, agent_id) {
            Some(pane_id) => Hosting::Pane {
                pane_id,
                session_name: self.session_name.clone(),
            },
            None => Hosting::Nowhere,
        }
    }

    /// Where a live straggler session `(kind, agent_id)` is hosted, strictly by process
    /// containment (`owner.pid == pane.pane_pid` or `owner.ancestors.contains(&pane.pane_pid)`
    /// in the observer's PID namespace) against listed work panes not bound to any unended row.
    ///
    /// Returns [`Hosting::Nowhere`] for non-stragglers (unended rows, replaced epochs, dead or
    /// foreign-namespace owners, non-agent owners, or ended rows superseded by a same-PID
    /// unended session).
    pub fn straggler_hosting(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Hosting {
        let Some(agent) = self.agent(kind, agent_id) else {
            return Hosting::Nowhere;
        };
        let holders = crate::agents::state::LaunchHolders::new(&self.audit);
        if !crate::store::runtime::is_live_straggler(&self.audit, &holders, agent) {
            return Hosting::Nowhere;
        }
        let Some(owner) = agent.runtime_owner.as_ref() else {
            return Hosting::Nowhere;
        };
        let pane = self
            .panes
            .iter()
            .filter(|pane| {
                !pane.is_rimz_sidebar()
                    && !crate::pane::pane_runs_daemon_host(pane)
                    && !self.pane_bound_to_unended(&pane.pane_id)
            })
            .filter_map(|pane| owner_containment_depth(owner, pane).map(|depth| (depth, pane)))
            .min_by_key(|(depth, _)| *depth)
            .map(|(_, pane)| pane);
        match pane {
            Some(pane) => Hosting::Pane {
                pane_id: pane.pane_id.clone(),
                session_name: self.session_name.clone(),
            },
            None => Hosting::Nowhere,
        }
    }

    /// The agent a close of `pane` acts on, by this read alone: the holder of the session
    /// the pane binder ties to `pane` (a launched child's own session included), else a live
    /// straggler strictly contained in `pane`'s process tree when no unended row holds `pane`,
    /// or `None` for a listed pane no session holds, which closes as a raw pane. A pane this
    /// read does not list is refused.
    pub fn pane_owner(&self, pane: &PaneId) -> Result<Option<&AgentState>, PaneUnlisted> {
        let Some(listed) = self.listed(pane) else {
            return Err(PaneUnlisted {
                pane: pane.clone(),
                session: self.session_name.clone(),
            });
        };
        if let Some(holder) = self
            .snapshot
            .agent_panes
            .iter()
            .filter(|bound| &bound.pane_id == pane)
            .find_map(|bound| {
                self.agent_hosting_of_session(&bound.kind, bound.agent_id.as_ref()?)
                    .holder
            })
        {
            return Ok(Some(holder));
        }
        if listed.is_rimz_sidebar()
            || crate::pane::pane_runs_daemon_host(listed)
            || self.pane_bound_to_unended(pane)
        {
            return Ok(None);
        }
        let holders = crate::agents::state::LaunchHolders::new(&self.audit);
        Ok(self
            .audit
            .iter()
            .filter(|agent| crate::store::runtime::is_live_straggler(&self.audit, &holders, agent))
            .filter_map(|agent| {
                let owner = agent.runtime_owner.as_ref()?;
                let depth = owner_containment_depth(owner, listed)?;
                Some((depth, agent))
            })
            .min_by(|(left_depth, left), (right_depth, right)| {
                left_depth
                    .cmp(right_depth)
                    .then_with(|| right.last_activity.cmp(&left.last_activity))
                    .then_with(|| right.agent_id.cmp(&left.agent_id))
            })
            .map(|(_, agent)| agent))
    }

    /// Whether `pane` is currently bound in the runtime fold to an unended agent row.
    /// Sessionless lazy cards (`agent_id: None`) do not count, since a live straggler's
    /// foreground command can still produce one after its row ends.
    fn pane_bound_to_unended(&self, pane: &PaneId) -> bool {
        self.snapshot.agent_panes.iter().any(|bound| {
            &bound.pane_id == pane
                && bound.agent_id.as_ref().is_some_and(|id| {
                    self.agent(&bound.kind, id)
                        .is_some_and(|agent| agent.ended_at.is_none())
                })
        })
    }

    /// The agent row as this read found it in the store.
    pub fn agent(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Option<&AgentState> {
        find_agent(&self.audit, kind, agent_id)
    }

    /// Every agent row this read found in the store.
    pub fn agents(&self) -> &[AgentState] {
        &self.audit
    }

    /// The folded runtime-visible snapshot from this read.
    pub fn snapshot(&self) -> &SidebarSnapshot {
        &self.snapshot
    }

    /// Whether closing `pane` empties its tab in this read: the tab's sidebar, once `pane`
    /// is gone, would self-close on the verdict `crate::pane::self_close_verdict` gives.
    /// `false` when `pane` or its tab's sidebar is unlisted, when the tab is the session's only
    /// one, or when `caller`, the pane the asking process runs in, is in that tab.
    pub fn closing_empties_tab(&self, pane: &PaneId, caller: Option<&PaneId>) -> bool {
        let Some(view) = self.closable_tab(pane, caller) else {
            return false;
        };
        let in_view = |listed: &&PaneRef| listed.view_id.as_deref() == Some(view);
        let rest = self
            .panes
            .iter()
            .filter(|listed| &listed.pane_id != pane)
            .cloned()
            .collect::<Vec<_>>();
        rest.iter()
            .filter(in_view)
            .filter(|listed| listed.is_rimz_sidebar())
            .any(|sidebar| {
                matches!(
                    crate::pane::self_close_verdict(&rest, &sidebar.pane_id),
                    crate::pane::SelfCloseVerdict::Empty { .. }
                )
            })
    }

    /// The first of `panes` this read lists, the pane to close their tab by. `None` when it
    /// lists none, when the tab is the session's only one or holds `caller`, the pane the
    /// asking process runs in, or when a tiled pane of the tab other than its sidebar is not
    /// one of `panes`, so a pane that entered the tab since `panes` were listed never goes
    /// with it.
    pub fn tab_anchor<'a>(
        &self,
        panes: &'a [PaneId],
        caller: Option<&PaneId>,
    ) -> Option<&'a PaneId> {
        let anchor = panes.iter().find(|pane| self.view_of(pane).is_some())?;
        let view = self.closable_tab(anchor, caller)?;
        self.panes
            .iter()
            .filter(|listed| listed.view_id.as_deref() == Some(view))
            .filter(|listed| !listed.is_floating && !listed.is_rimz_sidebar())
            .all(|listed| panes.contains(&listed.pane_id))
            .then_some(anchor)
    }

    /// The tab of `pane` when a close may take it: another tab is listed beside it, since
    /// closing a session's only tab ends the session before the closed agent's wrapper can
    /// tell its exit was deliberate (`cli/agents_cmd/exec.rs::close_is_deliberate`), and
    /// `caller`, the pane the asking process runs in, is not in it.
    fn closable_tab(&self, pane: &PaneId, caller: Option<&PaneId>) -> Option<&str> {
        let view = self.view_of(pane)?;
        if caller.is_some_and(|caller| self.view_of(caller) == Some(view)) {
            return None;
        }
        self.panes
            .iter()
            .any(|listed| listed.view_id.as_deref().is_some_and(|other| other != view))
            .then_some(view)
    }

    /// The tab of `pane` in this read's listing.
    fn view_of(&self, pane: &PaneId) -> Option<&str> {
        self.listed(pane)
            .and_then(|listed| listed.view_id.as_deref())
    }

    /// `pane` as this read's listing has it.
    pub fn listed(&self, pane: &PaneId) -> Option<&PaneRef> {
        self.panes.iter().find(|listed| &listed.pane_id == pane)
    }

    /// Every tiled non-sidebar pane in `pane`'s tab, in this read's listing order. A pane
    /// this read does not list is refused. Frame assembly gives a pane with no backend view
    /// its own synthetic `pane:<id>` view, so two such panes never group together.
    pub fn tab_panes(&self, pane: &PaneId) -> Result<Vec<PaneId>, PaneUnlisted> {
        let Some(view) = self.view_of(pane) else {
            return Err(PaneUnlisted {
                pane: pane.clone(),
                session: self.session_name.clone(),
            });
        };
        Ok(self
            .panes
            .iter()
            .filter(|candidate| {
                candidate.view_id.as_deref() == Some(view)
                    && !candidate.is_floating
                    && !candidate.is_rimz_sidebar()
            })
            .map(|candidate| candidate.pane_id.clone())
            .collect())
    }

    /// The backend this read listed.
    pub fn mux(&self) -> MuxName {
        self.mux
    }

    /// The backend pick's notices (a backend skipped on a timeout or a denied socket),
    /// for the caller to print once.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }
}

/// Read where the room's agents are hosted now. The backend is the one hosting the
/// room's session: `mux` when given, else the backend listing the session, else the
/// ambient detection. A session the mux reports as absent hosts nothing; any other
/// failure to list is an error, never a stored or cached answer.
pub fn read_hosting(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
) -> Result<HostingRead, HostingErr> {
    read_hosting_in(&workspace.workspace_id, &workspace.session_name, store, mux)
}

/// [`read_hosting`] for a caller holding the room's identity without its resolved
/// workspace. Always lists panes at `PaneReadConsistency::RequireAuthoritative`
/// and folds against a single-pass Audit store rollup.
fn read_hosting_in(
    workspace_id: &WorkspaceId,
    session: &str,
    store: &Store,
    mux: Option<MuxName>,
) -> Result<HostingRead, HostingErr> {
    let (mux, notices) = if super::pane_fixture_active() {
        (mux.unwrap_or(MuxName::Zellij), Vec::new())
    } else {
        match crate::room::session::pick_mux_for_session(session, mux) {
            Ok(pick) => (pick.mux, pick.notices),
            Err(err) => {
                return Err(HostingErr {
                    notices: err.notices,
                    source: ProduceErr::PaneDiscovery(err.source),
                });
            }
        }
    };
    read_authoritative_hosting_with_cursor(
        workspace_id,
        session,
        store,
        mux,
        notices,
        &mut RollupCursor::new(),
    )
}

/// Non-destructive card-focus vetting for sidebar user clicks, reusing the
/// caller's warm [`RollupCursor`]. Returns `Ok(None)` when no stored agent
/// answers to `(kind, agent_session)` (unheld), else `Ok(Some(hosting))`.
///
/// On Zellij, first folds a fresh `lanes/pane-topology.json` (repaired against
/// live `/proc`, without waiting on a dump or querying the mux server)
/// against a single-pass Audit store snapshot. When that check puts the holder in
/// `clicked_pane`, finds no stored holder, or proves the holder ended or
/// dead-owned, it returns immediately with zero mux forks. If topology is absent
/// or stale, or if a runtime-visible holder would be refused (`Nowhere` or a
/// different pane), it confirms once via `RequireAuthoritative` before refusing
/// so plugin-floor lag cannot cause a false refusal from cached absence.
pub(crate) fn read_card_focus_hosting_with_cursor(
    workspace_id: &WorkspaceId,
    session: &str,
    store: &Store,
    clicked_pane: &PaneId,
    kind: &AgentKind,
    agent_session: &AgentSessionId,
    cursor: &mut RollupCursor,
) -> Result<Option<Hosting>, HostingErr> {
    let mux = clicked_pane.mux();
    let runtime = store.runtime_paths();
    if mux == MuxName::Zellij {
        let diag =
            crate::diag::DiagSink::for_workspace(workspace_id.clone(), session.to_owned(), None);
        if let Some(frame) = super::panes::read_fresh_zellij_pane_frame(runtime, session, &diag) {
            let rollup = cursor.fold(store.paths()).map_err(|source| HostingErr {
                notices: Vec::new(),
                source: source.into(),
            })?;
            let snapshot = assemble(store.paths(), &rollup, RuntimeScope::Audit);
            let read = fold(mux, Vec::new(), snapshot, frame, runtime);
            let answer = read.agent_hosting_of_session(kind, agent_session);
            match (answer.holder, answer.hosting) {
                (None, _) => return Ok(None),
                (
                    Some(_),
                    Hosting::Pane {
                        pane_id,
                        session_name,
                    },
                ) if &pane_id == clicked_pane => {
                    return Ok(Some(Hosting::Pane {
                        pane_id,
                        session_name,
                    }));
                }
                (Some(holder), Hosting::Nowhere) if !agent_is_runtime_visible(holder) => {
                    return Ok(Some(Hosting::Nowhere));
                }
                _ => {
                    // Runtime-visible agent missing or elsewhere in cached topology:
                    // confirm once against an authoritative listing before refusing.
                }
            }
        }
    }
    let read = read_authoritative_hosting_with_cursor(
        workspace_id,
        session,
        store,
        mux,
        Vec::new(),
        cursor,
    )?;
    let answer = read.agent_hosting_of_session(kind, agent_session);
    Ok(answer.holder.map(|_| answer.hosting))
}

fn read_authoritative_hosting_with_cursor(
    workspace_id: &WorkspaceId,
    session: &str,
    store: &Store,
    mux: MuxName,
    notices: Vec<String>,
    cursor: &mut RollupCursor,
) -> Result<HostingRead, HostingErr> {
    let runtime = store.runtime_paths();
    let diag = crate::diag::DiagSink::for_workspace(workspace_id.clone(), session.to_owned(), None);
    let listed = absent_session_as_empty(
        super::panes::read_authoritative_pane_frame(runtime, mux, session, &diag),
        session,
    );
    let read = listed.and_then(|frame| {
        let rollup = cursor.fold(store.paths())?;
        let snapshot = assemble(store.paths(), &rollup, RuntimeScope::Audit);
        Ok((frame, snapshot))
    });
    match read {
        Ok((frame, snapshot)) => Ok(fold(mux, notices, snapshot, frame, runtime)),
        Err(source) => Err(HostingErr { notices, source }),
    }
}

/// A frame for the session's panes, with a session the mux reports absent read as an
/// empty listing.
fn absent_session_as_empty(
    listed: super::Result<PaneFrame>,
    session: &str,
) -> super::Result<PaneFrame> {
    match listed {
        Err(ProduceErr::PaneDiscovery(crate::mux::MuxErr::SessionNotFound { .. })) => Ok(
            assemble_frame(Vec::new(), unix_now_ms(), session.to_owned()),
        ),
        listed => listed,
    }
}

/// Fold `frame` over the runtime-visible rows of `snapshot`, whose rows are the audit
/// rows: an ended or dead row never competes for a listed pane, nor does a replaced
/// session for the pane its launch's holder stands in.
fn fold(
    mux: MuxName,
    notices: Vec<String>,
    mut snapshot: SidebarSnapshot,
    frame: PaneFrame,
    runtime: &RuntimePaths,
) -> HostingRead {
    let session_name = frame.session_name.clone();
    let panes = frame.to_pane_refs();
    let mut audit = snapshot.agents.to_vec();
    // The holder pick orders live rows by their rest certificates, as the address
    // resolver's snapshot does.
    crate::store::agent_context::attach_rest_certificates(runtime, audit.iter_mut());
    let holders = crate::agents::state::LaunchHolders::new(&audit);
    let visible: Vec<&AgentState> = audit
        .iter()
        .filter(|agent| agent_is_runtime_visible(agent))
        .collect();
    let pane_of = |agent: &AgentState| agent.pane.as_ref().map(|pane| pane.pane_id.clone());
    let in_holders_pane = |agent: &AgentState| {
        holders.replaced(agent)
            && visible.iter().any(|holder| {
                !holders.replaced(holder)
                    && holder.launch_key() == agent.launch_key()
                    && pane_of(holder) == pane_of(agent)
            })
    };
    snapshot.agents = visible
        .iter()
        .filter(|agent| !in_holders_pane(agent))
        .map(|agent| (*agent).clone())
        .collect::<Vec<_>>()
        .into();
    let snapshot = super::fold_resolution_frame(
        snapshot,
        frame,
        crate::sidebar::agent_projection::probe_current(),
        runtime,
    );
    HostingRead {
        mux,
        session_name,
        notices,
        audit,
        snapshot,
        panes,
    }
}

/// Depth from `owner` up to `pane.pane_pid` (`0` when equal, `i + 1` when `pane_pid` sits at
/// `owner.ancestors[i]`), or `None` when `owner` lacks a start token, belongs to another PID
/// namespace, or is not contained in `pane`.
fn owner_containment_depth(owner: &crate::pane::RuntimeOwner, pane: &PaneRef) -> Option<usize> {
    if !owner
        .process_start
        .as_deref()
        .is_some_and(crate::proc::token_in_current_namespace)
    {
        return None;
    }
    let root = pane.pane_pid?;
    if owner.pid == root {
        return Some(0);
    }
    owner
        .ancestors
        .iter()
        .position(|&ancestor| ancestor == root)
        .map(|idx| idx + 1)
}

#[cfg(test)]
mod tests;
