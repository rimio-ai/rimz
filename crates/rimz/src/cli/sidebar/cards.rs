use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
use rimz::mux::{ClientFocusOptions, ClientView, PaneListOptions, PaneReadConsistency};
use rimz::sidebar::cache::read_snapshot_cache;
use rimz::sidebar::produce::hosting::{HostingRead, read_hosting};
use rimz::sidebar_pane::{CardReply, CardRequest};
use rimz::wakeup::events::SidebarEvent;
use serde::{Deserialize, Serialize};

use crate::cli::agents_cmd::TabClose;
use crate::cli::{GlobalFlags, agents_cmd, ctx::Ctx, render};

const CLOSED_CARD_LIMIT: usize = 32;

#[derive(Deserialize, Serialize)]
struct ClosedCard {
    kind: AgentKind,
    agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<String>,
    closed_at: u64,
}

fn resolve_session(globals: &GlobalFlags, session: Option<String>) -> Result<(String, MuxName)> {
    let session = match session {
        Some(session) => session,
        None => {
            rimz::WorkspaceResolver::resolve_participant(".", globals.root.clone())?.session_name
        }
    };
    Ok((session, rimz::mux::auto_detect_backend(globals.mux)?))
}

/// One lookup of a session's workspace record, shared by the closing mark, the
/// published-frame check, and opening the room.
struct SessionRecord {
    record: Result<Option<rimz::workspace::record::WorkspaceRecord>>,
    runtime: Option<rimz::RuntimePaths>,
}

impl SessionRecord {
    fn lookup(session: &str) -> Self {
        let record = rimz::room::session::workspace_record_for_session(session);
        let runtime = record
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .and_then(|record| rimz::RuntimePaths::for_project_root(&record.project_root).ok());
        Self { record, runtime }
    }

    fn runtime(&self) -> Option<&rimz::RuntimePaths> {
        self.runtime.as_ref()
    }

    fn open_room(
        self,
        globals: &GlobalFlags,
        session: &str,
        mux: MuxName,
    ) -> Result<(Ctx, GlobalFlags)> {
        let record = self
            .record?
            .with_context(|| format!("no room for session {session}"))?;
        let globals = GlobalFlags {
            root: Some(record.project_root),
            mux: Some(mux),
            ..globals.clone()
        };
        Ok((Ctx::open(&globals)?, globals))
    }
}

fn open_room(globals: &GlobalFlags, session: &str, mux: MuxName) -> Result<(Ctx, GlobalFlags)> {
    SessionRecord::lookup(session).open_room(globals, session, mux)
}

pub(super) fn request(
    globals: &GlobalFlags,
    session: Option<String>,
    request: CardRequest,
) -> Result<()> {
    let (session, mux) = resolve_session(globals, session)?;
    match rimz::sidebar_pane::request_card(mux, &session, request)? {
        CardReply::Done => Ok(()),
        CardReply::Refused { reason } => Ok(writeln!(render::err(), "{reason}")?),
        CardReply::CloseTarget { pane } => {
            let lookup = SessionRecord::lookup(&session);
            let mark = ClosingMark::send(lookup.runtime().cloned(), &session, vec![pane.clone()]);
            mark.settle(close_requested(globals, &session, mux, lookup, pane))
        }
    }
}

fn close_requested(
    globals: &GlobalFlags,
    session: &str,
    mux: MuxName,
    lookup: SessionRecord,
    pane: PaneId,
) -> Result<bool> {
    let (ctx, globals) = lookup.open_room(globals, session, mux)?;
    let mut read = read_room(&ctx, &globals, "")?;
    render::room::print_notices(read.take_notices())?;
    close(
        &ctx,
        &globals,
        session,
        vec![pane],
        TabClose::WhenLast,
        read,
    )
}

/// The marks a close puts on its panes' cards in every renderer of the session. They go out
/// first, before the room opens or the mux is read, so the press shows while the close works;
/// on `--tab --from-pane`, once the hosting read names the real targets, [`Self::reconcile`]
/// clears any pane outside the tab and marks any missed target; on manual `--tab`, the focus
/// listing supplies the targets directly; a close that goes ahead leaves them to leave with
/// their cards, and any other end lifts every held mark. Best effort, like every wakeup: the
/// renderer bounds a mark whose clear is lost.
struct ClosingMark {
    runtime: Option<rimz::RuntimePaths>,
    session: String,
    panes: Vec<PaneId>,
}

impl ClosingMark {
    fn send(runtime: Option<rimz::RuntimePaths>, session: &str, panes: Vec<PaneId>) -> Self {
        let mark = Self {
            runtime,
            session: session.to_owned(),
            panes,
        };
        for pane in &mark.panes {
            mark.broadcast(
                pane,
                SidebarEvent::CardClosing {
                    pane_id: pane.clone(),
                },
            );
        }
        mark
    }

    /// Bring the held marks into line with `targets`, the panes the hosting read acts on: clear
    /// each marked pane outside `targets`, and mark each target not yet marked.
    fn reconcile(&mut self, targets: &[PaneId]) {
        for pane in &self.panes {
            if !targets.contains(pane) {
                self.broadcast(
                    pane,
                    SidebarEvent::CardClosingCleared {
                        pane_id: pane.clone(),
                    },
                );
            }
        }
        for pane in targets {
            if !self.panes.contains(pane) {
                self.broadcast(
                    pane,
                    SidebarEvent::CardClosing {
                        pane_id: pane.clone(),
                    },
                );
            }
        }
        self.panes = targets.to_vec();
    }

    /// End the marks with the close's outcome: lift every held mark unless the close went ahead.
    fn settle(self, closed: Result<bool>) -> Result<()> {
        if !matches!(closed, Ok(true)) {
            for pane in &self.panes {
                self.broadcast(
                    pane,
                    SidebarEvent::CardClosingCleared {
                        pane_id: pane.clone(),
                    },
                );
            }
        }
        closed.map(drop)
    }

    fn broadcast(&self, pane: &PaneId, event: SidebarEvent) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        if let Err(err) = rimz::wakeup::broadcast(runtime, Some(&self.session), event) {
            tracing::debug!(pane = %pane, error = %err, "closing mark broadcast failed");
        }
    }
}

/// Close the card that owns `pane`, as `--pane` and `--from-pane` do, by the close's own
/// hosting read: the sidebar host is not asked, since its view can lag the store. A sidebar
/// pane or a pane in a background view (`dashboard` or `rimzd`) closes nothing.
pub(super) fn close_from_pane(
    globals: &GlobalFlags,
    session: Option<String>,
    pane: PaneId,
) -> Result<()> {
    let (session, mux) = resolve_session(globals, session)?;
    let lookup = SessionRecord::lookup(&session);
    let mark = ClosingMark::send(lookup.runtime().cloned(), &session, vec![pane.clone()]);
    mark.settle(close_pressed(globals, &session, mux, lookup, pane))
}

/// Whether the press went on to a close.
fn close_pressed(
    globals: &GlobalFlags,
    session: &str,
    mux: MuxName,
    lookup: SessionRecord,
    pane: PaneId,
) -> Result<bool> {
    if published_closes_nothing(published_panes(lookup.runtime(), session).as_deref(), &pane) {
        return Ok(false);
    }
    // The press's one pane listing: it answers the sidebar test, the pane's owner, and the
    // tab-when-last verdict the close acts on.
    let (ctx, room_globals) = lookup.open_room(globals, session, mux)?;
    let mut read = read_room(&ctx, &room_globals, "listing panes: ")?;
    if read.listed(&pane).is_some_and(closes_nothing) {
        return Ok(false);
    }
    render::room::print_notices(read.take_notices())?;
    close(
        &ctx,
        &room_globals,
        session,
        vec![pane],
        TabClose::WhenLast,
        read,
    )
}

/// The room's hosting read, the one pane listing a close acts on, its notices left for the
/// caller to print. A read that fails prints them and closes nothing; `failure` leads its
/// reason.
fn read_room(ctx: &Ctx, globals: &GlobalFlags, failure: &str) -> Result<HostingRead> {
    match read_hosting(&ctx.workspace, &ctx.store, globals.mux) {
        Ok(read) => Ok(read),
        Err(mut err) => {
            render::room::print_notices(std::mem::take(&mut err.notices))?;
            bail!("sidebar close: {failure}{err}; nothing was closed");
        }
    }
}

fn published_panes(
    runtime: Option<&rimz::RuntimePaths>,
    session: &str,
) -> Option<Vec<rimz::pane::PaneRef>> {
    let runtime = runtime?;
    read_snapshot_cache(&runtime.pane_frame_path(), session).map(|frame| frame.to_pane_refs())
}

/// Whether the published pane frame names `pane` as a sidebar or background-view
/// (`dashboard` or `rimzd`) pane, so the press raises no host refusal. A pane keeps that role
/// for life, so a cached answer cannot go stale in the direction that matters; the read that
/// gates an actual close stays the fresh one.
fn published_closes_nothing(published: Option<&[rimz::pane::PaneRef]>, pane: &PaneId) -> bool {
    published.is_some_and(|panes| {
        panes
            .iter()
            .any(|listed| listed.pane_id == *pane && closes_nothing(listed))
    })
}

/// The tiled non-sidebar panes the published frame places in `pane`'s tab, or `[pane]` when
/// the frame is missing, does not list `pane`, or places no tiled non-sidebar pane there.
fn published_tab_panes(published: Option<&[rimz::pane::PaneRef]>, pane: &PaneId) -> Vec<PaneId> {
    let Some(panes) = published else {
        return vec![pane.clone()];
    };
    let Some(listed) = panes.iter().find(|candidate| candidate.pane_id == *pane) else {
        return vec![pane.clone()];
    };
    let Some(view) = listed.view_id.as_deref() else {
        return vec![pane.clone()];
    };
    let tab: Vec<PaneId> = panes
        .iter()
        .filter(|candidate| {
            candidate.view_id.as_deref() == Some(view)
                && !candidate.is_floating
                && !candidate.is_rimz_sidebar()
        })
        .map(|candidate| candidate.pane_id.clone())
        .collect();
    if tab.is_empty() {
        vec![pane.clone()]
    } else {
        tab
    }
}

/// A key pressed on the sidebar or in a background view (`dashboard` or
/// `rimzd`) closes no card.
fn closes_nothing(pane: &rimz::pane::PaneRef) -> bool {
    pane.is_rimz_sidebar()
        || pane
            .view_name
            .as_deref()
            .is_some_and(rimz::pane::is_background_view_name)
}

/// Close the tab of `from_pane` (or the focused tab when omitted): every tiled pane but the
/// sidebar, through one stop of all their agents that ends in one close of the tab. A press
/// or focus on the sidebar or in a background view (`dashboard` or `rimzd`) closes nothing.
pub(super) fn close_tab(
    globals: &GlobalFlags,
    session: Option<String>,
    from_pane: Option<PaneId>,
) -> Result<()> {
    let (session, mux) = resolve_session(globals, session)?;
    let target = match from_pane {
        Some(pane) => TabTarget::Pressed(pane),
        None => match focused_tab_panes(&session, mux)? {
            Some(target) => target,
            None => return Ok(()),
        },
    };
    close_tab_target(globals, &session, mux, target)
}

/// How the tab close got its starting pane and target ceiling.
enum TabTarget {
    /// Pressed-pane keybind (`--tab --from-pane P`): check the published frame before marking,
    /// and resolve the tab's targets from the close's one hosting read.
    Pressed(PaneId),
    /// Manual `--tab`: live focus already named the pane and the tab's tiled non-sidebar panes
    /// on an authoritative listing, so skip the published frame and cap the close at those panes.
    Focused { pane: PaneId, panes: Vec<PaneId> },
}

impl TabTarget {
    /// The pane the key was pressed in, or the one focus named.
    fn pane(&self) -> &PaneId {
        match self {
            Self::Pressed(pane) | Self::Focused { pane, .. } => pane,
        }
    }
}

/// The live pane the session's sole attached client focuses and the tiled non-sidebar panes
/// its authoritative listing places in that tab, or `None` when focus is on the sidebar or in
/// a background view (`dashboard` or `rimzd`).
fn focused_tab_panes(session: &str, mux: MuxName) -> Result<Option<TabTarget>> {
    let backend = rimz::mux::backend_for(mux);
    let listing = backend
        .list_panes(PaneListOptions {
            session_name: Some(session.to_owned()),
            consistency: PaneReadConsistency::RequireAuthoritative,
            ..Default::default()
        })
        .context("sidebar close --tab: listing panes")?;
    let view = backend
        .client_view(ClientFocusOptions {
            session_name: Some(session.to_owned()),
            ..Default::default()
        })
        .context("sidebar close --tab: sampling attached client focus")?;
    let live = listing
        .panes
        .iter()
        .map(|pane| pane.pane_id.clone())
        .collect::<HashSet<_>>();
    let focused = ClientView::unique_live_focus(&view.clients, &view.viewed_panes, &live)
        .and_then(|focused| listing.panes.iter().find(|pane| pane.pane_id == focused))
        .context("sidebar close --tab requires one attached client focused on one live pane")?;
    if closes_nothing(focused) {
        return Ok(None);
    }
    let panes = listing
        .panes
        .iter()
        .filter(|pane| {
            pane.view_id == focused.view_id && !pane.is_floating && !pane.is_rimz_sidebar()
        })
        .map(|pane| pane.pane_id.clone())
        .collect();
    Ok(Some(TabTarget::Focused {
        pane: focused.pane_id.clone(),
        panes,
    }))
}

fn close_tab_target(
    globals: &GlobalFlags,
    session: &str,
    mux: MuxName,
    target: TabTarget,
) -> Result<()> {
    let lookup = SessionRecord::lookup(session);
    let initial = match &target {
        TabTarget::Pressed(pane) => {
            let published = published_panes(lookup.runtime(), session);
            if published_closes_nothing(published.as_deref(), pane) {
                return Ok(());
            }
            published_tab_panes(published.as_deref(), pane)
        }
        TabTarget::Focused { panes, .. } => panes.clone(),
    };
    let mut mark = ClosingMark::send(lookup.runtime().cloned(), session, initial);
    let closed = close_tab_with_read(globals, session, mux, lookup, target, &mut mark);
    mark.settle(closed)
}

/// Whether the tab close went ahead.
fn close_tab_with_read(
    globals: &GlobalFlags,
    session: &str,
    mux: MuxName,
    lookup: SessionRecord,
    target: TabTarget,
    mark: &mut ClosingMark,
) -> Result<bool> {
    let (ctx, room_globals) = lookup.open_room(globals, session, mux)?;
    let mut read = read_room(&ctx, &room_globals, "listing panes: ")?;
    if read.listed(target.pane()).is_some_and(closes_nothing) {
        return Ok(false);
    }
    let panes = match target {
        TabTarget::Pressed(pane) => {
            let panes = match read.tab_panes(&pane) {
                Ok(panes) => panes,
                Err(unlisted) => {
                    writeln!(
                        render::err(),
                        "sidebar close: {unlisted}; nothing was closed"
                    )?;
                    return Ok(false);
                }
            };
            mark.reconcile(&panes);
            panes
        }
        TabTarget::Focused { panes, .. } => panes,
    };
    if panes.is_empty() {
        return Ok(false);
    }
    render::room::print_notices(read.take_notices())?;
    let tab = TabClose::Whole {
        panes: panes.clone(),
        loose: Vec::new(),
    };
    close(&ctx, &room_globals, session, panes, tab, read)
}

/// Close the cards of `panes` through `read`, one hosting read, which also names each pane's
/// owner ([`HostingRead::pane_owner`]): a pane `read` does not list refuses the whole close,
/// with nothing closed; a pane no session holds closes as a raw pane; and every owning agent
/// stops in one batch, children before parents, acting on that read unless a pane closed here sat
/// between it and the stop. `tab` is the stop's [`TabClose`], and these closes keep it: under
/// `WhenLast` (Alt+x) a pane the gating read finds the last working pane of its tab closes with
/// its tab, and under `Whole` (Alt+X) none closes here, the stop carries them as its `loose`
/// panes, and the tab closes once, after the stop or, with no agent to stop, on this read. A read
/// that gives the tab no anchor (this process in it, the session's only tab) closes each pane on
/// its own. Each stopped root that offers a resume enters the closed-card list, in `panes` order,
/// as the session its stop stopped. Whether the close went ahead.
fn close(
    ctx: &Ctx,
    globals: &GlobalFlags,
    session: &str,
    panes: Vec<PaneId>,
    tab: TabClose,
    read: HostingRead,
) -> Result<bool> {
    let mut owners = Vec::new();
    for pane in panes {
        match read.pane_owner(&pane) {
            Ok(owner) => owners.push((pane, owner)),
            Err(unlisted) => {
                writeln!(
                    render::err(),
                    "sidebar close: {unlisted}; nothing was closed"
                )?;
                return Ok(false);
            }
        }
    }
    let own = rimz::mux::own_pane_id(read.mux());
    let mut tab = match tab {
        TabClose::Whole { panes, .. } if read.tab_anchor(&panes, own.as_ref()).is_none() => {
            TabClose::Never
        }
        tab => tab,
    };
    let whole = matches!(tab, TabClose::Whole { .. });
    let when_last = matches!(tab, TabClose::WhenLast);
    let mut agents = Vec::new();
    let mut closed_pane = false;
    let mut loose = Vec::new();
    for (pane, owner) in owners {
        match owner {
            Some(agent) if agents.contains(&agent) => {}
            Some(agent) => agents.push(agent),
            None if whole => loose.push(pane),
            None => {
                close_pane(session, &pane, when_last && !closed_pane, &read)?;
                closed_pane = true;
            }
        }
    }
    if let TabClose::Whole { loose: carried, .. } = &mut tab {
        *carried = loose;
    }
    if agents.is_empty() {
        if let TabClose::Whole { panes, .. } = &tab
            && let Some(anchor) = read.tab_anchor(panes, own.as_ref())
        {
            rimz::sidebar_pane::depart_tab(session, &read, anchor);
            rimz::mux::backend_for(read.mux()).close_tab_of_pane(session, anchor)?;
        }
        return Ok(true);
    }
    let owned = agents.into_iter().cloned().collect::<Vec<_>>();
    let agents = owned.iter().collect::<Vec<_>>();
    let snapshot = read.snapshot().clone();
    let terms = agents_cmd::StopTerms {
        read: (!closed_pane).then_some(read),
        tab,
        ..Default::default()
    };
    // Without `still_due` every stop goes ahead.
    let stops = agents_cmd::stop_resolved_with(ctx, globals, &snapshot, &agents, terms)?
        .unwrap_or_default();
    let mut entries = read_closed(ctx);
    let recorded = entries.len();
    let mut failures = Vec::new();
    for (agent, stop) in agents.into_iter().zip(stops) {
        // A swap that bound during the stop leaves its holder the session stopped.
        let agent = &stop.root().unwrap_or(agent).clone();
        if let Err(err) = stop.into_result(agent.agent_id.as_str()) {
            failures.push(format!("{err:#}"));
            continue;
        }
        if !agents_cmd::offers_resume(agent)
            || !rimz::harness::resume::resume_session_present(agent)
        {
            continue;
        }
        entries.push(ClosedCard {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            team: agent.team.clone(),
            role: agent.role.clone(),
            worktree: agents_cmd::resume_worktree_name(&ctx.workspace, agent).map(str::to_owned),
            closed_at: rimz::utils::time::unix_now_ms(),
        });
    }
    if entries.len() > recorded {
        write_closed(ctx, &entries)?;
    }
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
    Ok(true)
}

/// Close `pane`, with its tab when `close_tab` holds and `read`, which nothing has acted
/// on since, finds it the tab's last working pane.
fn close_pane(
    session: &str,
    pane: &rimz::ids::PaneId,
    close_tab: bool,
    read: &rimz::sidebar::produce::hosting::HostingRead,
) -> Result<()> {
    let backend = rimz::mux::backend_for(pane.mux());
    if close_tab && read.closing_empties_tab(pane, rimz::mux::own_pane_id(pane.mux()).as_ref()) {
        rimz::sidebar_pane::depart_tab(session, read, pane);
        return Ok(backend.close_tab_of_pane(session, pane)?);
    }
    Ok(backend.close_pane(session, pane)?)
}

fn read_closed(ctx: &Ctx) -> Vec<ClosedCard> {
    std::fs::read(ctx.runtime().sidebar_closed_cards_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_closed(ctx: &Ctx, entries: &[ClosedCard]) -> Result<()> {
    let path = ctx.runtime().sidebar_closed_cards_path();
    let entries = &entries[entries.len().saturating_sub(CLOSED_CARD_LIMIT)..];
    rimz::disk::atomic::write_temp_then_rename_cache(&path, &entries)
        .with_context(|| format!("writing closed cards at {}", path.display()))
}

pub(super) fn reopen(globals: &GlobalFlags, session: Option<String>) -> Result<()> {
    let (session, mux) = resolve_session(globals, session)?;
    let (ctx, _) = open_room(globals, &session, mux)?;
    let mut entries = read_closed(&ctx);
    let alive = ctx.alive_snapshot()?;
    let newest = entries.iter().rposition(|entry| {
        !alive
            .agents
            .iter()
            .any(|agent| agent.kind == entry.kind && agent.agent_id == entry.agent_id)
    });
    let Some(index) = newest else {
        writeln!(render::err(), "sidebar reopen: no closed card to reopen")?;
        return Ok(());
    };
    let entry = &entries[index];
    let reopen = match entry.team.as_deref().zip(entry.role.as_deref()) {
        Some((team, role)) => rimz::address::closed::Reopen::TeamSeat {
            team: team.to_owned(),
            role: role.to_owned(),
            worktree: entry.worktree.clone(),
        },
        None => rimz::address::closed::Reopen::Session {
            reference: format!("@{}", entry.agent_id),
        },
    };
    let mut command = Command::new(rimz::proc::rimz_exe());
    command
        .arg("--root")
        .arg(&ctx.workspace.project_root)
        .args(["--mux", mux.as_str()])
        .args(reopen.argv())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for key in rimz::mux::PANE_ENV_KEYS {
        command.env_remove(key);
    }
    let output = command
        .output()
        .context("sidebar reopen: starting the resume command");
    if output.as_ref().is_ok_and(|output| output.status.success()) {
        entries.truncate(index);
    } else {
        entries.remove(index);
    }
    write_closed(&ctx, &entries)?;
    let output = output?;
    if !output.status.success() {
        bail!(
            "sidebar reopen: resume failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}
