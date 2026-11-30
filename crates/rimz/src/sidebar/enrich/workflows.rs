use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ids::{AgentKind, AgentSessionId};
use crate::store::run::RunRecord;
use crate::store::snapshot::{SidebarSnapshot, SidebarWorkflow, SidebarWorkflowStep};
use crate::store::workflow_run::{Record, StepAgents, Work, waits_on_user};

/// One line per live run; an ended run, and a shell loop task's command run, have none.
pub(super) fn seeds(records: &[Record], agents: &StepAgents<'_>) -> Vec<SidebarWorkflow> {
    records
        .iter()
        .filter_map(|record| project(record, agents))
        .collect()
}

pub(super) fn bind_agents(snapshot: &mut SidebarSnapshot, records: &[Record], runs: &[RunRecord]) {
    let agents = StepAgents::new(runs, &snapshot.agents);
    let identities = records
        .iter()
        .filter_map(|record| Some((record.id.clone(), step_agent(record, &agents)?)))
        .collect::<BTreeMap<_, _>>();
    if snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| group.workflows.iter())
        .all(|run| run.agent.as_ref() == identities.get(&run.run))
    {
        return;
    }
    for run in Arc::make_mut(&mut snapshot.worktree_groups)
        .iter_mut()
        .flat_map(|group| group.workflows.iter_mut())
    {
        run.agent = identities.get(&run.run).cloned();
    }
}

/// The step the line names: the one that waits on the user, else the oldest open step.
fn named_step(record: &Record, agents: &StepAgents<'_>) -> Option<(u64, bool)> {
    if let Some(step) = waits_on_user(record, agents) {
        return Some((step, true));
    }
    let oldest = record.open.values().min_by_key(|step| step.opened)?;
    Some((oldest.number, false))
}

/// The agent of the named step: the asking launch when the step waits on the user, else the
/// first launch with an agent row.
fn step_agent(record: &Record, agents: &StepAgents<'_>) -> Option<(AgentKind, AgentSessionId)> {
    let (number, asking) = named_step(record, agents)?;
    let Work::Launch { launches, .. } = &record.open.get(&number)?.work else {
        return None;
    };
    let asking_agent = asking.then(|| {
        launches
            .iter()
            .filter(|launch| agents.asking(launch))
            .find_map(|launch| agents.agent(launch))
    });
    asking_agent
        .flatten()
        .or_else(|| launches.iter().find_map(|launch| agents.agent(launch)))
        .map(|agent| (agent.kind.clone(), agent.agent_id.clone()))
}

fn project(record: &Record, agents: &StepAgents<'_>) -> Option<SidebarWorkflow> {
    if record.ended.is_some() || record.runs_task_command() {
        return None;
    }
    let step = named_step(record, agents).and_then(|(number, asking)| {
        let step = record.open.get(&number)?;
        Some(SidebarWorkflowStep {
            summary: step.summary.clone(),
            word: word(&step.work, asking).to_owned(),
            asking,
            opened: step.opened,
        })
    });
    Some(SidebarWorkflow {
        run: record.id.clone(),
        workflow: record.origin.label(),
        scope_path: record.checkout.to_string_lossy().into_owned(),
        step,
        open: record.open.len(),
        created_at: record.created_at,
        agent: step_agent(record, agents),
    })
}

/// What an open step waits on, in a word.
fn word(work: &Work, asking: bool) -> &'static str {
    match work {
        _ if asking => "asking",
        Work::Due => "due",
        Work::Held { .. } => "held",
        Work::Starting { .. } => "starting",
        Work::Command { .. } | Work::Launch { .. } => "running",
        Work::Watch => "watching",
        Work::Sleep { .. } => "sleeping",
        Work::Workflow { .. } => "calling",
    }
}
