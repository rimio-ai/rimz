//! `rimz agents idle-stop` — the hidden helper the sidebar producer spawns to
//! stop an agent whose `stop --when-idle` request is due.

use anyhow::{Context, Result};
use jiff::Timestamp;

use rimz::harness::assist_log::{Assist, AssistRecord};
use rimz::harness::idle_stop::{IdleStopHelperRequest, Verdict, closing_with, decide};
use rimz::store::snapshot::find_agent;

use super::stop::stop_run;
use super::{Ctx, GlobalFlags, StopTerms, TabClose, stop_resolved_with};

pub fn run_idle_stop(request: IdleStopHelperRequest, globals: &GlobalFlags) -> Result<()> {
    let ctx = Ctx::for_workspace(request.workspace_id.clone(), Some(request.pane_id.mux()))?;
    let snapshot = ctx
        .published_snapshot()
        .context("reading idle-stop snapshot")?;
    let Some(agent) = find_agent(&snapshot.agents, &request.kind, &request.agent_id) else {
        return Ok(());
    };
    let pending = || {
        rimz::store::idle_stop::read(ctx.store.paths())
            .into_iter()
            .find(|pending| pending.kind == request.kind && pending.agent_id == request.agent_id)
            .map(|pending| pending.stop)
    };
    let Some(stop) = pending() else {
        return Ok(());
    };
    if snapshot.live_agent_pane(&request.kind, &request.agent_id) != Some(request.pane_id) {
        return Ok(());
    }
    let verdict = decide(&ctx.store, &snapshot.agents, agent, &stop, Timestamp::now())
        .context("deciding whether the idle stop is due")?;
    if !matches!(verdict, Verdict::Stop { .. }) {
        tracing::debug!(agent = %request.label, ?verdict, "idle stop held");
        return Ok(());
    }
    // `decide` matches runs by session; the stop picks one by name, which
    // another kind's or session's live run can share. A session run the stop
    // closes settles at rest, never canceled.
    let mut sessions = Vec::new();
    for target in std::iter::once(agent).chain(closing_with(&snapshot.agents, agent)) {
        let Some(run) = stop_run(&ctx.store, target)?.filter(|run| !run.status.is_terminal())
        else {
            continue;
        };
        if run.lifecycle != rimz::store::run::RunLifecycle::Session {
            tracing::debug!(agent = %request.label, "idle stop held: it would cancel a run");
            return Ok(());
        }
        sessions.push(run.run_id);
    }
    let Verdict::Stop { idle_secs } =
        decide(&ctx.store, &snapshot.agents, agent, &stop, Timestamp::now())?
    else {
        return Ok(());
    };
    // A request withdrawn or replaced while this helper read is not this one.
    if pending().as_ref() != Some(&stop) {
        return Ok(());
    }
    // A stop that closes the agent's pane retires the session, and with it the
    // request; one that leaves the pane open leaves the request armed for the
    // producer's next ask. The stop's own hosting read is a mux call, so the
    // request is read again after it, and session runs settle only once that
    // re-check passes, just before anything closes.
    let still_due = || pending().as_ref() == Some(&stop);
    let settle_sessions = || -> Result<()> {
        for run_id in &sessions {
            rimz::harness::run::settle_session_exit(&ctx.store, run_id, None, || None)?;
        }
        Ok(())
    };
    let terms = StopTerms {
        run: None,
        still_due: Some(&still_due),
        before_stop: Some(&settle_sessions),
        read: None,
        tab: TabClose::Never,
    };
    let Some(mut stops) = stop_resolved_with(&ctx, globals, &snapshot, &[agent], terms)? else {
        return Ok(());
    };
    let outcome = stops.remove(0);
    rimz::harness::assist_log::append(&AssistRecord {
        at: Timestamp::now(),
        assist: Assist::IdleStop {
            kind: request.kind,
            agent_id: request.agent_id,
            idle_secs,
            idle_after_secs: stop.after_secs,
            requested_by: stop.requested_by,
            stopped: outcome.root_stopped(),
            error: outcome.error(),
            label: request.label.clone(),
        },
    });
    outcome
        .into_result(&request.label)
        .context("stopping the idle agent")
}
