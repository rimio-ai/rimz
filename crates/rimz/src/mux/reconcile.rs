use crate::diag::record::SidebarRepairStep;
use crate::ids::PaneId;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidebarRecovery {
    pub recovered: usize,
    pub closed: usize,
    pub failed: usize,
    pub deferred: usize,
    pub deferred_adds: usize,
    pub redocked: usize,
    pub misdocked: usize,
    pub repairs: Vec<SidebarViewRepair>,
    pub failures: Vec<SidebarRepairFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileScope {
    Full,
    AddMissing,
    MountMissing,
    CloseDuplicates,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarRepairFailure {
    pub view: String,
    pub step: SidebarRepairStep,
    pub pane: Option<PaneId>,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarViewRepair {
    pub view: String,
    pub closed: Vec<PaneId>,
    pub added: Option<PaneId>,
}

#[derive(Clone, Debug, Default)]
pub struct SidebarLiveness {
    pub claimed_panes: HashSet<PaneId>,
    pub has_unlocated: bool,
    pub young_panes: HashSet<PaneId>,
}

pub trait SidebarLivenessSource {
    fn sample(&self) -> SidebarLiveness;
}

impl SidebarLivenessSource for SidebarLiveness {
    fn sample(&self) -> SidebarLiveness {
        self.clone()
    }
}

pub(super) struct ViewSidebars {
    pub(super) view: String,
    pub(super) sidebar_panes: Vec<PaneId>,
    occupied: bool,
}

pub(super) struct ReconcilePane {
    pub(super) view: String,
    pub(super) pane_id: PaneId,
    pub(super) is_sidebar: bool,
}

pub(super) fn group_reconcile_panes(
    panes: impl IntoIterator<Item = ReconcilePane>,
) -> Vec<ViewSidebars> {
    let mut views = Vec::new();
    let mut index = HashMap::new();
    for pane in panes {
        let slot = *index.entry(pane.view.clone()).or_insert_with(|| {
            views.push(ViewSidebars {
                view: pane.view,
                sidebar_panes: Vec::new(),
                occupied: false,
            });
            views.len() - 1
        });
        if pane.is_sidebar {
            views[slot].sidebar_panes.push(pane.pane_id);
        } else {
            views[slot].occupied = true;
        }
    }
    views
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ViewVerdict {
    CloseDuplicates { view: String, close: Vec<PaneId> },
    Add { view: String },
    Replace { view: String, close: Vec<PaneId> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ReconcileAddOutcome {
    Verified(PaneId),
    VerifiedMisdocked(PaneId),
}

#[derive(Debug)]
pub(super) struct ReconcileAddErr {
    error: Box<crate::mux::MuxErr>,
    pane: Option<PaneId>,
    cleanup: Option<Box<crate::mux::MuxErr>>,
}

impl From<crate::mux::MuxErr> for ReconcileAddErr {
    fn from(error: crate::mux::MuxErr) -> Self {
        Self {
            error: Box::new(error),
            pane: None,
            cleanup: None,
        }
    }
}

impl ReconcileAddErr {
    pub(super) fn unproven(
        error: crate::mux::MuxErr,
        pane: PaneId,
        cleanup: crate::mux::Result<()>,
    ) -> Self {
        Self {
            error: Box::new(error),
            pane: Some(pane),
            cleanup: cleanup.err().map(Box::new),
        }
    }
}

#[derive(Debug)]
pub(super) struct ReconcileFailure {
    pub(super) view: String,
    pub(super) error: crate::mux::MuxErr,
}

impl ViewVerdict {
    fn view(&self) -> &str {
        match self {
            Self::CloseDuplicates { view, .. }
            | Self::Add { view }
            | Self::Replace { view, .. } => view,
        }
    }

    fn closes(&self) -> &[PaneId] {
        match self {
            Self::CloseDuplicates { close, .. } | Self::Replace { close, .. } => close,
            Self::Add { .. } => &[],
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ReconcilePlan {
    verdicts: Vec<ViewVerdict>,
}

impl ReconcilePlan {
    pub(super) fn close_panes(&self) -> Vec<PaneId> {
        self.verdicts
            .iter()
            .flat_map(ViewVerdict::closes)
            .cloned()
            .collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.verdicts.is_empty()
    }

    fn remaining_from(&self, index: usize, defer_adds: bool) -> usize {
        self.verdicts
            .get(index..)
            .unwrap_or_default()
            .iter()
            .filter(|verdict| !defer_adds || matches!(verdict, ViewVerdict::CloseDuplicates { .. }))
            .count()
    }

    pub(super) fn has_adds(&self) -> bool {
        self.verdicts
            .iter()
            .any(|verdict| !matches!(verdict, ViewVerdict::CloseDuplicates { .. }))
    }

    pub(super) fn add_views(&self) -> HashSet<String> {
        self.verdicts
            .iter()
            .filter_map(|verdict| match verdict {
                ViewVerdict::Add { view } | ViewVerdict::Replace { view, .. } => Some(view.clone()),
                ViewVerdict::CloseDuplicates { .. } => None,
            })
            .collect()
    }
}

pub(super) fn execute_reconcile_plan<Add, Close>(
    plan: ReconcilePlan,
    report: &mut SidebarRecovery,
    defer_adds: bool,
    mut add: Add,
    mut close: Close,
) -> Option<ReconcileFailure>
where
    Add: FnMut(&str, &[PaneId]) -> Result<ReconcileAddOutcome, ReconcileAddErr>,
    Close: FnMut(&PaneId) -> crate::mux::Result<()>,
{
    if defer_adds {
        let adds = plan
            .verdicts
            .iter()
            .filter(|verdict| !matches!(verdict, ViewVerdict::CloseDuplicates { .. }))
            .count();
        report.deferred += adds;
        report.deferred_adds += adds;
    }

    for (index, verdict) in plan.verdicts.iter().enumerate() {
        let mut repair = SidebarViewRepair {
            view: verdict.view().to_owned(),
            closed: Vec::new(),
            added: None,
        };
        let result = execute_reconcile_verdict(
            verdict,
            report,
            &mut repair,
            defer_adds,
            &mut add,
            &mut close,
        );
        if !repair.closed.is_empty() || repair.added.is_some() {
            report.repairs.push(repair);
        }
        if let Err(error) = result {
            return reconcile_failure(&plan, report, index, defer_adds, verdict.view(), error);
        }
    }
    None
}

pub(super) fn execute_close_plan<Close>(
    plan: ReconcilePlan,
    report: &mut SidebarRecovery,
    close: Close,
) -> Option<ReconcileFailure>
where
    Close: FnMut(&PaneId) -> crate::mux::Result<()>,
{
    let refuse_add = |view: &str, _: &[PaneId]| {
        Err(ReconcileAddErr::from(crate::mux::MuxErr::Output {
            program: "rimz".to_owned(),
            reason: format!("a close-only sidebar pass planned an add in view `{view}`"),
        }))
    };
    execute_reconcile_plan(plan, report, false, refuse_add, close)
}

fn execute_reconcile_verdict<Add, Close>(
    verdict: &ViewVerdict,
    report: &mut SidebarRecovery,
    repair: &mut SidebarViewRepair,
    defer_adds: bool,
    add: &mut Add,
    close: &mut Close,
) -> crate::mux::Result<()>
where
    Add: FnMut(&str, &[PaneId]) -> Result<ReconcileAddOutcome, ReconcileAddErr>,
    Close: FnMut(&PaneId) -> crate::mux::Result<()>,
{
    match verdict {
        ViewVerdict::CloseDuplicates { close: panes, .. } => {
            close_panes(panes, report, repair, close)
        }
        ViewVerdict::Add { view } | ViewVerdict::Replace { view, .. } => {
            if defer_adds {
                return Ok(());
            }
            let outcome =
                add(view, verdict.closes()).map_err(|err| record_add_failure(view, err, report))?;
            let (ReconcileAddOutcome::Verified(pane)
            | ReconcileAddOutcome::VerifiedMisdocked(pane)) = &outcome;
            repair.added = Some(pane.clone());
            close_panes(verdict.closes(), report, repair, close)?;
            record_add(outcome, report);
            Ok(())
        }
    }
}

fn close_panes<Close>(
    panes: &[PaneId],
    report: &mut SidebarRecovery,
    repair: &mut SidebarViewRepair,
    close: &mut Close,
) -> crate::mux::Result<()>
where
    Close: FnMut(&PaneId) -> crate::mux::Result<()>,
{
    for pane in panes {
        if let Err(error) = close(pane) {
            report.failures.push(SidebarRepairFailure {
                view: repair.view.clone(),
                step: SidebarRepairStep::Close,
                pane: Some(pane.clone()),
                error: error.to_string(),
            });
            return Err(error);
        }
        report.closed += 1;
        repair.closed.push(pane.clone());
    }
    Ok(())
}

fn record_add_failure(
    view: &str,
    err: ReconcileAddErr,
    report: &mut SidebarRecovery,
) -> crate::mux::MuxErr {
    let failure = |step, error: &crate::mux::MuxErr| SidebarRepairFailure {
        view: view.to_owned(),
        step,
        pane: err.pane.clone(),
        error: error.to_string(),
    };
    report
        .failures
        .push(failure(SidebarRepairStep::Add, &err.error));
    if let Some(cleanup) = &err.cleanup {
        report
            .failures
            .push(failure(SidebarRepairStep::CleanupKill, cleanup));
    }
    *err.error
}

fn record_add(outcome: ReconcileAddOutcome, report: &mut SidebarRecovery) {
    match outcome {
        ReconcileAddOutcome::Verified(_) => report.recovered += 1,
        ReconcileAddOutcome::VerifiedMisdocked(_) => {
            report.recovered += 1;
            report.misdocked += 1;
        }
    }
}

fn reconcile_failure(
    plan: &ReconcilePlan,
    report: &mut SidebarRecovery,
    index: usize,
    defer_adds: bool,
    view: &str,
    error: crate::mux::MuxErr,
) -> Option<ReconcileFailure> {
    report.failed += plan.remaining_from(index, defer_adds);
    Some(ReconcileFailure {
        view: view.to_owned(),
        error,
    })
}

pub(super) fn plan_reconcile(
    views: &[ViewSidebars],
    live: &SidebarLiveness,
    scope: ReconcileScope,
) -> ReconcilePlan {
    let verdicts = views.iter().filter_map(|view| match scope {
        ReconcileScope::Full => full_verdict(view, live),
        ReconcileScope::AddMissing | ReconcileScope::MountMissing => {
            (view.occupied && view.sidebar_panes.is_empty()).then(|| ViewVerdict::Add {
                view: view.view.clone(),
            })
        }
        ReconcileScope::CloseDuplicates => duplicate_verdict(view, live),
    });
    ReconcilePlan {
        verdicts: verdicts.collect(),
    }
}

fn full_verdict(view: &ViewSidebars, live: &SidebarLiveness) -> Option<ViewVerdict> {
    if view.occupied {
        let keep = sidebar_to_keep(view, live, live.has_unlocated);
        return match keep {
            Some(keep) => close_verdict(view, unkept_sidebars(view, Some(keep))),
            None if view.sidebar_panes.is_empty() => Some(ViewVerdict::Add {
                view: view.view.clone(),
            }),
            None => Some(ViewVerdict::Replace {
                view: view.view.clone(),
                close: view.sidebar_panes.clone(),
            }),
        };
    }
    if live.has_unlocated {
        let keep = sidebar_to_keep(view, live, !view.sidebar_panes.is_empty());
        return close_verdict(view, unkept_sidebars(view, keep));
    }
    close_verdict(view, view.sidebar_panes.clone())
}

fn duplicate_verdict(view: &ViewSidebars, live: &SidebarLiveness) -> Option<ViewVerdict> {
    if view.sidebar_panes.len() < 2 {
        return None;
    }
    let keep = view
        .sidebar_panes
        .iter()
        .position(|pane| live.claimed_panes.contains(pane))?;
    close_verdict(view, unkept_sidebars(view, Some(keep)))
}

fn close_verdict(view: &ViewSidebars, close: Vec<PaneId>) -> Option<ViewVerdict> {
    (!close.is_empty()).then(|| ViewVerdict::CloseDuplicates {
        view: view.view.clone(),
        close,
    })
}

fn sidebar_to_keep(
    view: &ViewSidebars,
    live: &SidebarLiveness,
    keep_unclaimed: bool,
) -> Option<usize> {
    view.sidebar_panes
        .iter()
        .position(|pane| live.claimed_panes.contains(pane))
        .or_else(|| {
            view.sidebar_panes
                .iter()
                .position(|pane| live.young_panes.contains(pane))
        })
        .or_else(|| {
            keep_unclaimed
                .then_some(0)
                .filter(|_| !view.sidebar_panes.is_empty())
        })
}

fn unkept_sidebars(view: &ViewSidebars, keep: Option<usize>) -> Vec<PaneId> {
    view.sidebar_panes
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != keep)
        .map(|(_, pane)| pane.clone())
        .collect()
}

#[cfg(test)]
mod tests;
