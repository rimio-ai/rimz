use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rimz::agents::definition::PermissionMode;
use rimz::agents::{EffortAuthority, ModelCatalog, ModelEntry, TierSkipReason};
use rimz::config::tiers::ModelTier;
use rimz::config::{
    CombinationFields, CombinationKey, HarnessRefusal, HarnessTarget, HarnessTargetKind,
    HarnessTargetModel, MachineConfig,
};
use rimz::harness::plan::{CachedAccountStatus, WarningRow};
use rimz::harness::prompt_compose::TEXT_PROMPT_LIMIT;
use rimz::harness::spec::TuningSource;
use rimz::launcher::placement::Placement;
use rimz::store::snapshot::SidebarSnapshot;
use rimz::utils::suggest::nearest_name;
use rimz::worktree::WorktreeClass;
use rimz::{RuntimePaths, StatePaths};
use unicode_width::UnicodeWidthStr;

use crate::cli::agents_cmd::draft::{
    AccountLayer, DraftParse, DraftPlace, LaunchDraft, LaunchFlagValue, LexError, Pending,
    PreviewAccount, PreviewContext, PreviewError, PreviewFast, PreviewFastState, PreviewMode,
    PreviewWarning, ResolutionPreview, Slot, SpannedWord, TeamDraft, TeamDraftParse,
    TeamDraftSlots, TeamSlot, launch_flag_value_mode, lex_spanned, quote_word, set_flag,
    set_team_flag,
};
use crate::cli::render::render_harness_refusal;

use super::actions::{CardCohort, CardPlace, SeatStatus};
use super::launch::{
    LaunchSetup, Place, PlaceOption, Profile, Team, canonicalize_pin_key, fast_flag,
    fold_model_name, launch_args_for_combination, mode_display, model_label_and_differs,
    open_pane_label, open_tab_label, place_args, place_flag_text, provider_brand_key,
    resolve_cwd_path, resolve_provider_and_fast, root_checkout_name, same_path, split_new_query,
    team_open_label,
};
use super::model::{
    Action, Candidate, Effect, FooterCommand, PaletteState, SelectedNewRow, command_line,
};
use super::picker::FormField;
use super::prompt_editor::{char_count_label, line_count_label};

pub(super) const PREVIEW_FRESH_MAX_AGE: Duration = Duration::from_secs(30);
pub(super) const WORKTREE_CLASS_DEBOUNCE: Duration = PreviewTrigger::QueryIdle.delay();
pub(super) const WORKTREE_CLASS_MAX_AGE: Duration = PREVIEW_FRESH_MAX_AGE;
pub(super) const REVALIDATION_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) const NO_PANE_TO_SPLIT: &str = "no pane to split from here";

pub(super) type DraftParser = Arc<dyn Fn(&str) -> DraftParse + Send + Sync>;

pub(super) const PREVIEW_RESOLVING_SLOW_AFTER: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PreviewKey {
    pub(super) row_id: String,
    pub(super) argv: Vec<String>,
    pub(super) seats: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PreviewTrigger {
    #[default]
    ListSelection,
    PickerHighlight,
    QueryIdle,
    Immediate,
}

impl PreviewTrigger {
    pub(super) const fn delay(self) -> Duration {
        match self {
            Self::ListSelection => Duration::from_millis(120),
            Self::PickerHighlight => Duration::from_millis(200),
            Self::QueryIdle => Duration::from_millis(250),
            Self::Immediate => Duration::ZERO,
        }
    }
}

pub(super) const PREVIEW_FAILED_TAIL: &str = " · ⏎ still launches";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewOutcome {
    Resolved(Box<ResolutionPreview>),
    Refused(String),
    Failed {
        reason: String,
        detail: Option<String>,
    },
}

impl PreviewOutcome {
    #[cfg(test)]
    pub(super) fn resolved(preview: ResolutionPreview) -> Self {
        Self::Resolved(Box::new(preview))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewResult {
    pub(super) key: PreviewKey,
    pub(super) seat: Option<String>,
    pub(super) outcome: PreviewOutcome,
    pub(super) resolved_at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PreviewViewState {
    #[default]
    Unresolved,
    Fresh,
    Resolving,
    DraftNotReady,
    Refused,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PreviewWarningsView {
    pub(super) lines: Vec<String>,
    pub(super) overflow_count: usize,
    pub(super) faint: bool,
}

impl PreviewWarningsView {
    pub(super) fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.overflow_count == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StripWarning {
    pub(super) text: String,
    pub(super) extra: usize,
    pub(super) faint: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PreviewState {
    pub(super) active_key: Option<PreviewKey>,
    pub(super) expected_seats: usize,
    pub(super) result: Option<PreviewResult>,
    pub(super) last_resolved: Option<PreviewResult>,
    pub(super) seat_results: HashMap<String, PreviewResult>,
    pub(super) last_seat_resolved: Option<(String, HashMap<String, PreviewResult>)>,
    pub(super) resolving_since: Option<Instant>,
    pub(super) resolving_slow: bool,
}

impl PreviewState {
    fn save_previous_resolved(&mut self) {
        if let Some(prev) = self.result.take()
            && matches!(prev.outcome, PreviewOutcome::Resolved(_))
        {
            self.last_resolved = Some(prev);
        }
        if !self.seat_results.is_empty()
            && let Some(prev_key) = self.active_key.as_ref()
        {
            let resolved: HashMap<String, PreviewResult> = self
                .seat_results
                .drain()
                .filter(|(_, res)| matches!(res.outcome, PreviewOutcome::Resolved(_)))
                .collect();
            if !resolved.is_empty() {
                self.last_seat_resolved = Some((prev_key.row_id.clone(), resolved));
            }
        } else {
            self.seat_results.clear();
        }
    }

    pub(super) fn is_complete(&self) -> bool {
        let Some(active) = self.active_key.as_ref() else {
            return false;
        };
        if self.expected_seats == 0 {
            self.result.as_ref().is_some_and(|res| &res.key == active)
        } else {
            self.seat_results.len() >= self.expected_seats
                && self.seat_results.values().all(|res| &res.key == active)
        }
    }

    pub(super) fn is_fresh(&self, key: &PreviewKey, expected_seats: usize, now: Instant) -> bool {
        if expected_seats == 0 {
            self.result.as_ref().is_some_and(|res| {
                res.key == *key
                    && matches!(res.outcome, PreviewOutcome::Resolved(_))
                    && now.saturating_duration_since(res.resolved_at) < PREVIEW_FRESH_MAX_AGE
            })
        } else {
            self.active_key.as_ref() == Some(key)
                && self.seat_results.len() >= expected_seats
                && self.seat_results.values().all(|res| {
                    res.key == *key
                        && matches!(res.outcome, PreviewOutcome::Resolved(_))
                        && now.saturating_duration_since(res.resolved_at) < PREVIEW_FRESH_MAX_AGE
                })
        }
    }

    pub(super) fn sync_key(
        &mut self,
        key: Option<PreviewKey>,
        expected_seats: usize,
        now: Instant,
    ) {
        if self.active_key == key && self.expected_seats == expected_seats {
            return;
        }
        self.save_previous_resolved();
        self.active_key = key;
        self.expected_seats = if self.active_key.is_some() {
            expected_seats
        } else {
            0
        };
        self.resolving_since = self.active_key.as_ref().map(|_| now);
        self.resolving_slow = false;
    }

    pub(super) fn tick_resolving(&mut self, now: Instant) -> bool {
        if self.active_key.is_none() || self.is_complete() || self.resolving_slow {
            return false;
        }
        let Some(since) = self.resolving_since else {
            return false;
        };
        if now.saturating_duration_since(since) >= PREVIEW_RESOLVING_SLOW_AFTER {
            self.resolving_slow = true;
            return true;
        }
        false
    }

    pub(super) fn resolving_deadline(&self, now: Instant) -> Option<Duration> {
        if self.active_key.is_none() || self.is_complete() || self.resolving_slow {
            return None;
        }
        let since = self.resolving_since?;
        let target = since + PREVIEW_RESOLVING_SLOW_AFTER;
        Some(target.saturating_duration_since(now))
    }

    pub(super) fn apply_result(
        &mut self,
        result: PreviewResult,
        current: Option<(&PreviewKey, usize)>,
    ) -> bool {
        let expected_key = current.map(|(k, _)| k).or(self.active_key.as_ref());
        if expected_key != Some(&result.key) {
            return false;
        }
        let target_seats = current.map_or(self.expected_seats, |(_, seats)| seats);
        if self.active_key.as_ref() != Some(&result.key) {
            self.save_previous_resolved();
            self.active_key = Some(result.key.clone());
            self.expected_seats = target_seats;
        } else if target_seats > 0 {
            self.expected_seats = target_seats;
        }
        if let Some(role) = result.seat.clone() {
            if self.expected_seats == 0 {
                self.expected_seats = 1;
            }
            let changed = self.seat_results.get(&role) != Some(&result);
            self.seat_results.insert(role, result);
            if self.seat_results.len() >= self.expected_seats {
                self.resolving_since = None;
                self.resolving_slow = false;
                if let Some(active) = self.active_key.as_ref() {
                    let resolved: HashMap<String, PreviewResult> = self
                        .seat_results
                        .iter()
                        .filter(|(_, res)| matches!(res.outcome, PreviewOutcome::Resolved(_)))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    if !resolved.is_empty() {
                        self.last_seat_resolved = Some((active.row_id.clone(), resolved));
                    }
                }
            }
            return changed;
        }
        self.expected_seats = 0;
        self.resolving_since = None;
        self.resolving_slow = false;
        let changed = self.result.as_ref() != Some(&result);
        if matches!(result.outcome, PreviewOutcome::Resolved(_)) {
            self.last_resolved = Some(result.clone());
        }
        self.result = Some(result);
        changed
    }
}

struct ScheduledPreview {
    key: PreviewKey,
    requests: Vec<PreviewRequest>,
    due_at: Instant,
}

struct ScheduledWorktrees {
    names: Vec<String>,
    due_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CachedWorktreeClass {
    pub(super) class: Option<WorktreeClass>,
    pub(super) cached_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewRequest {
    pub(super) key: PreviewKey,
    pub(super) query: String,
    pub(super) seat: Option<String>,
}

#[derive(Clone)]
pub(super) struct PreviewEnv {
    pub(super) machine: Arc<MachineConfig>,
    pub(super) workspace: rimz::ResolvedWorkspace,
    pub(super) repo_root: Option<PathBuf>,
    pub(super) runtime_paths: RuntimePaths,
    pub(super) state_paths: StatePaths,
    pub(super) now: Option<Timestamp>,
}

struct PreviewShared {
    pending: VecDeque<(PreviewRequest, u64)>,
    pin_queue: VecDeque<PreviewRequest>,
    pending_worktrees: VecDeque<String>,
    in_flight_key: Option<PreviewKey>,
    in_flight_seat: Option<String>,
    in_flight_recheck: bool,
    in_flight_worktree: Option<String>,
    completed: Vec<(PreviewKey, Option<String>, PreviewOutcome, Instant, bool)>,
    completed_worktrees: Vec<(String, Option<WorktreeClass>)>,
    snapshot: Option<Arc<SidebarSnapshot>>,
    shutdown: bool,
}

type PreviewRunner =
    Box<dyn FnMut(&PreviewRequest, Option<&SidebarSnapshot>, u64) -> PreviewOutcome + Send>;
type WorktreeClassifier = Box<dyn FnMut(&str) -> Option<WorktreeClass> + Send>;

pub(super) fn canonical_worktree_key(name: &str) -> String {
    rimz::worktree::parse_requested_name(name).map_or_else(|_| name.to_owned(), |req| req.name)
}

pub(super) fn cached_worktree_class(
    classes: &HashMap<String, CachedWorktreeClass>,
    name: &str,
) -> Option<WorktreeClass> {
    classes.get(name).and_then(|entry| entry.class).or_else(|| {
        let key = canonical_worktree_key(name);
        (key != name)
            .then(|| classes.get(&key).and_then(|entry| entry.class))
            .flatten()
    })
}

fn split_anyhow_error(err: impl Into<anyhow::Error>) -> (String, Option<String>) {
    let err = err.into();
    let mut chain = err.chain();
    let reason = chain
        .next()
        .map(ToString::to_string)
        .unwrap_or_else(|| err.to_string());
    let rest: Vec<String> = chain.map(ToString::to_string).collect();
    let detail = (!rest.is_empty()).then(|| rest.join(": "));
    (reason, detail)
}

pub(super) struct PreviewWorker {
    shared: Arc<(Mutex<PreviewShared>, Condvar)>,
    runner: Option<PreviewRunner>,
    worktree_classifier: Option<WorktreeClassifier>,
    scheduled: Option<ScheduledPreview>,
    scheduled_worktrees: Option<ScheduledWorktrees>,
    last_dispatched: Option<PreviewKey>,
    next_recheck_gen: u64,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PreviewWorker {
    pub(super) fn new() -> Self {
        Self::from_runners(None, None)
    }

    pub(super) fn set_env(&mut self, env: Arc<PreviewEnv>) {
        if self.handle.is_some() || self.runner.is_some() || self.worktree_classifier.is_some() {
            return;
        }
        let worktree_env = Arc::clone(&env);
        self.worktree_classifier = Some(Box::new(move |name| {
            let repo_root = worktree_env.repo_root.as_deref()?;
            rimz::worktree::classify_named(repo_root, &worktree_env.machine.agents.worktree, name)
                .ok()
        }));
        let mut machine_cache = Arc::clone(&env.machine);
        let mut effective_cache: Option<rimz::config::effective::LaunchAgents> = None;
        let mut last_recheck_gen = 0u64;
        let mut last_recheck_err: Option<(String, Option<String>)> = None;
        self.runner = Some(Box::new(move |req, snapshot, recheck_gen| {
            if recheck_gen != 0 {
                if recheck_gen != last_recheck_gen {
                    last_recheck_gen = recheck_gen;
                    last_recheck_err = None;
                    match rimz::config::MachineConfig::load() {
                        Ok(machine) => {
                            machine_cache = Arc::new(machine);
                            match rimz::config::effective::load(
                                &machine_cache,
                                &env.workspace.project_root,
                            ) {
                                Ok(effective) => effective_cache = Some(effective),
                                Err(err) => {
                                    effective_cache = None;
                                    last_recheck_err = Some(split_anyhow_error(err));
                                }
                            }
                        }
                        Err(err) => {
                            effective_cache = None;
                            last_recheck_err = Some(split_anyhow_error(err));
                        }
                    }
                }
                if let Some((reason, detail)) = &last_recheck_err {
                    return PreviewOutcome::Failed {
                        reason: reason.clone(),
                        detail: detail.clone(),
                    };
                }
            }
            let effective = if let Some(effective) = effective_cache.as_ref() {
                effective
            } else {
                match rimz::config::effective::load(&machine_cache, &env.workspace.project_root) {
                    Ok(effective) => effective_cache.insert(effective),
                    Err(err) => {
                        let (reason, detail) = split_anyhow_error(err);
                        return PreviewOutcome::Failed { reason, detail };
                    }
                }
            };
            if let Some(role) = req.seat.as_deref() {
                let TeamDraftParse::Ready(draft) = TeamDraft::parse(&req.query) else {
                    return PreviewOutcome::Failed {
                        reason: "draft did not parse".to_owned(),
                        detail: None,
                    };
                };
                let slots = draft.slots();
                let lane = match slots.place.or(slots.lane) {
                    Some(name) if !name.is_empty() => Some(rimz::ids::LaneName::dashed(name)),
                    Some(_) => None,
                    None => Some(rimz::ids::LaneName::dashed(slots.team)),
                };
                let ctx = PreviewContext {
                    snapshot,
                    machine: &machine_cache,
                    effective,
                    room: Some((&env.runtime_paths, &env.state_paths)),
                    lane: lane.as_ref(),
                    cwd: &env.workspace.project_root,
                    repo_root: env.repo_root.as_deref(),
                    now: env.now.unwrap_or_else(Timestamp::now),
                };
                return match draft.preview_seat(role, &ctx) {
                    Ok(preview) => PreviewOutcome::Resolved(Box::new(preview)),
                    Err(PreviewError::Refused(msg)) => PreviewOutcome::Refused(msg),
                    Err(PreviewError::Failed { reason, detail }) => {
                        PreviewOutcome::Failed { reason, detail }
                    }
                };
            }
            let DraftParse::Ready(draft) = LaunchDraft::parse(&req.query) else {
                return PreviewOutcome::Failed {
                    reason: "draft did not parse".to_owned(),
                    detail: None,
                };
            };
            let lane = rimz::launcher::context::current_channel_with(
                &env.workspace,
                rimz::utils::env::var(rimz::workspace::ENV_CHANNEL).ok(),
                || {
                    let agents = &snapshot?.agents;
                    let caller = rimz::harness::ancestry::resolve_caller(agents)?;
                    Some((caller, agents.to_vec()))
                },
            )
            .into_name();
            let ctx = PreviewContext {
                snapshot,
                machine: &machine_cache,
                effective,
                room: Some((&env.runtime_paths, &env.state_paths)),
                lane: lane.as_ref(),
                cwd: &env.workspace.project_root,
                repo_root: env.repo_root.as_deref(),
                now: env.now.unwrap_or_else(Timestamp::now),
            };
            match draft.preview(&ctx) {
                Ok(preview) => PreviewOutcome::Resolved(Box::new(preview)),
                Err(PreviewError::Refused(msg)) => PreviewOutcome::Refused(msg),
                Err(PreviewError::Failed { reason, detail }) => {
                    PreviewOutcome::Failed { reason, detail }
                }
            }
        }));
    }

    #[cfg(test)]
    pub(super) fn with_runner(
        runner: impl Fn(&PreviewRequest) -> PreviewOutcome + Send + 'static,
    ) -> Self {
        Self::from_runners(Some(Box::new(move |req, _, _| runner(req))), None)
    }

    #[cfg(test)]
    pub(super) fn with_worktree_classifier(
        classifier: impl Fn(&str) -> Option<WorktreeClass> + Send + 'static,
    ) -> Self {
        Self::from_runners(None, Some(Box::new(classifier)))
    }

    #[cfg(test)]
    pub(super) fn with_runner_and_worktree_classifier(
        runner: impl Fn(&PreviewRequest) -> PreviewOutcome + Send + 'static,
        classifier: impl Fn(&str) -> Option<WorktreeClass> + Send + 'static,
    ) -> Self {
        Self::from_runners(
            Some(Box::new(move |req, _, _| runner(req))),
            Some(Box::new(classifier)),
        )
    }

    pub(super) fn schedule_worktrees(&mut self, names: Vec<String>, now: Instant) {
        let mut names = {
            let (lock, _) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            guard
                .pending_worktrees
                .retain(|queued| names.iter().any(|name| name == queued));
            names
                .into_iter()
                .filter(|name| {
                    guard.in_flight_worktree.as_deref() != Some(name.as_str())
                        && !guard.pending_worktrees.iter().any(|queued| queued == name)
                        && !guard
                            .completed_worktrees
                            .iter()
                            .any(|(done, _)| done == name)
                })
                .collect::<Vec<_>>()
        };
        names.dedup();
        if names.is_empty() {
            self.scheduled_worktrees = None;
            return;
        }
        if self
            .scheduled_worktrees
            .as_ref()
            .is_some_and(|existing| existing.names == names)
        {
            return;
        }
        self.scheduled_worktrees = Some(ScheduledWorktrees {
            names,
            due_at: now + WORKTREE_CLASS_DEBOUNCE,
        });
    }

    #[cfg(test)]
    pub(super) fn request_worktrees(&mut self, names: Vec<String>) {
        self.dispatch_worktrees_now(names);
    }

    fn dispatch_worktrees_now(&mut self, names: Vec<String>) {
        if names.is_empty() || !self.ensure_started() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        let mut pushed = false;
        for name in names {
            let tracked = guard.in_flight_worktree.as_deref() == Some(name.as_str())
                || guard.pending_worktrees.iter().any(|queued| queued == &name)
                || guard
                    .completed_worktrees
                    .iter()
                    .any(|(done, _)| done == &name);
            if !tracked {
                guard.pending_worktrees.push_back(name);
                pushed = true;
            }
        }
        if pushed {
            cvar.notify_one();
        }
    }

    fn from_runners(
        runner: Option<PreviewRunner>,
        worktree_classifier: Option<WorktreeClassifier>,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(PreviewShared {
                pending: VecDeque::new(),
                pin_queue: VecDeque::new(),
                pending_worktrees: VecDeque::new(),
                in_flight_key: None,
                in_flight_seat: None,
                in_flight_recheck: false,
                in_flight_worktree: None,
                completed: Vec::new(),
                completed_worktrees: Vec::new(),
                snapshot: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        Self {
            shared,
            runner,
            worktree_classifier,
            scheduled: None,
            scheduled_worktrees: None,
            last_dispatched: None,
            next_recheck_gen: 0,
            handle: None,
        }
    }

    pub(super) fn set_snapshot(&mut self, snapshot: Option<Arc<SidebarSnapshot>>) {
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.snapshot = snapshot;
    }

    fn ensure_started(&mut self) -> bool {
        if self.handle.is_some() {
            return true;
        }
        if self.runner.is_none() && self.worktree_classifier.is_none() {
            return false;
        }
        let mut runner = self.runner.take();
        let mut worktree_classifier = self.worktree_classifier.take();
        let shared = Arc::clone(&self.shared);
        enum WorkerJob {
            Worktree(String),
            Preview(PreviewRequest, Option<Arc<SidebarSnapshot>>, u64),
        }
        match std::thread::Builder::new()
            .name("rimz-palette-preview".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*shared;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                        loop {
                            if guard.shutdown {
                                return;
                            }
                            if let Some((req, recheck_gen)) = guard
                                .pending
                                .pop_front()
                                .or_else(|| guard.pin_queue.pop_front().map(|req| (req, 0)))
                            {
                                guard.in_flight_key = Some(req.key.clone());
                                guard.in_flight_seat = req.seat.clone();
                                guard.in_flight_recheck = recheck_gen != 0;
                                break WorkerJob::Preview(req, guard.snapshot.clone(), recheck_gen);
                            }
                            if let Some(name) = guard.pending_worktrees.pop_front() {
                                guard.in_flight_worktree = Some(name.clone());
                                break WorkerJob::Worktree(name);
                            }
                            guard = cvar.wait(guard).unwrap_or_else(|err| err.into_inner());
                        }
                    };
                    match job {
                        WorkerJob::Worktree(name) => {
                            let class = worktree_classifier.as_mut().and_then(|f| f(&name));
                            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                            guard.in_flight_worktree = None;
                            guard.completed_worktrees.push((name, class));
                        }
                        WorkerJob::Preview(req, snapshot, recheck_gen) => {
                            let outcome = match runner.as_mut() {
                                Some(run) => run(&req, snapshot.as_deref(), recheck_gen),
                                None => PreviewOutcome::Failed {
                                    reason: "preview worker unavailable".to_owned(),
                                    detail: None,
                                },
                            };
                            let resolved_at = Instant::now();
                            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                            guard.in_flight_key = None;
                            guard.in_flight_seat = None;
                            guard.in_flight_recheck = false;
                            let superseded_by_recheck = recheck_gen == 0
                                && guard.pending.iter().any(|(p, pending_gen)| {
                                    *pending_gen != 0 && p.key == req.key && p.seat == req.seat
                                });
                            if !superseded_by_recheck {
                                guard.completed.push((
                                    req.key,
                                    req.seat,
                                    outcome,
                                    resolved_at,
                                    recheck_gen != 0,
                                ));
                            }
                        }
                    }
                }
            }) {
            Ok(handle) => {
                self.handle = Some(handle);
                true
            }
            Err(error) => {
                tracing::debug!(%error, "cannot spawn palette preview worker");
                false
            }
        }
    }

    fn dispatch_batch_now(&mut self, requests: Vec<PreviewRequest>) -> bool {
        let Some(key) = requests.first().map(|req| req.key.clone()) else {
            return false;
        };
        if !self.ensure_started() {
            return false;
        }
        self.last_dispatched = Some(key);
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.pending.clear();
        let mut pushed = false;
        for req in requests {
            guard
                .pin_queue
                .retain(|queued| queued.key != req.key || queued.seat != req.seat);
            let in_flight =
                guard.in_flight_key.as_ref() == Some(&req.key) && guard.in_flight_seat == req.seat;
            let completed = guard
                .completed
                .iter()
                .any(|(done_key, done_seat, _, _, _)| {
                    done_key == &req.key && done_seat == &req.seat
                });
            if !in_flight && !completed {
                guard.pending.push_back((req, 0));
                pushed = true;
            }
        }
        if pushed {
            cvar.notify_one();
        }
        true
    }

    #[cfg(test)]
    pub(super) fn request(&mut self, req: PreviewRequest) {
        self.schedule_batch(vec![req], PreviewTrigger::Immediate, Instant::now());
    }

    #[cfg(test)]
    pub(super) fn schedule(&mut self, req: PreviewRequest, trigger: PreviewTrigger, now: Instant) {
        self.schedule_batch(vec![req], trigger, now);
    }

    pub(super) fn schedule_batch(
        &mut self,
        requests: Vec<PreviewRequest>,
        trigger: PreviewTrigger,
        now: Instant,
    ) {
        let Some(key) = requests.first().map(|req| req.key.clone()) else {
            return;
        };
        if self.last_dispatched.as_ref() == Some(&key) {
            self.scheduled = None;
            return;
        }
        self.last_dispatched = None;
        let delay = trigger.delay();
        if delay.is_zero() {
            self.scheduled = None;
            self.dispatch_batch_now(requests);
            return;
        }
        if let Some(existing) = self
            .scheduled
            .as_mut()
            .filter(|existing| existing.key == key)
        {
            existing.requests = requests;
        } else {
            let (lock, _) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            guard.pending.retain(|(p, _)| p.key == key);
            self.scheduled = Some(ScheduledPreview {
                key,
                requests,
                due_at: now + delay,
            });
        }
    }

    #[cfg(test)]
    pub(super) fn request_immediate(&mut self, req: PreviewRequest) -> bool {
        self.dispatch_immediate_batch(vec![req], false)
    }

    pub(super) fn request_immediate_batch(&mut self, requests: Vec<PreviewRequest>) -> bool {
        self.dispatch_immediate_batch(requests, true)
    }

    fn dispatch_immediate_batch(&mut self, requests: Vec<PreviewRequest>, recheck: bool) -> bool {
        self.scheduled = None;
        let Some(key) = requests.first().map(|req| req.key.clone()) else {
            return false;
        };
        if !self.ensure_started() {
            return false;
        }
        let recheck_gen = if recheck {
            self.next_recheck_gen = self.next_recheck_gen.wrapping_add(1).max(1);
            self.next_recheck_gen
        } else {
            0
        };
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard
            .pending
            .retain(|(p, pending_gen)| p.key == key && (!recheck || *pending_gen != 0));
        let mut pushed = false;
        for req in requests {
            guard
                .pin_queue
                .retain(|queued| queued.key != req.key || queued.seat != req.seat);
            if recheck {
                guard
                    .completed
                    .retain(|(done_key, done_seat, _, _, done_rechecked)| {
                        done_key != &req.key || done_seat != &req.seat || *done_rechecked
                    });
            }
            let in_flight = guard.in_flight_key.as_ref() == Some(&req.key)
                && guard.in_flight_seat == req.seat
                && (!recheck || guard.in_flight_recheck);
            let already_pending = guard.pending.iter().any(|(p, pending_gen)| {
                p.key == req.key && p.seat == req.seat && (!recheck || *pending_gen != 0)
            });
            let already_completed =
                guard
                    .completed
                    .iter()
                    .any(|(done_key, done_seat, _, _, done_rechecked)| {
                        done_key == &req.key
                            && done_seat == &req.seat
                            && (!recheck || *done_rechecked)
                    });
            if !in_flight && !already_pending && !already_completed {
                guard.pending.push_back((req, recheck_gen));
                pushed = true;
            }
        }
        self.last_dispatched = Some(key);
        if pushed {
            cvar.notify_one();
        }
        true
    }

    pub(super) fn cancel_pending_previews(&mut self) {
        self.scheduled = None;
        self.last_dispatched = None;
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.pending.clear();
    }

    pub(super) fn cancel_pending(&mut self) {
        self.scheduled = None;
        self.scheduled_worktrees = None;
        self.last_dispatched = None;
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.pending.clear();
        guard.pending_worktrees.clear();
    }

    pub(super) fn flush_due(&mut self, now: Instant) -> bool {
        let mut flushed = false;
        if self
            .scheduled
            .as_ref()
            .is_some_and(|scheduled| now >= scheduled.due_at)
            && let Some(scheduled) = self.scheduled.take()
        {
            self.dispatch_batch_now(scheduled.requests);
            flushed = true;
        }
        if self
            .scheduled_worktrees
            .as_ref()
            .is_some_and(|scheduled| now >= scheduled.due_at)
            && let Some(scheduled) = self.scheduled_worktrees.take()
        {
            self.dispatch_worktrees_now(scheduled.names);
            flushed = true;
        }
        flushed
    }

    pub(super) fn next_deadline(&self, now: Instant) -> Option<Duration> {
        let mut deadline = self.is_busy().then_some(super::LAUNCH_POLL_INTERVAL);
        for due_at in [
            self.scheduled.as_ref().map(|scheduled| scheduled.due_at),
            self.scheduled_worktrees
                .as_ref()
                .map(|scheduled| scheduled.due_at),
        ]
        .into_iter()
        .flatten()
        {
            let wait = due_at.saturating_duration_since(now);
            deadline = Some(deadline.map_or(wait, |cur| cur.min(wait)));
        }
        deadline
    }

    #[cfg(test)]
    pub(super) fn poll(&mut self, state: &mut PaletteState) -> bool {
        self.poll_checked(state).0
    }

    #[cfg(test)]
    pub(super) fn poll_checked(
        &mut self,
        state: &mut PaletteState,
    ) -> (bool, Option<super::launch::PendingLaunch>) {
        self.poll_checked_at(state, Instant::now())
    }

    pub(super) fn poll_checked_at(
        &mut self,
        state: &mut PaletteState,
        now: Instant,
    ) -> (bool, Option<super::launch::PendingLaunch>) {
        let (completed, completed_worktrees) = {
            let (lock, _) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            (
                std::mem::take(&mut guard.completed),
                std::mem::take(&mut guard.completed_worktrees),
            )
        };
        let mut changed = false;
        let mut launch = None;
        for (name, class) in completed_worktrees {
            if state.apply_worktree_class_at(name, class, now) {
                changed = true;
            }
        }
        for (key, seat, outcome, resolved_at, _) in completed {
            if let Some(scheduled) = self
                .scheduled
                .as_mut()
                .filter(|scheduled| scheduled.key == key)
            {
                scheduled.requests.retain(|req| req.seat != seat);
                if scheduled.requests.is_empty() {
                    self.scheduled = None;
                }
            }
            match state.apply_preview_result_checked(PreviewResult {
                key,
                seat,
                outcome,
                resolved_at,
            }) {
                super::model::PreviewApplyOutcome::Ignored => {}
                super::model::PreviewApplyOutcome::Updated => changed = true,
                super::model::PreviewApplyOutcome::Launch(pending) => {
                    changed = true;
                    launch = Some(pending);
                }
            }
        }
        self.sync_pending_pins(state);
        (changed, launch)
    }

    fn sync_pending_pins(&mut self, state: &PaletteState) {
        let pending: Vec<&PreviewRequest> = state.pending_pin_requests().collect();
        if pending.is_empty() {
            let (lock, _) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(last) = self.last_dispatched.as_ref()
                && guard.pin_queue.iter().any(|queued| &queued.key == last)
            {
                self.last_dispatched = None;
            }
            guard.pin_queue.clear();
            return;
        }
        if !self.ensure_started() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        let mut dropped_last = false;
        guard.pin_queue.retain(|queued| {
            let keep = pending
                .iter()
                .any(|req| req.key == queued.key && req.seat == queued.seat);
            if !keep && self.last_dispatched.as_ref() == Some(&queued.key) {
                dropped_last = true;
            }
            keep
        });
        if dropped_last {
            self.last_dispatched = None;
        }
        let mut pushed = false;
        for req in pending {
            let tracked = (guard.in_flight_key.as_ref() == Some(&req.key)
                && guard.in_flight_seat == req.seat)
                || guard
                    .pending
                    .iter()
                    .any(|(queued, _)| queued.key == req.key && queued.seat == req.seat)
                || guard
                    .pin_queue
                    .iter()
                    .any(|queued| queued.key == req.key && queued.seat == req.seat)
                || guard
                    .completed
                    .iter()
                    .any(|(done_key, done_seat, _, _, _)| {
                        done_key == &req.key && done_seat == &req.seat
                    });
            if !tracked {
                if self
                    .scheduled
                    .as_ref()
                    .is_some_and(|scheduled| scheduled.key == req.key)
                {
                    self.scheduled = None;
                    self.last_dispatched = Some(req.key.clone());
                }
                guard.pin_queue.push_back(req.clone());
                pushed = true;
            }
        }
        if pushed {
            cvar.notify_one();
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.in_flight_key.is_some()
            || guard.in_flight_worktree.is_some()
            || !guard.pending.is_empty()
            || !guard.pin_queue.is_empty()
            || !guard.pending_worktrees.is_empty()
            || !guard.completed.is_empty()
            || !guard.completed_worktrees.is_empty()
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            guard.shutdown = true;
            guard.pending.clear();
            guard.pin_queue.clear();
            guard.pending_worktrees.clear();
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DraftBlock {
    Pending { hint: String },
    Error { notice: String, hint: &'static str },
}

impl DraftBlock {
    pub(super) fn hint(&self) -> &str {
        match self {
            Self::Pending { hint } => hint,
            Self::Error { hint, .. } => hint,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FormTone {
    Body,
    Muted,
    Faint,
    Accent,
    Warn,
    Alarm,
    Brand(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormSegment {
    pub(super) text: String,
    pub(super) tone: FormTone,
}

impl FormSegment {
    fn body(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Body,
        }
    }

    fn muted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Muted,
        }
    }

    fn faint(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Faint,
        }
    }

    fn accent(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Accent,
        }
    }

    fn warn(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Warn,
        }
    }

    fn alarm(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Alarm,
        }
    }

    fn brand(text: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Brand(kind.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DisplayRow {
    Seats,
    MoreSeats,
    Account,
    Also,
    Continuation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormRow {
    pub(super) field: Option<FormField>,
    pub(super) display: Option<DisplayRow>,
    pub(super) segments: Vec<FormSegment>,
    pub(super) mark: Option<String>,
    pub(super) mark_faint: bool,
}

impl FormRow {
    pub(super) const fn label(&self) -> &'static str {
        match (self.field, self.display) {
            (Some(field), _) => field.label(),
            (None, Some(DisplayRow::Seats)) => "seats",
            (None, Some(DisplayRow::Account)) => "account",
            (None, Some(DisplayRow::Also)) => "also",
            (None, Some(DisplayRow::MoreSeats | DisplayRow::Continuation) | None) => "",
        }
    }
}

impl NewDraftView {
    pub(super) fn preview_refused_detail(&self) -> Option<&str> {
        if self.preview_state != PreviewViewState::Refused {
            return None;
        }
        match self.block.as_ref()? {
            DraftBlock::Error { notice, .. } => {
                let trimmed = notice.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            DraftBlock::Pending { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NewFormView {
    pub(super) rows: Vec<FormRow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LaunchingVerb {
    Launch,
    Resume,
    Continue,
    Reopen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchingSummary {
    pub(super) profile: String,
    pub(super) model: Option<String>,
    pub(super) place: String,
    pub(super) short_place: String,
    pub(super) verb: LaunchingVerb,
    pub(super) splits_pane: bool,
}

impl LaunchingSummary {
    pub(super) fn from_draft(draft: &LaunchDraft, project_root: &Path) -> Self {
        let slots = draft.slots();
        let root_name = root_checkout_name(project_root);
        let model = slots
            .model
            .map(str::to_owned)
            .or_else(|| slots.tier.map(|tier| format!("tier {tier}")));
        let (place, short_place) = match slots.place {
            None => (root_name.clone(), root_name),
            Some(DraftPlace::Worktree { name, from_trunk }) => {
                worktree_launch_place_labels(name, from_trunk)
            }
            Some(DraftPlace::Cwd(path))
                if same_path(&resolve_cwd_path(path, project_root), project_root) =>
            {
                (root_name.clone(), root_name)
            }
            Some(DraftPlace::Cwd(path)) => cwd_launch_place_labels(path),
        };
        Self {
            profile: slots.spec.to_owned(),
            model,
            place,
            short_place,
            verb: LaunchingVerb::Launch,
            splits_pane: slots.placement == Some(Placement::NewPane),
        }
    }

    pub(super) fn from_team_draft(draft: &TeamDraft, project_root: &Path) -> Self {
        let slots = draft.slots();
        let root_name = root_checkout_name(project_root);
        let (place, short_place) = match slots.place.or(slots.lane) {
            None => match extra_flag_value(slots.extras, "--channel") {
                Some(channel) => {
                    let stripped = channel.strip_prefix('#').unwrap_or(channel);
                    let label = format!("#{stripped}");
                    (label.clone(), label)
                }
                None => (root_name.clone(), root_name),
            },
            Some("") => worktree_launch_place_labels("", true),
            Some(name) => worktree_launch_place_labels(name, false),
        };
        Self {
            profile: slots.team.to_owned(),
            model: None,
            place,
            short_place,
            verb: LaunchingVerb::Launch,
            splits_pane: false,
        }
    }

    pub(super) fn for_resume(target: String, place: String) -> Self {
        Self {
            profile: target,
            model: None,
            short_place: place.clone(),
            place,
            verb: LaunchingVerb::Resume,
            splits_pane: false,
        }
    }

    pub(super) fn for_continue(team: String, lane: String) -> Self {
        let target = format!("{team}#{lane}");
        Self {
            profile: target,
            model: None,
            short_place: lane.clone(),
            place: lane,
            verb: LaunchingVerb::Continue,
            splits_pane: false,
        }
    }

    pub(super) fn for_reopen(handle: String) -> Self {
        Self {
            profile: handle,
            model: None,
            short_place: String::new(),
            place: String::new(),
            verb: LaunchingVerb::Reopen,
            splits_pane: false,
        }
    }

    pub(super) fn footer_text(&self, short: bool) -> String {
        let place = if short {
            self.short_place.as_str()
        } else {
            self.place.as_str()
        };
        match self.verb {
            LaunchingVerb::Resume => {
                if place.is_empty() {
                    format!("resuming {}…", self.profile)
                } else {
                    format!("resuming {} in {place}…", self.profile)
                }
            }
            LaunchingVerb::Continue => format!("continuing {}…", self.profile),
            LaunchingVerb::Reopen => format!("reopening {}…", self.profile),
            LaunchingVerb::Launch => match &self.model {
                Some(model) => format!("launching {} on {model} in {place}…", self.profile),
                None => format!("launching {} in {place}…", self.profile),
            },
        }
    }
}

fn worktree_launch_place_labels(name: &str, is_new: bool) -> (String, String) {
    if name.is_empty() {
        ("new worktree".to_owned(), "new worktree".to_owned())
    } else if is_new {
        (format!("new worktree {name}"), name.to_owned())
    } else {
        (name.to_owned(), name.to_owned())
    }
}

fn cwd_launch_place_labels(path: &Path) -> (String, String) {
    let full = path.display().to_string();
    let short = short_cwd_label(path, &full);
    (full, short)
}

fn short_cwd_label(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct QuerySlots {
    pub(super) tier: Option<ModelTier>,
    pub(super) effort: Option<String>,
    pub(super) fast: Option<bool>,
    pub(super) place_is_cwd: bool,
    pub(super) overrides_model: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DefaultPlace {
    Opener,
    Root,
    Channel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftSummary {
    pub(super) is_team: bool,
    pub(super) effective_model_label: String,
    pub(super) described_model: Option<ModelEntry>,
    pub(super) effective_provider: String,
    pub(super) effective_brand_key: Option<String>,
    pub(super) harness: Option<String>,
    pub(super) effort_status: EffortAuthority,
    pub(super) effort: Option<String>,
    pub(super) effective_effort: Option<String>,
    pub(super) baseline_effort: Option<String>,
    pub(super) supports_fast: bool,
    pub(super) fast: Option<bool>,
    pub(super) mode: Option<PermissionMode>,
    pub(super) place: Option<OwnedPlace>,
    pub(super) default_place: DefaultPlace,
    pub(super) has_channel_extra: bool,
    pub(super) placement: Option<Placement>,
    pub(super) bg: bool,
    pub(super) name: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) has_explicit_tier: bool,
    pub(super) query_slots: QuerySlots,
}

impl DraftSummary {
    pub(super) fn title_provider(&self) -> Option<(&str, Option<&str>)> {
        (!self.effective_provider.is_empty()).then_some((
            self.effective_provider.as_str(),
            self.effective_brand_key.as_deref(),
        ))
    }
}

pub(super) struct NewDraftView {
    pub(super) form: NewFormView,
    pub(super) strip: String,
    pub(super) strip_warning: Option<StripWarning>,
    pub(super) warnings: PreviewWarningsView,
    pub(super) preview_state: PreviewViewState,
    pub(super) preview_key: Option<PreviewKey>,
    pub(super) expected_preview_seats: usize,
    pub(super) footer: FooterCommand,
    pub(super) action: Option<Action>,
    pub(super) pin_key: Option<CombinationKey>,
    pub(super) block: Option<DraftBlock>,
    pub(super) warning: Option<String>,
    pub(super) preview_error_detail: Option<String>,
    pub(super) preview_needed: Vec<PreviewRequest>,
    pub(super) preview_requests: Vec<PreviewRequest>,
    pub(super) launch_summary: LaunchingSummary,
    pub(super) summary: DraftSummary,
}

#[derive(Default)]
struct ResolvedFields {
    model: Option<String>,
    tier: Option<ModelTier>,
    harness: Option<String>,
    effort: Option<String>,
    fast: Option<bool>,
    mode: Option<PermissionMode>,
    place: Option<OwnedPlace>,
    placement: Option<Placement>,
    bg: bool,
    existing: bool,
    name: Option<String>,
    prompt: Option<String>,
    extras: Vec<String>,
    passthrough: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OwnedPlace {
    Worktree { name: String, from_trunk: bool },
    Cwd(PathBuf),
}

impl ResolvedFields {
    fn from_row(key: Option<&CombinationKey>) -> Self {
        let Some(key) = key else {
            return Self::default();
        };
        Self {
            model: key.model().map(str::to_owned),
            tier: key.tier(),
            harness: key.harness().map(str::to_owned),
            effort: key.effort().map(str::to_owned),
            fast: key.fast(),
            mode: key.mode(),
            ..Self::default()
        }
    }

    fn from_draft(draft: &LaunchDraft, argv: &[String]) -> Self {
        let slots = draft.slots();
        let passthrough = argv
            .iter()
            .position(|arg| arg == "--")
            .map(|idx| argv[idx + 1..].to_vec())
            .unwrap_or_default();
        Self {
            model: slots.model.map(str::to_owned),
            tier: slots.tier,
            harness: slots.harness.map(|rt| rt.name().to_owned()),
            effort: slots.effort.map(str::to_owned),
            fast: slots.fast,
            mode: slots.mode,
            place: slots.place.map(|place| match place {
                DraftPlace::Worktree { name, from_trunk } => OwnedPlace::Worktree {
                    name: name.to_owned(),
                    from_trunk,
                },
                DraftPlace::Cwd(path) => OwnedPlace::Cwd(path.to_path_buf()),
            }),
            placement: slots.placement,
            bg: slots.bg,
            existing: slots.existing,
            name: slots.name.map(str::to_owned),
            prompt: slots.prompt.map(str::to_owned),
            extras: slots.extras.to_vec(),
            passthrough,
        }
    }

    fn combination_key(&self, profile: &str) -> Option<CombinationKey> {
        CombinationKey::new(CombinationFields {
            profile: profile.to_owned(),
            model: self.model.clone(),
            tier: self.tier,
            harness: self.harness.clone(),
            effort: self.effort.clone(),
            fast: self.fast,
            mode: self.mode,
        })
        .ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LiveTeamLane {
    pub(super) name: String,
    pub(super) branch: String,
    pub(super) seats: Vec<SeatStatus>,
}

impl LiveTeamLane {
    pub(super) fn total_seats(&self) -> usize {
        self.seats.len()
    }

    pub(super) fn live_seats(&self) -> usize {
        self.seats.iter().filter(|seat| seat.live).count()
    }

    pub(super) fn missing_seats(&self) -> usize {
        self.total_seats().saturating_sub(self.live_seats())
    }

    pub(super) fn is_partly_live(&self) -> bool {
        self.live_seats() > 0 && self.missing_seats() > 0
    }

    pub(super) fn seat_is_live(&self, idx: usize) -> bool {
        self.seats.get(idx).is_some_and(|seat| seat.live)
    }

    pub(super) fn starts_label(&self) -> Option<String> {
        if !self.is_partly_live() {
            return None;
        }
        let missing: Vec<&SeatStatus> = self.seats.iter().filter(|seat| !seat.live).collect();
        Some(match missing.as_slice() {
            [only] if only.is_role => format!("starts {}", only.name),
            [_] => "starts 1 seat".to_owned(),
            many => format!("starts {} seats", many.len()),
        })
    }

    pub(super) fn count_label(&self) -> String {
        let total = self.total_seats();
        let live = self.live_seats();
        if total > 0 && live < total {
            format!("{live} of {total} live")
        } else {
            "live".to_owned()
        }
    }

    pub(super) fn picker_note(
        &self,
        leader_role: Option<&str>,
        prompt: Option<&str>,
        bg: bool,
    ) -> String {
        let count = self.count_label();
        let has_prompt = prompt.is_some_and(|text| !text.trim().is_empty());
        if let Some(starts) = self.starts_label() {
            return if has_prompt {
                let missing: Vec<&SeatStatus> =
                    self.seats.iter().filter(|seat| !seat.live).collect();
                match leader_role {
                    Some(leader)
                        if matches!(
                            missing.as_slice(),
                            [only] if only.is_role && only.name == leader
                        ) =>
                    {
                        format!("starts {leader} with the prompt")
                    }
                    Some(leader) => format!("{starts} · prompt to {leader}"),
                    None => format!("{count} · {starts}"),
                }
            } else {
                format!("{count} · {starts}")
            };
        }
        if has_prompt {
            match leader_role {
                Some(leader) if self.missing_seats() == 0 => {
                    format!("{count} · prompt to {leader}")
                }
                Some(leader) => format!("{count} · {leader} is closed"),
                None => count,
            }
        } else if bg || self.missing_seats() > 0 {
            count
        } else {
            format!("{count} · focuses it")
        }
    }

    pub(super) fn branch_note(&self, branch: &str) -> (String, usize) {
        let prefix = format!("{} · branch ", self.count_label());
        let shift = prefix.chars().count();
        (format!("{prefix}{branch}"), shift)
    }

    pub(super) fn form_note(&self) -> String {
        self.count_label()
    }

    pub(super) fn strip_label(&self, display_name: &str) -> String {
        format!("{display_name}, {}", self.count_label())
    }
}

pub(super) fn find_live_team_lane<'a>(
    live_lanes: &'a [LiveTeamLane],
    worktree: Option<&str>,
) -> Option<&'a LiveTeamLane> {
    let name = worktree.filter(|name| !name.is_empty())?;
    let canonical = rimz::worktree::parse_requested_name(name)
        .ok()
        .map(|req| req.name);
    live_lanes
        .iter()
        .find(|lane| lane.name == name || canonical.as_deref() == Some(lane.name.as_str()))
}

pub(super) fn collect_live_team_lanes(cards: &[Candidate], team: &Team) -> Vec<LiveTeamLane> {
    struct LaneAcc {
        name: String,
        branch: String,
        cohort: CardCohort,
        card_count: usize,
        max_live_count: usize,
    }

    let mut accs: Vec<LaneAcc> = Vec::new();
    for card in cards {
        if card.pane.is_none() || matches!(card.place, CardPlace::RoomCheckout { .. }) {
            continue;
        }
        let Some(cohort) = &card.cohort else {
            continue;
        };
        if cohort.team != team.name || cohort.live_count == 0 {
            continue;
        }
        let Some(lane) = cohort.lane.as_deref() else {
            continue;
        };
        let idx = if let Some(pos) = accs.iter().position(|acc| acc.name == lane) {
            pos
        } else {
            accs.push(LaneAcc {
                name: lane.to_owned(),
                branch: card.branch.clone(),
                cohort: CardCohort {
                    team: team.name.clone(),
                    lane: Some(lane.to_owned()),
                    live_roles: Vec::new(),
                    live_ordinals: Vec::new(),
                    live_count: 0,
                },
                card_count: 0,
                max_live_count: 0,
            });
            accs.len() - 1
        };
        let acc = &mut accs[idx];
        acc.card_count += 1;
        acc.max_live_count = acc.max_live_count.max(cohort.live_count);
        for role in &cohort.live_roles {
            if !acc
                .cohort
                .live_roles
                .iter()
                .any(|existing| existing == role)
            {
                acc.cohort.live_roles.push(role.clone());
            }
        }
        for &ord in &cohort.live_ordinals {
            if !acc.cohort.live_ordinals.contains(&ord) {
                acc.cohort.live_ordinals.push(ord);
            }
        }
    }

    let seats: Vec<_> = team
        .seats
        .iter()
        .map(|seat| (seat.role.as_str(), seat.matcher))
        .collect();
    accs.into_iter()
        .map(|mut acc| {
            acc.cohort.live_count = acc.max_live_count.max(acc.card_count);
            LiveTeamLane {
                name: acc.name,
                branch: acc.branch,
                seats: acc.cohort.seat_statuses(&seats),
            }
        })
        .collect()
}

pub(super) struct ResolveInput<'a> {
    pub(super) setup: &'a LaunchSetup,
    pub(super) selected: &'a SelectedNewRow<'a>,
    pub(super) opener_place: &'a PlaceOption,
    pub(super) omit_opener_place: bool,
    pub(super) opener_split: Option<&'a str>,
    pub(super) filter: &'a str,
    pub(super) rest: &'a str,
    pub(super) live_team_lanes: &'a [LiveTeamLane],
    pub(super) preview: &'a PreviewState,
    pub(super) worktree_classes: &'a HashMap<String, CachedWorktreeClass>,
    pub(super) parser: Option<&'a DraftParser>,
    pub(super) active_field: Option<FormField>,
}

#[derive(Default)]
struct TeamResolvedFields {
    lane: Option<String>,
    place: Option<String>,
    bg: bool,
    existing: bool,
    prompt: Option<String>,
    extras: Vec<String>,
}

impl TeamResolvedFields {
    fn from_slots(slots: TeamDraftSlots<'_>) -> Self {
        Self {
            lane: slots.lane.map(str::to_owned),
            place: slots.place.map(str::to_owned),
            bg: slots.bg,
            existing: slots.existing,
            prompt: slots.prompt.map(str::to_owned),
            extras: slots.extras.to_vec(),
        }
    }

    fn effective_worktree(&self) -> Option<&str> {
        self.place.as_deref().or(self.lane.as_deref())
    }
}

fn team_target_token(filter: &str, team_name: &str) -> String {
    match filter.split_once('#') {
        Some((base, lane)) if !base.is_empty() => format!("{team_name}#{lane}"),
        _ => team_name.to_owned(),
    }
}

fn team_argv_without_prompt(draft: &TeamDraft) -> Vec<String> {
    if draft.slots().prompt.is_none() {
        return draft.argv();
    }
    let without = set_team_flag(&draft.command_line(), TeamSlot::Prompt, None);
    match TeamDraft::parse(&without) {
        TeamDraftParse::Ready(clean) => clean.argv(),
        TeamDraftParse::Pending(_) | TeamDraftParse::Error(_) => draft.argv(),
    }
}

enum TeamAccountDisplay<'a> {
    Placeholder,
    ResolvingSlow,
    CouldNotResolve,
    Resolved(&'a HashMap<&'a str, &'a ResolutionPreview>),
}

fn resolve_team_draft(input: &ResolveInput<'_>, team: &Team) -> NewDraftView {
    let target_token = team_target_token(input.filter, &team.name);
    let rest_lex = lex_spanned(input.rest);
    let rest_trimmed = match (rest_lex.words.first(), rest_lex.words.last()) {
        (Some(first), Some(last)) => &input.rest[first.start..last.end],
        _ => "",
    };

    let parse_input = if rest_trimmed.is_empty() {
        quote_word(&target_token)
    } else {
        format!("{} {rest_trimmed}", quote_word(&target_token))
    };

    match TeamDraft::parse(&parse_input) {
        TeamDraftParse::Pending(pending) => build_blocked_team_view(
            input,
            team,
            &target_token,
            rest_trimmed,
            pending_block(pending),
        ),
        TeamDraftParse::Error(message) => build_blocked_team_view(
            input,
            team,
            &target_token,
            rest_trimmed,
            DraftBlock::Error {
                notice: message,
                hint: "fix the flag",
            },
        ),
        TeamDraftParse::Ready(draft) => {
            let fields = TeamResolvedFields::from_slots(draft.slots());
            let action = Action {
                args: draft.argv(),
                effect: Effect::Launch,
            };
            let footer = FooterCommand::from_action(&action, true);
            build_team_ready_view(input, team, &draft, &fields, action, footer)
        }
    }
}

fn build_team_ready_view(
    input: &ResolveInput<'_>,
    team: &Team,
    draft: &TeamDraft,
    fields: &TeamResolvedFields,
    action: Action,
    mut footer: FooterCommand,
) -> NewDraftView {
    let block = validate_team_blocking(input, fields);
    let active_live_lane = find_live_team_lane(input.live_team_lanes, fields.effective_worktree());
    let previewable_roles: Vec<&str> = team
        .seats
        .iter()
        .enumerate()
        .filter(|(idx, seat)| {
            seat.is_role() && !active_live_lane.is_some_and(|lane| lane.seat_is_live(*idx))
        })
        .map(|(_, seat)| seat.role.as_str())
        .collect();
    if previewable_roles.is_empty() {
        let projected = project_team_form_and_strip(
            input,
            team,
            fields,
            active_live_lane,
            None,
            TeamAccountDisplay::Placeholder,
            None,
        );
        if let Some(block) = block {
            footer.enabled = false;
            return NewDraftView {
                form: projected.form,
                strip: projected.strip,
                strip_warning: None,
                warnings: PreviewWarningsView::default(),
                preview_state: PreviewViewState::DraftNotReady,
                preview_key: None,
                expected_preview_seats: 0,
                footer,
                action: None,
                pin_key: None,
                block: Some(block),
                warning: None,
                preview_error_detail: None,
                preview_needed: Vec::new(),
                preview_requests: Vec::new(),
                launch_summary: projected.launch_summary,
                summary: projected.summary,
            };
        }
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning: None,
            warnings: PreviewWarningsView::default(),
            preview_state: PreviewViewState::Unresolved,
            preview_key: None,
            expected_preview_seats: 0,
            footer,
            action: Some(action),
            pin_key: None,
            block: None,
            warning: None,
            preview_error_detail: None,
            preview_needed: Vec::new(),
            preview_requests: Vec::new(),
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let key = PreviewKey {
        row_id: input.selected.row_id(),
        argv: team_argv_without_prompt(draft),
        seats: previewable_roles
            .iter()
            .map(|&role| role.to_owned())
            .collect(),
    };
    let expected_seats = previewable_roles.len();
    let matched_seats: HashMap<&str, &PreviewResult> =
        if input.preview.active_key.as_ref() == Some(&key) {
            previewable_roles
                .iter()
                .filter_map(|&role| {
                    input
                        .preview
                        .seat_results
                        .get(role)
                        .filter(|res| res.key == key)
                        .map(|res| (role, res))
                })
                .collect()
        } else {
            HashMap::new()
        };
    let all_arrived = matched_seats.len() == expected_seats;

    let resolved_seats: HashMap<&str, &ResolutionPreview> = matched_seats
        .iter()
        .filter_map(|(&role, res)| match &res.outcome {
            PreviewOutcome::Resolved(preview) => Some((role, preview.as_ref())),
            PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
        })
        .collect();

    if let Some(block) = block {
        let (seat_map, acct_disp, warnings, preview_place) =
            if all_arrived && resolved_seats.len() == expected_seats {
                let place = previewable_roles
                    .iter()
                    .find_map(|role| resolved_seats.get(role).and_then(|p| p.place));
                let (warnings, _) = build_team_preview_warnings(
                    &previewable_roles,
                    &resolved_seats,
                    input.setup.now(),
                    false,
                );
                (
                    Some(&resolved_seats),
                    TeamAccountDisplay::Resolved(&resolved_seats),
                    warnings,
                    place,
                )
            } else {
                (
                    None,
                    TeamAccountDisplay::Placeholder,
                    PreviewWarningsView::default(),
                    None,
                )
            };
        let projected = project_team_form_and_strip(
            input,
            team,
            fields,
            active_live_lane,
            seat_map,
            acct_disp,
            preview_place,
        );
        footer.enabled = false;
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning: None,
            warnings,
            preview_state: PreviewViewState::DraftNotReady,
            preview_key: None,
            expected_preview_seats: 0,
            footer,
            action: None,
            pin_key: None,
            block: Some(block),
            warning: None,
            preview_error_detail: None,
            preview_needed: Vec::new(),
            preview_requests: Vec::new(),
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let query = command_line(&key.argv);
    let requests: Vec<PreviewRequest> = previewable_roles
        .iter()
        .map(|&role| PreviewRequest {
            key: key.clone(),
            query: query.clone(),
            seat: Some(role.to_owned()),
        })
        .collect();

    if let Some(reason) = previewable_roles.iter().find_map(|role| {
        matched_seats.get(role).and_then(|res| match &res.outcome {
            PreviewOutcome::Refused(msg) => Some(msg.as_str()),
            PreviewOutcome::Resolved(_) | PreviewOutcome::Failed { .. } => None,
        })
    }) {
        let projected = project_team_form_and_strip(
            input,
            team,
            fields,
            active_live_lane,
            None,
            TeamAccountDisplay::Placeholder,
            None,
        );
        footer.enabled = false;
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning: None,
            warnings: PreviewWarningsView::default(),
            preview_state: PreviewViewState::Refused,
            preview_key: Some(key),
            expected_preview_seats: expected_seats,
            footer,
            action: None,
            pin_key: None,
            block: Some(DraftBlock::Error {
                notice: reason.to_owned(),
                hint: "fix the flag",
            }),
            warning: None,
            preview_error_detail: None,
            preview_needed: Vec::new(),
            preview_requests: Vec::new(),
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let preview_needed: Vec<PreviewRequest> = requests
        .iter()
        .filter(|req| {
            req.seat
                .as_deref()
                .is_none_or(|role| !matched_seats.contains_key(role))
        })
        .cloned()
        .collect();

    if let Some((reason, detail)) = previewable_roles.iter().find_map(|role| {
        matched_seats.get(role).and_then(|res| match &res.outcome {
            PreviewOutcome::Failed { reason, detail } => Some((reason.as_str(), detail.as_deref())),
            PreviewOutcome::Resolved(_) | PreviewOutcome::Refused(_) => None,
        })
    }) {
        let projected = project_team_form_and_strip(
            input,
            team,
            fields,
            active_live_lane,
            (!resolved_seats.is_empty()).then_some(&resolved_seats),
            TeamAccountDisplay::CouldNotResolve,
            None,
        );
        let preview_error_detail = detail
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning: None,
            warnings: PreviewWarningsView::default(),
            preview_state: PreviewViewState::Error,
            preview_key: Some(key),
            expected_preview_seats: expected_seats,
            footer,
            action: Some(action),
            pin_key: None,
            block: None,
            warning: Some(format!("preview failed: {reason}{PREVIEW_FAILED_TAIL}")),
            preview_error_detail,
            preview_needed,
            preview_requests: requests,
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    if all_arrived {
        let preview_place = previewable_roles
            .iter()
            .find_map(|role| resolved_seats.get(role).and_then(|p| p.place));
        let projected = project_team_form_and_strip(
            input,
            team,
            fields,
            active_live_lane,
            Some(&resolved_seats),
            TeamAccountDisplay::Resolved(&resolved_seats),
            preview_place,
        );
        let (warnings, strip_warning) = build_team_preview_warnings(
            &previewable_roles,
            &resolved_seats,
            input.setup.now(),
            false,
        );
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning,
            warnings,
            preview_state: PreviewViewState::Fresh,
            preview_key: Some(key),
            expected_preview_seats: expected_seats,
            footer,
            action: Some(action),
            pin_key: None,
            block: None,
            warning: None,
            preview_error_detail: None,
            preview_needed: Vec::new(),
            preview_requests: requests,
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let previous_map: Option<HashMap<&str, &ResolutionPreview>> = input
        .preview
        .last_seat_resolved
        .as_ref()
        .filter(|(row_id, _)| row_id == &key.row_id)
        .map(|(_, map)| {
            map.iter()
                .filter_map(|(role, res)| match &res.outcome {
                    PreviewOutcome::Resolved(preview) => Some((role.as_str(), preview.as_ref())),
                    PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
                })
                .collect()
        });
    let resolving_slow =
        input.preview.active_key.as_ref() == Some(&key) && input.preview.resolving_slow;
    let resolving = input.preview.last_seat_resolved.is_some()
        || input.preview.last_resolved.is_some()
        || resolving_slow;

    if resolving {
        let preview_place = previous_map.as_ref().and_then(|map| {
            previewable_roles
                .iter()
                .find_map(|role| map.get(role).and_then(|p| p.place))
        });
        let acct_disp = if resolving_slow {
            TeamAccountDisplay::ResolvingSlow
        } else if let Some(prev) = previous_map.as_ref() {
            TeamAccountDisplay::Resolved(prev)
        } else {
            TeamAccountDisplay::Placeholder
        };
        let mut projected = project_team_form_and_strip(
            input,
            team,
            fields,
            active_live_lane,
            previous_map.as_ref(),
            acct_disp,
            preview_place,
        );
        for row in &mut projected.form.rows {
            for seg in &mut row.segments {
                seg.tone = FormTone::Faint;
            }
            row.mark_faint = true;
        }
        let (warnings, strip_warning) = match previous_map.as_ref() {
            Some(prev) => {
                build_team_preview_warnings(&previewable_roles, prev, input.setup.now(), true)
            }
            None => (PreviewWarningsView::default(), None),
        };
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning,
            warnings,
            preview_state: PreviewViewState::Resolving,
            preview_key: Some(key),
            expected_preview_seats: expected_seats,
            footer,
            action: Some(action),
            pin_key: None,
            block: None,
            warning: None,
            preview_error_detail: None,
            preview_needed,
            preview_requests: requests,
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let projected = project_team_form_and_strip(
        input,
        team,
        fields,
        active_live_lane,
        None,
        TeamAccountDisplay::Placeholder,
        None,
    );
    NewDraftView {
        form: projected.form,
        strip: projected.strip,
        strip_warning: None,
        warnings: PreviewWarningsView::default(),
        preview_state: PreviewViewState::Unresolved,
        preview_key: Some(key),
        expected_preview_seats: expected_seats,
        footer,
        action: Some(action),
        pin_key: None,
        block: None,
        warning: None,
        preview_error_detail: None,
        preview_needed,
        preview_requests: requests,
        launch_summary: projected.launch_summary,
        summary: projected.summary,
    }
}

fn recover_blocked_team_fields(target_token: &str, rest_trimmed: &str) -> TeamResolvedFields {
    let lexed = lex_spanned(rest_trimmed);
    let words = &lexed.words;
    let mut attempts = 0usize;
    for cut in (1..words.len()).rev() {
        let boundary = &words[cut];
        if cut + 1 != words.len() && !boundary.word.starts_with('-') {
            continue;
        }
        if attempts >= 4 {
            break;
        }
        attempts += 1;
        let prefix = &rest_trimmed[..words[cut - 1].end];
        let parse_input = format!("{} {prefix}", quote_word(target_token));
        if let TeamDraftParse::Ready(draft) = TeamDraft::parse(&parse_input) {
            return TeamResolvedFields::from_slots(draft.slots());
        }
    }
    if let TeamDraftParse::Ready(draft) = TeamDraft::parse(&quote_word(target_token)) {
        return TeamResolvedFields::from_slots(draft.slots());
    }
    TeamResolvedFields::default()
}

fn build_blocked_team_view(
    input: &ResolveInput<'_>,
    team: &Team,
    target_token: &str,
    rest_trimmed: &str,
    block: DraftBlock,
) -> NewDraftView {
    let fields = recover_blocked_team_fields(target_token, rest_trimmed);
    let active_live_lane = find_live_team_lane(input.live_team_lanes, fields.effective_worktree());
    let mut projected = project_team_form_and_strip(
        input,
        team,
        &fields,
        active_live_lane,
        None,
        TeamAccountDisplay::Placeholder,
        None,
    );
    dim_draft_not_ready(&mut projected.form);
    let cmd_tail = if rest_trimmed.is_empty() {
        quote_word(target_token)
    } else {
        format!("{} {rest_trimmed}", quote_word(target_token))
    };
    NewDraftView {
        form: projected.form,
        strip: projected.strip,
        strip_warning: None,
        warnings: PreviewWarningsView::default(),
        preview_state: PreviewViewState::DraftNotReady,
        preview_key: None,
        expected_preview_seats: 0,
        footer: FooterCommand {
            text: format!("$ rimz teams launch {cmd_tail}"),
            prompt: None,
            muted_suffix: None,
            enabled: false,
        },
        action: None,
        pin_key: None,
        block: Some(block),
        warning: None,
        preview_error_detail: None,
        preview_needed: Vec::new(),
        preview_requests: Vec::new(),
        launch_summary: projected.launch_summary,
        summary: projected.summary,
    }
}

fn validate_team_blocking(
    input: &ResolveInput<'_>,
    fields: &TeamResolvedFields,
) -> Option<DraftBlock> {
    if let Some(name) = fields.effective_worktree()
        && !name.is_empty()
    {
        match rimz::worktree::parse_requested_name(name) {
            Err(err) => {
                return Some(DraftBlock::Error {
                    notice: err.to_string(),
                    hint: "fix the name",
                });
            }
            Ok(req) => {
                let is_existing = input.setup.tree_for(name).is_some()
                    || input
                        .live_team_lanes
                        .iter()
                        .any(|lane| lane.name == name || lane.name == req.name);
                if !is_existing && let Err(err) = rimz::worktree::admit_fresh_name(&req.name) {
                    return Some(DraftBlock::Error {
                        notice: err.to_string(),
                        hint: "fix the name",
                    });
                }
            }
        }
    }
    if let Some(prompt) = fields.prompt.as_deref()
        && prompt.len() > TEXT_PROMPT_LIMIT
    {
        return Some(DraftBlock::Error {
            notice: format!(
                "the prompt is {} KB; the limit is {} KB",
                prompt.len().div_ceil(1024),
                TEXT_PROMPT_LIMIT / 1024
            ),
            hint: "shorten the prompt",
        });
    }
    None
}

fn project_team_seat_rows(
    team: &Team,
    catalog: &ModelCatalog,
    active_live_lane: Option<&LiveTeamLane>,
    resolved_seats: Option<&HashMap<&str, &ResolutionPreview>>,
) -> Vec<FormRow> {
    if team.seats.is_empty() {
        return vec![FormRow {
            field: None,
            display: Some(DisplayRow::Seats),
            segments: vec![FormSegment::muted("none")],
            mark: None,
            mark_faint: false,
        }];
    }
    let role_col_w = team
        .seats
        .iter()
        .map(|seat| UnicodeWidthStr::width(seat.role.as_str()) + if seat.is_leader { 2 } else { 0 })
        .max()
        .unwrap_or(0);
    let partly_live = active_live_lane.is_some_and(LiveTeamLane::is_partly_live);
    team.seats
        .iter()
        .enumerate()
        .map(|(idx, seat)| {
            let self_w =
                UnicodeWidthStr::width(seat.role.as_str()) + if seat.is_leader { 2 } else { 0 };
            let pad = " ".repeat(role_col_w.saturating_sub(self_w) + 2);
            let mut segments = vec![FormSegment::body(&seat.role)];
            if seat.is_leader {
                segments.push(FormSegment::body(" "));
                segments.push(FormSegment::accent("★"));
            }
            segments.push(FormSegment::body(pad));
            let mark = if active_live_lane.is_some_and(|lane| lane.seat_is_live(idx)) {
                segments.push(FormSegment::muted("live"));
                None
            } else {
                if seat.is_role()
                    && let Some(preview) =
                        resolved_seats.and_then(|map| map.get(seat.role.as_str()).copied())
                {
                    let model_label = preview
                        .model
                        .as_deref()
                        .map(|m| fold_model_name(catalog, m).to_owned())
                        .unwrap_or_default();
                    let effort = preview.effort.as_deref().filter(|e| !e.is_empty());
                    if !model_label.is_empty() {
                        segments.push(FormSegment::body(model_label));
                        if let Some(eff) = effort {
                            segments.push(FormSegment::muted(" · "));
                            segments.push(FormSegment::body(eff));
                        }
                    } else if let Some(eff) = effort {
                        segments.push(FormSegment::muted("default"));
                        segments.push(FormSegment::muted(" · "));
                        segments.push(FormSegment::body(eff));
                    } else {
                        segments.push(FormSegment::muted("provider default"));
                    }
                    let has_seat_warn = preview.effort_asked.is_some()
                        || preview
                            .mode
                            .as_ref()
                            .is_some_and(|m| m.effective != m.requested)
                        || preview.warnings.iter().any(|w| {
                            matches!(
                                w.row(),
                                Some(
                                    WarningRow::Model
                                        | WarningRow::Effort
                                        | WarningRow::Mode
                                        | WarningRow::Fast
                                )
                            )
                        });
                    if has_seat_warn {
                        segments.push(FormSegment::warn(" ⚠"));
                    }
                } else {
                    let model_label = if !seat.model.is_empty() {
                        fold_model_name(catalog, &seat.model).to_owned()
                    } else if let Some(tier) = seat.tier {
                        format!("tier {tier}")
                    } else {
                        String::new()
                    };
                    if !model_label.is_empty() {
                        segments.push(FormSegment::body(model_label));
                        if !seat.effort.is_empty() {
                            segments.push(FormSegment::muted(" · "));
                            segments.push(FormSegment::body(&seat.effort));
                        }
                    } else if !seat.kind.is_empty() {
                        segments.push(FormSegment::muted(&seat.kind));
                    } else {
                        segments.push(FormSegment::muted("provider default"));
                    }
                }
                partly_live.then(|| "starts".to_owned())
            };
            FormRow {
                field: None,
                display: Some(if idx == 0 {
                    DisplayRow::Seats
                } else {
                    DisplayRow::MoreSeats
                }),
                segments,
                mark,
                mark_faint: false,
            }
        })
        .collect()
}

fn project_team_account_rows(
    team: &Team,
    active_live_lane: Option<&LiveTeamLane>,
    account: TeamAccountDisplay<'_>,
) -> Vec<FormRow> {
    match account {
        TeamAccountDisplay::Placeholder => vec![FormRow {
            field: None,
            display: Some(DisplayRow::Account),
            segments: vec![FormSegment::muted("—")],
            mark: None,
            mark_faint: false,
        }],
        TeamAccountDisplay::ResolvingSlow => vec![FormRow {
            field: None,
            display: Some(DisplayRow::Account),
            segments: vec![FormSegment::faint("resolving…")],
            mark: None,
            mark_faint: true,
        }],
        TeamAccountDisplay::CouldNotResolve => vec![FormRow {
            field: None,
            display: Some(DisplayRow::Account),
            segments: vec![FormSegment::muted("could not resolve")],
            mark: None,
            mark_faint: false,
        }],
        TeamAccountDisplay::Resolved(resolved) => {
            let mut distinct: Vec<(String, &'static str, bool)> = Vec::new();
            for (idx, seat) in team.seats.iter().enumerate() {
                if !seat.is_role() || active_live_lane.is_some_and(|lane| lane.seat_is_live(idx)) {
                    continue;
                }
                let Some(preview) = resolved.get(seat.role.as_str()).copied() else {
                    continue;
                };
                let Some(acct) = preview.account.as_ref() else {
                    continue;
                };
                let login = acct.login.to_string();
                let layer = account_layer_label(acct.layer);
                let warned = preview
                    .warnings
                    .iter()
                    .any(|w| w.row() == Some(WarningRow::Account))
                    || matches!(acct.status, CachedAccountStatus::Unavailable(_));
                if let Some(entry) =
                    distinct
                        .iter_mut()
                        .find(|(existing_login, existing_layer, _)| {
                            *existing_login == login && *existing_layer == layer
                        })
                {
                    entry.2 |= warned;
                } else {
                    distinct.push((login, layer, warned));
                }
            }
            if distinct.is_empty() {
                return vec![FormRow {
                    field: None,
                    display: Some(DisplayRow::Account),
                    segments: vec![FormSegment::muted("—")],
                    mark: None,
                    mark_faint: false,
                }];
            }
            distinct
                .into_iter()
                .enumerate()
                .map(|(idx, (login, layer, warned))| {
                    let mut segments = vec![FormSegment::body(login)];
                    if warned {
                        segments.push(FormSegment::warn(" ⚠"));
                    }
                    FormRow {
                        field: None,
                        display: Some(if idx == 0 {
                            DisplayRow::Account
                        } else {
                            DisplayRow::Continuation
                        }),
                        segments,
                        mark: Some(layer.to_owned()),
                        mark_faint: false,
                    }
                })
                .collect()
        }
    }
}

fn collect_preview_warning_lines(
    warnings: &[PreviewWarning],
    now: Timestamp,
    role_prefix: Option<&str>,
    lines: &mut Vec<String>,
    overflow_count: &mut usize,
) {
    let mut row_items: Vec<(WarningRow, usize, String)> = Vec::new();
    for (idx, warning) in warnings.iter().enumerate() {
        match warning.row() {
            Some(row) => {
                if let Some(text) = warning.short(now) {
                    let formatted = match role_prefix {
                        Some(role) => format!("@{role}: {text}"),
                        None => text,
                    };
                    row_items.push((row, idx, formatted));
                }
            }
            None => {
                *overflow_count += 1;
            }
        }
    }
    row_items.sort_by_key(|(row, idx, _)| (*row, *idx));
    lines.extend(row_items.into_iter().map(|(_, _, text)| text));
}

fn finalize_preview_warnings(
    lines: Vec<String>,
    overflow_count: usize,
    faint: bool,
) -> (PreviewWarningsView, Option<StripWarning>) {
    let strip_warning = if let Some((first, rest)) = lines.split_first() {
        Some(StripWarning {
            text: first.clone(),
            extra: rest.len() + overflow_count,
            faint,
        })
    } else if overflow_count > 0 {
        let noun = if overflow_count == 1 {
            "warning"
        } else {
            "warnings"
        };
        Some(StripWarning {
            text: format!("{overflow_count} {noun} in the plan · ^o"),
            extra: 0,
            faint,
        })
    } else {
        None
    };
    (
        PreviewWarningsView {
            lines,
            overflow_count,
            faint,
        },
        strip_warning,
    )
}

fn build_team_preview_warnings(
    roles: &[&str],
    resolved: &HashMap<&str, &ResolutionPreview>,
    now: Timestamp,
    faint: bool,
) -> (PreviewWarningsView, Option<StripWarning>) {
    let mut lines: Vec<String> = Vec::new();
    let mut overflow_count = 0usize;
    for &role in roles {
        let Some(preview) = resolved.get(role).copied() else {
            continue;
        };
        collect_preview_warning_lines(
            &preview.warnings,
            now,
            Some(role),
            &mut lines,
            &mut overflow_count,
        );
    }
    finalize_preview_warnings(lines, overflow_count, faint)
}

fn project_team_where(
    setup: &LaunchSetup,
    team: &Team,
    fields: &TeamResolvedFields,
    active_live_lane: Option<&LiveTeamLane>,
    worktree_classes: &HashMap<String, CachedWorktreeClass>,
    preview_place: Option<WorktreeClass>,
) -> (Vec<FormSegment>, Option<String>, String, String, String) {
    let root_name = root_checkout_name(&setup.root);
    let mark_from_root = || Some(format!("← {root_name}"));
    match fields.effective_worktree() {
        None => {
            if let Some(channel) = extra_flag_value(&fields.extras, "--channel") {
                let stripped = channel.strip_prefix('#').unwrap_or(channel);
                let label = format!("#{stripped}");
                return (
                    vec![
                        FormSegment::body(&label),
                        FormSegment::muted("  "),
                        FormSegment::muted("channel"),
                    ],
                    mark_from_root(),
                    label.clone(),
                    label.clone(),
                    label,
                );
            }
            (
                vec![
                    FormSegment::body(&root_name),
                    FormSegment::muted("  "),
                    FormSegment::muted(format!("room checkout, #{}", team.name)),
                ],
                None,
                format!("{root_name}, #{}", team.name),
                root_name.clone(),
                root_name,
            )
        }
        Some("") => {
            let (place, short_place) = worktree_launch_place_labels("", true);
            (
                vec![FormSegment::body("new worktree, name generated")],
                mark_from_root(),
                "new worktree, name generated".to_owned(),
                place,
                short_place,
            )
        }
        Some(name) => {
            let resolved_class = cached_worktree_class(worktree_classes, name).or(preview_place);
            if let Some(live) = active_live_lane {
                let (place, short_place) = worktree_launch_place_labels(name, false);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted(live.form_note()),
                    ],
                    mark_from_root(),
                    live.strip_label(name),
                    place,
                    short_place,
                )
            } else if resolved_class == Some(WorktreeClass::Unmanaged) {
                let (place, short_place) = worktree_launch_place_labels(name, false);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted("not managed"),
                    ],
                    mark_from_root(),
                    format!("{name}, not managed"),
                    place,
                    short_place,
                )
            } else if setup.tree_for(name).is_some()
                || resolved_class == Some(WorktreeClass::Managed)
            {
                let (place, short_place) = worktree_launch_place_labels(name, false);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted("worktree"),
                    ],
                    mark_from_root(),
                    name.to_owned(),
                    place,
                    short_place,
                )
            } else {
                let (place, short_place) = worktree_launch_place_labels(name, true);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted("new, from trunk"),
                    ],
                    mark_from_root(),
                    format!("{name}, new"),
                    place,
                    short_place,
                )
            }
        }
    }
}

fn project_team_strip(
    seat_count: usize,
    starts_label: Option<&str>,
    where_strip: &str,
    open_text: &str,
    has_prompt: bool,
    also_flag_count: usize,
    active_field: Option<FormField>,
) -> String {
    let mut parts = Vec::new();
    let seats_label = match starts_label {
        Some(starts) => starts.to_owned(),
        None if seat_count == 1 => "1 seat".to_owned(),
        None => format!("{seat_count} seats"),
    };
    parts.push(seats_label);

    if active_field == Some(FormField::Where) {
        if where_strip.contains(", ") {
            parts.push(format!("[{where_strip}]"));
        } else {
            parts.push(format!("[where {where_strip}]"));
        }
    } else {
        parts.push(where_strip.to_owned());
    }

    if active_field == Some(FormField::Open) {
        parts.push(format!("[{open_text}]"));
    } else {
        parts.push(open_text.to_owned());
    }

    if active_field == Some(FormField::Prompt) {
        parts.push("[prompt]".to_owned());
    } else if has_prompt {
        parts.push("prompt".to_owned());
    }

    if also_flag_count > 0 {
        parts.push(format!("+{also_flag_count}"));
    }

    format!("⇥ {}", parts.join(" · "))
}

fn project_team_form_and_strip(
    input: &ResolveInput<'_>,
    team: &Team,
    fields: &TeamResolvedFields,
    active_live_lane: Option<&LiveTeamLane>,
    resolved_seats: Option<&HashMap<&str, &ResolutionPreview>>,
    account: TeamAccountDisplay<'_>,
    preview_place: Option<WorktreeClass>,
) -> ProjectedForm {
    let has_channel_extra = extra_flag_value(&fields.extras, "--channel").is_some();
    let effective_wt = fields.effective_worktree();
    let default_place = if effective_wt.is_some() {
        DefaultPlace::Root
    } else if has_channel_extra {
        DefaultPlace::Channel
    } else {
        DefaultPlace::Root
    };
    let (where_segs, where_mark, where_strip, launch_place, launch_short_place) =
        project_team_where(
            input.setup,
            team,
            fields,
            active_live_lane,
            input.worktree_classes,
            preview_place,
        );
    let open_text = team_open_label(fields.bg);
    let open_mark = fields.bg.then(|| "← new tab".to_owned());
    let empty_prompt = match team.leader_role() {
        Some(leader) => format!("none · goes to {leader}"),
        None => "none".to_owned(),
    };
    let (prompt_segs, prompt_mark) = prompt_row_segments_and_mark(
        fields.prompt.as_deref(),
        &empty_prompt,
        input.active_field == Some(FormField::Prompt),
    );
    let also_extras = extras_for_also(
        &fields.extras,
        default_place == DefaultPlace::Channel,
        false,
    );
    let mut also_tokens: Vec<String> = Vec::new();
    if fields.existing {
        also_tokens.push("--existing".to_owned());
    }
    also_tokens.extend(also_extras.iter().map(|tok| quote_word(tok)));
    let also_flag_count = also_extras
        .iter()
        .filter(|tok| tok.starts_with('-'))
        .count()
        + usize::from(fields.existing);

    let mut rows =
        project_team_seat_rows(team, &input.setup.catalog, active_live_lane, resolved_seats);
    rows.extend(project_team_account_rows(team, active_live_lane, account));
    rows.push(FormRow {
        field: Some(FormField::Where),
        display: None,
        segments: where_segs,
        mark: where_mark,
        mark_faint: false,
    });
    rows.push(FormRow {
        field: Some(FormField::Open),
        display: None,
        segments: vec![FormSegment::body(open_text)],
        mark: open_mark,
        mark_faint: false,
    });
    rows.push(FormRow {
        field: Some(FormField::Prompt),
        display: None,
        segments: prompt_segs,
        mark: prompt_mark,
        mark_faint: false,
    });
    if !also_tokens.is_empty() {
        rows.push(FormRow {
            field: None,
            display: Some(DisplayRow::Also),
            segments: vec![FormSegment::body(also_tokens.join(" "))],
            mark: None,
            mark_faint: false,
        });
    }

    let starts_label = active_live_lane.and_then(LiveTeamLane::starts_label);
    let strip = project_team_strip(
        team.seats.len(),
        starts_label.as_deref(),
        &where_strip,
        open_text,
        fields.prompt.as_deref().is_some_and(|p| !p.is_empty()),
        also_flag_count,
        input.active_field,
    );
    let launch_summary = LaunchingSummary {
        profile: team.name.clone(),
        model: None,
        place: launch_place,
        short_place: launch_short_place,
        verb: LaunchingVerb::Launch,
        splits_pane: false,
    };
    let summary = DraftSummary {
        is_team: true,
        effective_model_label: String::new(),
        described_model: None,
        effective_provider: String::new(),
        effective_brand_key: None,
        harness: None,
        effort_status: EffortAuthority::None,
        effort: None,
        effective_effort: None,
        baseline_effort: None,
        supports_fast: false,
        fast: None,
        mode: None,
        place: effective_wt.map(|name| OwnedPlace::Worktree {
            name: name.to_owned(),
            from_trunk: false,
        }),
        default_place,
        has_channel_extra,
        placement: None,
        bg: fields.bg,
        name: None,
        prompt: fields.prompt.clone(),
        has_explicit_tier: false,
        query_slots: QuerySlots::default(),
    };
    ProjectedForm {
        form: NewFormView { rows },
        strip,
        where_strip,
        open_text: open_text.to_owned(),
        mode_strip: None,
        also_flag_count,
        launch_summary,
        summary,
    }
}

fn prompt_row_segments_and_mark(
    prompt: Option<&str>,
    empty_label: &str,
    prompt_active: bool,
) -> (Vec<FormSegment>, Option<String>) {
    match prompt.filter(|p| !p.is_empty()) {
        None => (vec![FormSegment::muted(empty_label)], None),
        Some(prompt) => {
            let line_count = prompt.split('\n').count();
            if prompt.len() > TEXT_PROMPT_LIMIT {
                let kb = prompt.len().div_ceil(1024);
                (
                    vec![
                        FormSegment::body(format!("{} · {kb} KB", line_count_label(line_count))),
                        FormSegment::alarm(" ✗"),
                    ],
                    None,
                )
            } else if prompt_active {
                let char_count = prompt.chars().count();
                (
                    vec![FormSegment::body(format!(
                        "{} · {}",
                        line_count_label(line_count),
                        char_count_label(char_count)
                    ))],
                    None,
                )
            } else if line_count > 1 {
                let first_line = prompt.split('\n').next().unwrap_or("");
                (
                    vec![FormSegment::body(first_line), FormSegment::muted("…")],
                    Some(line_count_label(line_count)),
                )
            } else {
                (vec![FormSegment::body(prompt)], None)
            }
        }
    }
}

pub(super) fn resolve_new_draft(input: &ResolveInput<'_>) -> NewDraftView {
    let profile = match input.selected {
        SelectedNewRow::Recent { profile, .. } | SelectedNewRow::Profile(profile) => profile,
        SelectedNewRow::Team(team) => return resolve_team_draft(input, team),
    };
    let row_key = input.selected.row_key();

    let rest_lex = lex_spanned(input.rest);
    let rest_trimmed = match (rest_lex.words.first(), rest_lex.words.last()) {
        (Some(first), Some(last)) => &input.rest[first.start..last.end],
        _ => "",
    };

    if rest_trimmed.is_empty() {
        let base_place = if input.omit_opener_place {
            &Place::Root
        } else {
            &input.opener_place.place
        };
        let base_args = launch_args_for_row(profile, row_key, base_place);
        let fields = ResolvedFields::from_row(row_key);
        let action = Action {
            args: base_args,
            effect: Effect::Launch,
        };
        let footer = FooterCommand::from_action(&action, true);
        return build_ready_view(
            input,
            profile,
            &fields,
            QuerySlots::default(),
            action,
            footer,
        );
    }

    let parse_input = format!("{} {rest_trimmed}", profile.name);
    let parsed = match input.parser {
        Some(parser) => parser(&parse_input),
        None => LaunchDraft::parse(&parse_input),
    };

    match parsed {
        DraftParse::Pending(pending) => build_blocked_parse_view(
            input,
            profile,
            row_key,
            rest_trimmed,
            pending_block(pending),
            None,
        ),
        DraftParse::Error(message) => build_blocked_parse_view(
            input,
            profile,
            row_key,
            rest_trimmed,
            DraftBlock::Error {
                notice: message,
                hint: "fix the flag to launch",
            },
            None,
        ),
        DraftParse::Ready(typed_draft) => {
            let typed_slots = typed_draft.slots();
            let query_slots = QuerySlots {
                tier: typed_slots.tier,
                effort: typed_slots.effort.map(str::to_owned),
                fast: typed_slots.fast,
                place_is_cwd: matches!(typed_slots.place, Some(DraftPlace::Cwd(_))),
                overrides_model: typed_slots.model.is_some() || typed_slots.tier.is_some(),
            };
            match merge_with_row_and_opener(
                typed_draft,
                &parse_input,
                row_key,
                &input.opener_place.place,
                input.omit_opener_place,
                input.parser,
            ) {
                MergeOutcome::Blocked { block, fallback } => build_blocked_parse_view(
                    input,
                    profile,
                    row_key,
                    rest_trimmed,
                    block,
                    Some((*fallback, query_slots)),
                ),
                MergeOutcome::Ready(merged) => {
                    let argv = merged.argv();
                    let fields = ResolvedFields::from_draft(&merged, &argv);
                    let action = Action {
                        args: argv,
                        effect: Effect::Launch,
                    };
                    let footer = FooterCommand::from_action(&action, true);
                    build_ready_view(input, profile, &fields, query_slots, action, footer)
                }
            }
        }
    }
}

fn pending_block(pending: Pending) -> DraftBlock {
    let hint = match pending {
        Pending::Value(flag) => format!("finish {flag}"),
        Pending::Flag(_) => "finish the flag".to_owned(),
        Pending::Quote => "close the quote".to_owned(),
    };
    DraftBlock::Pending { hint }
}

pub(super) fn has_extra_flag(extras: &[String], flag: &str) -> bool {
    extras.iter().any(|tok| {
        tok == flag
            || tok
                .strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with('='))
    })
}

fn extra_flag_value<'a>(extras: &'a [String], flag: &str) -> Option<&'a str> {
    let mut iter = extras.iter();
    while let Some(tok) = iter.next() {
        if tok == flag {
            return iter.next().map(String::as_str);
        }
        if let Some(rest) = tok.strip_prefix(flag)
            && let Some(val) = rest.strip_prefix('=')
        {
            return Some(val);
        }
    }
    None
}

fn extras_for_also(extras: &[String], omit_channel: bool, omit_account: bool) -> Vec<&str> {
    if !omit_channel && !omit_account {
        return extras.iter().map(String::as_str).collect();
    }
    let mut kept = Vec::with_capacity(extras.len());
    let mut idx = 0;
    while idx < extras.len() {
        let tok = extras[idx].as_str();
        let omit_flag =
            (omit_channel && tok == "--channel") || (omit_account && tok == "--account");
        if omit_flag {
            idx += if idx + 1 < extras.len() { 2 } else { 1 };
            continue;
        }
        let omit_eq = (omit_channel
            && tok
                .strip_prefix("--channel")
                .is_some_and(|tail| tail.starts_with('=')))
            || (omit_account
                && tok
                    .strip_prefix("--account")
                    .is_some_and(|tail| tail.starts_with('=')));
        if omit_eq {
            idx += 1;
            continue;
        }
        kept.push(tok);
        idx += 1;
    }
    kept
}

fn is_unquoted_end_of_options(raw: &str, tok: &SpannedWord) -> bool {
    tok.word == "--" && &raw[tok.start..tok.end] == "--"
}

fn is_unquoted_flag(raw: &str, tok: &SpannedWord) -> bool {
    tok.word.starts_with('-') && tok.word != "-" && raw[tok.start..tok.end] == tok.word
}

fn is_exact_flag(raw: &str, tok: &SpannedWord, flag: &str) -> bool {
    tok.word == flag && &raw[tok.start..tok.end] == flag
}

fn inline_flag_value<'a>(raw: &str, tok: &'a SpannedWord, flag: &str) -> Option<&'a str> {
    let slice = &raw[tok.start..tok.end];
    if !slice
        .strip_prefix(flag)
        .is_some_and(|tail| tail.starts_with('='))
    {
        return None;
    }
    tok.word
        .strip_prefix(flag)
        .and_then(|tail| tail.strip_prefix('='))
}

fn flag_consumes_next_word(rest: &str, flag: &str, next: Option<&SpannedWord>) -> bool {
    let Some(next) = next else {
        return false;
    };
    match launch_flag_value_mode(flag) {
        LaunchFlagValue::None => false,
        LaunchFlagValue::Separate => !is_unquoted_flag(rest, next),
        LaunchFlagValue::SeparateAllowHyphen => !is_unquoted_end_of_options(rest, next),
    }
}

pub(super) fn strip_long_flag_value(raw: &str, flag: &str) -> (String, bool) {
    let (filter, rest) = split_new_query(raw);
    let words = lex_spanned(rest).words;
    let mut kept: Vec<&str> = Vec::with_capacity(words.len());
    let mut removed = false;
    let mut idx = 0;
    while idx < words.len() {
        let tok = &words[idx];
        if is_unquoted_end_of_options(rest, tok) {
            for rem in &words[idx..] {
                kept.push(&rest[rem.start..rem.end]);
            }
            break;
        }
        if is_exact_flag(rest, tok, flag) {
            removed = true;
            if flag_consumes_next_word(rest, flag, words.get(idx + 1)) {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }
        if inline_flag_value(rest, tok, flag).is_some() {
            removed = true;
            idx += 1;
            continue;
        }
        if is_unquoted_flag(rest, tok)
            && flag_consumes_next_word(rest, &tok.word, words.get(idx + 1))
        {
            kept.push(&rest[tok.start..tok.end]);
            let val = &words[idx + 1];
            kept.push(&rest[val.start..val.end]);
            idx += 2;
            continue;
        }
        kept.push(&rest[tok.start..tok.end]);
        idx += 1;
    }
    if !removed {
        return (raw.to_owned(), false);
    }
    let joined = kept.join(" ");
    let rebuilt = match (filter.is_empty(), joined.is_empty()) {
        (true, _) => joined,
        (false, true) => filter.to_owned(),
        (false, false) => format!("{filter} {joined}"),
    };
    (rebuilt, true)
}

pub(super) fn edit_touches_model_or_tier_flag(raw: &str, edit: std::ops::Range<usize>) -> bool {
    let (_, rest) = split_new_query(raw);
    if rest.trim().is_empty() {
        return false;
    }
    let rest_offset = rest.as_ptr() as usize - raw.as_ptr() as usize;
    let lexed = lex_spanned(rest);
    let words = &lexed.words;
    let touches = |span_start: usize, span_end: usize| {
        if edit.start < edit.end {
            edit.start < span_end && span_start < edit.end
        } else {
            span_start <= edit.start && edit.start <= span_end
        }
    };
    let mut idx = 0;
    while idx < words.len() {
        let tok = &words[idx];
        if is_unquoted_end_of_options(rest, tok) {
            break;
        }
        if is_exact_flag(rest, tok, "--model") || is_exact_flag(rest, tok, "--tier") {
            let span_start = rest_offset + tok.start;
            let (span_end, next) = if let Some(val) = words.get(idx + 1)
                && flag_consumes_next_word(rest, &tok.word, Some(val))
            {
                (rest_offset + val.end, idx + 2)
            } else {
                (rest_offset + tok.end, idx + 1)
            };
            if touches(span_start, span_end) {
                return true;
            }
            idx = next;
            continue;
        }
        if inline_flag_value(rest, tok, "--model").is_some()
            || inline_flag_value(rest, tok, "--tier").is_some()
        {
            if touches(rest_offset + tok.start, rest_offset + tok.end) {
                return true;
            }
            idx += 1;
            continue;
        }
        if is_unquoted_flag(rest, tok)
            && flag_consumes_next_word(rest, &tok.word, words.get(idx + 1))
        {
            idx += 2;
            continue;
        }
        idx += 1;
    }
    false
}

fn place_conflicts_with_extras(place: &Place, existing: bool, extras: &[String]) -> bool {
    match place {
        Place::Root => false,
        Place::Tree(_) => has_extra_flag(extras, "--channel"),
        Place::Cwd(_) => existing,
    }
}

fn launch_args_for_row(
    profile: &Profile,
    row_key: Option<&CombinationKey>,
    place: &Place,
) -> Vec<String> {
    if let Some(key) = row_key {
        return launch_args_for_combination(key, place);
    }
    let mut args = vec![
        "agents".to_owned(),
        "launch".to_owned(),
        profile.name.clone(),
    ];
    args.extend(place_args(place));
    args
}

fn recover_blocked_fields(
    input: &ResolveInput<'_>,
    profile: &Profile,
    row_key: Option<&CombinationKey>,
    rest_trimmed: &str,
    typed_fallback: Option<(ResolvedFields, QuerySlots)>,
) -> (ResolvedFields, QuerySlots) {
    let lexed = lex_spanned(rest_trimmed);
    let words = &lexed.words;
    let trailing_unclosed = matches!(
        lexed.error,
        Some(LexError::UnclosedQuote | LexError::TrailingBackslash)
    );
    let (mut fields, query_slots, recovered_end) = if let Some((fields, slots)) = typed_fallback {
        (fields, slots, rest_trimmed.len())
    } else {
        let mut recovered = None;
        let mut attempts = 0usize;
        for cut in (1..words.len()).rev() {
            let boundary = &words[cut];
            if cut + 1 != words.len() && !boundary.word.starts_with('-') {
                continue;
            }
            if attempts >= 4 {
                break;
            }
            attempts += 1;
            let prefix_end = words[cut - 1].end;
            let prefix = &rest_trimmed[..prefix_end];
            let parse_input = format!("{} {prefix}", profile.name);
            let parsed = match input.parser {
                Some(parser) => parser(&parse_input),
                None => LaunchDraft::parse(&parse_input),
            };
            if let DraftParse::Ready(draft) = parsed {
                let slots = draft.slots();
                let query_slots = QuerySlots {
                    tier: slots.tier,
                    effort: slots.effort.map(str::to_owned),
                    fast: slots.fast,
                    place_is_cwd: matches!(slots.place, Some(DraftPlace::Cwd(_))),
                    overrides_model: slots.model.is_some() || slots.tier.is_some(),
                };
                let merged_fields = match merge_with_row_and_opener(
                    draft,
                    &parse_input,
                    row_key,
                    &input.opener_place.place,
                    input.omit_opener_place,
                    input.parser,
                ) {
                    MergeOutcome::Ready(merged) => {
                        let argv = merged.argv();
                        ResolvedFields::from_draft(&merged, &argv)
                    }
                    MergeOutcome::Blocked { fallback, .. } => *fallback,
                };
                recovered = Some((merged_fields, query_slots, prefix_end));
                break;
            }
        }
        recovered.unwrap_or_else(|| (ResolvedFields::from_row(row_key), QuerySlots::default(), 0))
    };

    extract_text_flag_values(
        rest_trimmed,
        words,
        trailing_unclosed,
        recovered_end,
        &mut fields,
    );
    (fields, query_slots)
}

fn extract_text_flag_values(
    rest: &str,
    words: &[SpannedWord],
    trailing_unclosed: bool,
    min_start: usize,
    fields: &mut ResolvedFields,
) {
    let is_unclosed = |idx: usize| trailing_unclosed && idx + 1 == words.len();
    let mut idx = 0;
    while idx < words.len() {
        let tok = &words[idx];
        if is_unquoted_end_of_options(rest, tok) {
            break;
        }
        if tok.start < min_start {
            idx += 1;
            continue;
        }
        if is_unclosed(idx) {
            break;
        }
        if is_exact_flag(rest, tok, "-n") || is_exact_flag(rest, tok, "--name") {
            if let Some(val) = words.get(idx + 1)
                && !is_unclosed(idx + 1)
                && flag_consumes_next_word(rest, &tok.word, Some(val))
            {
                fields.name = Some(val.word.clone());
                idx += 2;
                continue;
            }
        } else if let Some(val) =
            inline_flag_value(rest, tok, "--name").or_else(|| inline_flag_value(rest, tok, "-n"))
        {
            fields.name = Some(val.to_owned());
        } else if is_exact_flag(rest, tok, "--prompt") {
            if let Some(val) = words.get(idx + 1)
                && !is_unclosed(idx + 1)
                && flag_consumes_next_word(rest, &tok.word, Some(val))
            {
                fields.prompt = Some(val.word.clone());
                idx += 2;
                continue;
            }
        } else if let Some(val) = inline_flag_value(rest, tok, "--prompt") {
            fields.prompt = Some(val.to_owned());
        } else if is_unquoted_flag(rest, tok)
            && let Some(val) = words.get(idx + 1)
            && !is_unclosed(idx + 1)
            && flag_consumes_next_word(rest, &tok.word, Some(val))
        {
            idx += 2;
            continue;
        }
        idx += 1;
    }
}

fn build_blocked_parse_view(
    input: &ResolveInput<'_>,
    profile: &Profile,
    row_key: Option<&CombinationKey>,
    rest_trimmed: &str,
    block: DraftBlock,
    typed_fallback: Option<(ResolvedFields, QuerySlots)>,
) -> NewDraftView {
    let (base_fields, query_slots) =
        recover_blocked_fields(input, profile, row_key, rest_trimmed, typed_fallback);
    let mut projected =
        project_form_and_strip(input, profile, &base_fields, None, None, query_slots, true);
    dim_draft_not_ready(&mut projected.form);
    NewDraftView {
        form: projected.form,
        strip: projected.strip,
        strip_warning: None,
        warnings: PreviewWarningsView::default(),
        preview_state: PreviewViewState::DraftNotReady,
        preview_key: None,
        expected_preview_seats: 0,
        footer: FooterCommand {
            text: format!(
                "$ rimz agents launch {} {rest_trimmed}",
                quote_word(&profile.name)
            ),
            prompt: None,
            muted_suffix: None,
            enabled: false,
        },
        action: None,
        pin_key: None,
        block: Some(block),
        warning: None,
        preview_error_detail: None,
        preview_needed: Vec::new(),
        preview_requests: Vec::new(),
        launch_summary: projected.launch_summary,
        summary: projected.summary,
    }
}

fn build_ready_view(
    input: &ResolveInput<'_>,
    profile: &Profile,
    fields: &ResolvedFields,
    query_slots: QuerySlots,
    action: Action,
    mut footer: FooterCommand,
) -> NewDraftView {
    let block = validate_blocking(input, fields);
    let key = PreviewKey {
        row_id: input.selected.row_id(),
        argv: argv_without_prompt(&action.args),
        seats: Vec::new(),
    };
    let matched_result = input.preview.result.as_ref().filter(|res| res.key == key);
    let preview_outcome = matched_result.map(|res| &res.outcome);
    let previous_entry = input
        .preview
        .last_resolved
        .as_ref()
        .filter(|prev| prev.key.row_id == key.row_id);
    let previous_resolved = previous_entry.and_then(|prev| match &prev.outcome {
        PreviewOutcome::Resolved(preview) => Some(preview.as_ref()),
        PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
    });
    let previous_effort_baseline = previous_entry
        .filter(|prev| argv_without_effort(&prev.key.argv) == argv_without_effort(&key.argv))
        .and_then(|prev| match &prev.outcome {
            PreviewOutcome::Resolved(preview) => preview.effort_baseline.as_deref(),
            PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. } => None,
        });
    let resolving_slow =
        input.preview.active_key.as_ref() == Some(&key) && input.preview.resolving_slow;
    let resolving = matched_result.is_none()
        && (input.preview.last_resolved.is_some()
            || input.preview.last_seat_resolved.is_some()
            || resolving_slow);
    let preview_place = match preview_outcome {
        Some(PreviewOutcome::Resolved(preview)) => preview.place,
        None if resolving => previous_resolved.and_then(|prev| prev.place),
        _ => None,
    };
    let mut projected = project_form_and_strip(
        input,
        profile,
        fields,
        preview_outcome,
        preview_place,
        query_slots,
        block.is_some(),
    );

    if let Some(block) = block {
        let warnings = if let Some(PreviewOutcome::Resolved(preview)) = preview_outcome {
            apply_preview_fresh(input, profile, fields, preview, &mut projected).0
        } else {
            PreviewWarningsView::default()
        };
        footer.enabled = false;
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            strip_warning: None,
            warnings,
            preview_state: PreviewViewState::DraftNotReady,
            preview_key: None,
            expected_preview_seats: 0,
            footer,
            action: None,
            pin_key: None,
            block: Some(block),
            warning: None,
            preview_error_detail: None,
            preview_needed: Vec::new(),
            preview_requests: Vec::new(),
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let request = PreviewRequest {
        key: key.clone(),
        query: command_line(&key.argv),
        seat: None,
    };
    let pin_key = fields
        .combination_key(&profile.name)
        .map(|key| canonicalize_pin_key(&key, profile, &input.setup.catalog));
    match preview_outcome {
        Some(PreviewOutcome::Resolved(preview)) => {
            let (warnings, strip_warning) =
                apply_preview_fresh(input, profile, fields, preview, &mut projected);
            let warning = compute_unknown_model_warning(&input.setup.catalog, fields);
            NewDraftView {
                form: projected.form,
                strip: projected.strip,
                strip_warning,
                warnings,
                preview_state: PreviewViewState::Fresh,
                preview_key: Some(key),
                expected_preview_seats: 0,
                footer,
                action: Some(action),
                pin_key,
                block: None,
                warning,
                preview_error_detail: None,
                preview_needed: Vec::new(),
                preview_requests: vec![request],
                launch_summary: projected.launch_summary,
                summary: projected.summary,
            }
        }
        Some(PreviewOutcome::Refused(reason)) => {
            set_account_row(
                &mut projected.form,
                vec![FormSegment::muted("—")],
                None,
                false,
            );
            footer.enabled = false;
            NewDraftView {
                form: projected.form,
                strip: projected.strip,
                strip_warning: None,
                warnings: PreviewWarningsView::default(),
                preview_state: PreviewViewState::Refused,
                preview_key: Some(key),
                expected_preview_seats: 0,
                footer,
                action: None,
                pin_key: None,
                block: Some(DraftBlock::Error {
                    notice: reason.clone(),
                    hint: "fix the flag",
                }),
                warning: None,
                preview_error_detail: None,
                preview_needed: Vec::new(),
                preview_requests: Vec::new(),
                launch_summary: projected.launch_summary,
                summary: projected.summary,
            }
        }
        Some(PreviewOutcome::Failed { reason, detail }) => {
            set_account_row(
                &mut projected.form,
                vec![FormSegment::muted("could not resolve")],
                None,
                false,
            );
            let preview_error_detail = detail
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            NewDraftView {
                form: projected.form,
                strip: projected.strip,
                strip_warning: None,
                warnings: PreviewWarningsView::default(),
                preview_state: PreviewViewState::Error,
                preview_key: Some(key),
                expected_preview_seats: 0,
                footer,
                action: Some(action),
                pin_key,
                block: None,
                warning: Some(format!("preview failed: {reason}{PREVIEW_FAILED_TAIL}")),
                preview_error_detail,
                preview_needed: Vec::new(),
                preview_requests: vec![request],
                launch_summary: projected.launch_summary,
                summary: projected.summary,
            }
        }
        None => {
            let (preview_state, warnings, strip_warning, warning) = if resolving {
                let (warnings, strip_warning) = apply_preview_resolving(
                    input,
                    profile,
                    fields,
                    previous_resolved,
                    previous_effort_baseline,
                    resolving_slow,
                    &mut projected,
                );
                let warning = if previous_resolved.is_some() {
                    compute_unknown_model_warning(&input.setup.catalog, fields)
                } else {
                    compute_warning(
                        &input.setup.catalog,
                        fields,
                        &projected.summary.effective_model_label,
                        projected.summary.described_model.as_ref(),
                        &projected.summary.effective_provider,
                        projected.summary.supports_fast,
                    )
                };
                (
                    PreviewViewState::Resolving,
                    warnings,
                    strip_warning,
                    warning,
                )
            } else {
                let warning = compute_warning(
                    &input.setup.catalog,
                    fields,
                    &projected.summary.effective_model_label,
                    projected.summary.described_model.as_ref(),
                    &projected.summary.effective_provider,
                    projected.summary.supports_fast,
                );
                (
                    PreviewViewState::Unresolved,
                    PreviewWarningsView::default(),
                    None,
                    warning,
                )
            };
            NewDraftView {
                form: projected.form,
                strip: projected.strip,
                strip_warning,
                warnings,
                preview_state,
                preview_key: Some(key),
                expected_preview_seats: 0,
                footer,
                action: Some(action),
                pin_key,
                block: None,
                warning,
                preview_error_detail: None,
                preview_needed: vec![request.clone()],
                preview_requests: vec![request],
                launch_summary: projected.launch_summary,
                summary: projected.summary,
            }
        }
    }
}

enum MergeOutcome {
    Ready(LaunchDraft),
    Blocked {
        block: DraftBlock,
        fallback: Box<ResolvedFields>,
    },
}

fn merge_with_row_and_opener(
    typed: LaunchDraft,
    parse_input: &str,
    row_key: Option<&CombinationKey>,
    opener_place: &Place,
    omit_opener_place: bool,
    parser: Option<&DraftParser>,
) -> MergeOutcome {
    let slots = typed.slots();
    let mut query = parse_input.to_owned();
    let mut dirty = false;

    if let Some(row_key) = row_key {
        if slots.model.is_none() && slots.tier.is_none() {
            if let Some(model) = row_key.model() {
                query = set_flag(&query, Slot::Model, Some(model));
                dirty = true;
            } else if let Some(tier) = row_key.tier() {
                let tier_str = tier.to_string();
                query = set_flag(&query, Slot::Tier, Some(&tier_str));
                dirty = true;
            }
            if slots.effort.is_none()
                && let Some(effort) = row_key.effort()
            {
                query = set_flag(&query, Slot::Effort, Some(effort));
                dirty = true;
            }
            if slots.fast.is_none()
                && let Some(fast) = row_key.fast()
            {
                query = set_flag(&query, Slot::Fast, Some(fast_flag(fast)));
                dirty = true;
            }
        }
        if slots.harness.is_none()
            && let Some(harness) = row_key.harness()
        {
            query = set_flag(&query, Slot::Harness, Some(harness));
            dirty = true;
        }
        if slots.mode.is_none()
            && let Some(meta) = row_key.mode().and_then(mode_display)
        {
            query = set_flag(&query, Slot::Mode, Some(meta.flag));
            dirty = true;
        }
    }
    if !omit_opener_place
        && slots.place.is_none()
        && !place_conflicts_with_extras(opener_place, slots.existing, slots.extras)
        && let Some(place_flag) = place_flag_text(opener_place)
    {
        query = set_flag(&query, Slot::Place, Some(&place_flag));
        dirty = true;
    }

    if !dirty {
        return MergeOutcome::Ready(typed);
    }
    let reparsed = match parser {
        Some(parser) => parser(&query),
        None => LaunchDraft::parse(&query),
    };
    match reparsed {
        DraftParse::Ready(merged) => MergeOutcome::Ready(merged),
        DraftParse::Pending(pending) => {
            let argv = typed.argv();
            MergeOutcome::Blocked {
                block: pending_block(pending),
                fallback: Box::new(ResolvedFields::from_draft(&typed, &argv)),
            }
        }
        DraftParse::Error(message) => {
            let argv = typed.argv();
            MergeOutcome::Blocked {
                block: DraftBlock::Error {
                    notice: message,
                    hint: "fix the flag to launch",
                },
                fallback: Box::new(ResolvedFields::from_draft(&typed, &argv)),
            }
        }
    }
}

fn validate_blocking(input: &ResolveInput<'_>, fields: &ResolvedFields) -> Option<DraftBlock> {
    if let Some(name) = fields.name.as_deref()
        && let Err(err) = rimz::harness::plan::validate_agent_name(name)
    {
        return Some(DraftBlock::Error {
            notice: err.to_string(),
            hint: "fix the name",
        });
    }

    if let Some(OwnedPlace::Worktree { name, from_trunk }) = &fields.place
        && !name.is_empty()
    {
        match rimz::worktree::parse_requested_name(name) {
            Err(err) => {
                return Some(DraftBlock::Error {
                    notice: err.to_string(),
                    hint: "fix the name",
                });
            }
            Ok(req) => {
                let is_existing = input.setup.tree_for(name).is_some();
                if (*from_trunk || !is_existing)
                    && let Err(err) = rimz::worktree::admit_fresh_name(&req.name)
                {
                    return Some(DraftBlock::Error {
                        notice: err.to_string(),
                        hint: "fix the name",
                    });
                }
            }
        }
    }

    if fields.placement == Some(Placement::NewPane) && input.opener_split.is_none() {
        return Some(DraftBlock::Error {
            notice: format!("{NO_PANE_TO_SPLIT}; drop --new-pane for a new tab"),
            hint: "fix the flag to launch",
        });
    }

    if let Some(prompt) = fields.prompt.as_deref()
        && prompt.len() > TEXT_PROMPT_LIMIT
    {
        return Some(DraftBlock::Error {
            notice: format!(
                "the prompt is {} KB; the limit is {} KB",
                prompt.len().div_ceil(1024),
                TEXT_PROMPT_LIMIT / 1024
            ),
            hint: "shorten the prompt",
        });
    }

    if let Some(harness) = fields
        .harness
        .as_deref()
        .and_then(rimz::agents::find_runtime)
        && let Some(profile) = input.selected.profile()
    {
        let target = (profile.kind != "command").then(|| {
            let bare_runtime = rimz::agents::find_runtime(&profile.name);
            HarnessTarget {
                kind: if bare_runtime.is_some() {
                    HarnessTargetKind::BareHarness
                } else {
                    HarnessTargetKind::AgentProfile
                },
                name: &profile.name,
                runtime_kind: &profile.kind,
                file_backed: bare_runtime.is_none_or(|rt| rt.variant.is_none()),
                model: HarnessTargetModel::from_configured(
                    (!profile.model.is_empty()).then_some(profile.model.as_str()),
                    profile.tier,
                    input.setup.catalog.models(),
                ),
            }
        });
        if let Err(refusal) = HarnessRefusal::check_bare_harness(
            harness,
            fields.model.as_deref(),
            fields.tier,
            target,
        ) {
            return Some(DraftBlock::Error {
                notice: render_harness_refusal(&refusal),
                hint: "fix the flag to launch",
            });
        }
    }

    None
}

fn compute_unknown_model_warning(
    catalog: &ModelCatalog,
    fields: &ResolvedFields,
) -> Option<String> {
    let raw_model = fields.model.as_deref()?;
    if catalog.entry_for(raw_model).is_some() {
        return None;
    }
    let suggestion = nearest_catalog_model(catalog, raw_model);
    Some(match suggestion {
        Some(suggested) => format!(
            "{raw_model} is not a model RimZ knows: did you mean {suggested}? Enter launches it as written"
        ),
        None => {
            format!("{raw_model} is not a model RimZ knows; Enter launches it as written")
        }
    })
}

fn compute_warning(
    catalog: &ModelCatalog,
    fields: &ResolvedFields,
    effective_model_label: &str,
    described_model: Option<&ModelEntry>,
    effective_provider: &str,
    supports_fast: bool,
) -> Option<String> {
    if let Some(unknown) = compute_unknown_model_warning(catalog, fields) {
        return Some(unknown);
    }

    if let Some(explicit_effort) = fields.effort.as_deref()
        && let Some(described) = described_model
    {
        let label = if effective_model_label.is_empty() {
            described.name.as_str()
        } else {
            effective_model_label
        };
        match described.effort.status {
            EffortAuthority::None => {
                return Some(format!(
                    "{label} takes no effort; the launch skips --effort"
                ));
            }
            EffortAuthority::Authoritative => {
                if explicit_effort == "max"
                    && let Some(lowered) = described.effort.max_runs_as.as_deref()
                {
                    return Some(format!("max runs as {lowered} on {label}"));
                }
                if !described
                    .effort
                    .levels
                    .iter()
                    .any(|level| level == explicit_effort)
                {
                    return Some(format!(
                        "{label} takes {}; {explicit_effort} may be refused",
                        described.effort.levels.join(", ")
                    ));
                }
            }
            EffortAuthority::Unchecked => {}
        }
    }

    if let Some(fast_on) = fields.fast
        && !supports_fast
    {
        let flag = fast_flag(fast_on);
        let provider = if effective_provider.is_empty() {
            "this provider"
        } else {
            effective_provider
        };
        return Some(format!("{provider} has no fast mode; {flag} does nothing"));
    }

    None
}

pub(super) fn nearest_catalog_model<'a>(catalog: &'a ModelCatalog, raw: &str) -> Option<&'a str> {
    let candidates = catalog
        .entries()
        .iter()
        .flat_map(|entry| std::iter::once(entry.name.as_str()).chain(entry.id.as_deref()));
    nearest_name(raw, candidates).map(|matched| fold_model_name(catalog, matched))
}

struct ProjectedForm {
    form: NewFormView,
    strip: String,
    where_strip: String,
    open_text: String,
    mode_strip: Option<&'static str>,
    also_flag_count: usize,
    launch_summary: LaunchingSummary,
    summary: DraftSummary,
}

struct ProjectedEffort {
    status: EffortAuthority,
    baseline: Option<String>,
    segments: Vec<FormSegment>,
    mark: Option<String>,
    mark_faint: bool,
    strip_value: String,
}

fn selected_row_effort<'a>(selected: &'a SelectedNewRow<'_>, profile: &'a Profile) -> &'a str {
    match selected {
        SelectedNewRow::Recent { display, .. } => display.effort.as_str(),
        SelectedNewRow::Profile(profile) => profile.effort.as_str(),
        SelectedNewRow::Team(_) => profile.effort.as_str(),
    }
}

fn faint_unverified_effort(
    selected: &SelectedNewRow<'_>,
    profile: &Profile,
    explicit_effort: Option<&str>,
) -> (Vec<FormSegment>, Option<String>, String) {
    let shown = explicit_effort
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| selected_row_effort(selected, profile));
    if shown.is_empty() {
        (
            vec![FormSegment::faint("provider default")],
            None,
            String::new(),
        )
    } else {
        (vec![FormSegment::faint(shown)], None, shown.to_owned())
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "projects the effort row from selected row, typed slots, catalog, and preview state"
)]
fn project_effort(
    catalog: &ModelCatalog,
    selected: &SelectedNewRow<'_>,
    profile: &Profile,
    query_slots: &QuerySlots,
    fields: &ResolvedFields,
    described_model: Option<&ModelEntry>,
    preview_outcome: Option<&PreviewOutcome>,
    not_ready: bool,
) -> ProjectedEffort {
    let row_key = selected.row_key();
    let overrides_model = query_slots.overrides_model;
    let unverified = not_ready
        || matches!(
            preview_outcome,
            Some(PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. })
        );
    let model_is_profiles_own = fields.tier.is_none()
        && fields.harness.is_none()
        && (fields.model.is_none()
            || (!profile.model.is_empty()
                && fields.model.as_deref().is_some_and(|explicit| {
                    fold_model_name(catalog, explicit) == fold_model_name(catalog, &profile.model)
                })));

    let status = described_model.map_or(EffortAuthority::Unchecked, |d| d.effort.status);
    let baseline = if status == EffortAuthority::None {
        None
    } else if !overrides_model && let Some(row_eff) = row_key.and_then(|key| key.effort()) {
        Some(row_eff.to_owned())
    } else if model_is_profiles_own && !profile.effort.is_empty() {
        Some(profile.effort.clone())
    } else {
        match preview_outcome {
            Some(PreviewOutcome::Resolved(preview)) => preview.effort_baseline.clone(),
            Some(PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. }) | None => None,
        }
    };

    let override_mark = |value: &str| {
        (value != profile.effort).then(|| {
            if profile.effort.is_empty() {
                "← default".to_owned()
            } else {
                format!("← {}", profile.effort)
            }
        })
    };

    let (segments, mark, strip_value) = if unverified {
        faint_unverified_effort(selected, profile, query_slots.effort.as_deref())
    } else if status == EffortAuthority::None {
        (
            vec![FormSegment::muted("takes no effort")],
            None,
            String::new(),
        )
    } else if let Some(explicit) = fields.effort.as_deref() {
        (
            vec![FormSegment::body(explicit)],
            override_mark(explicit),
            explicit.to_owned(),
        )
    } else if model_is_profiles_own && !profile.effort.is_empty() {
        (
            vec![FormSegment::body(&profile.effort)],
            None,
            profile.effort.clone(),
        )
    } else {
        match preview_outcome {
            Some(PreviewOutcome::Resolved(preview)) => match preview.effort.as_deref() {
                Some(resolved) => {
                    let mark = (!model_is_profiles_own)
                        .then(|| override_mark(resolved))
                        .flatten();
                    (vec![FormSegment::body(resolved)], mark, resolved.to_owned())
                }
                None => (
                    vec![FormSegment::muted("provider default")],
                    None,
                    String::new(),
                ),
            },
            Some(PreviewOutcome::Refused(_) | PreviewOutcome::Failed { .. }) | None => {
                let fallback = described_model.and_then(|d| d.effort.default.as_deref());
                match fallback {
                    Some(default_effort) => (
                        vec![FormSegment::muted(default_effort)],
                        None,
                        default_effort.to_owned(),
                    ),
                    None => (
                        vec![FormSegment::muted("provider default")],
                        None,
                        String::new(),
                    ),
                }
            }
        }
    };

    ProjectedEffort {
        status,
        baseline,
        segments,
        mark,
        mark_faint: unverified,
        strip_value,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "formats the single-line narrow-width summary from the projected form rows"
)]
fn project_strip(
    selected: &SelectedNewRow<'_>,
    profile_model: &str,
    profile_kind: &str,
    fields: &ResolvedFields,
    model_label: &str,
    effective_provider: &str,
    switches_provider: bool,
    effort_status: EffortAuthority,
    strip_effort_value: &str,
    where_strip: String,
    open_text: &str,
    mode_strip: Option<&str>,
    supports_fast: bool,
    also_flag_count: usize,
    active_field: Option<FormField>,
) -> String {
    let (row_model, row_effort, row_mode, row_fast, row_provider) = match selected {
        SelectedNewRow::Recent { row, display, .. } => (
            display.model.as_str(),
            display.effort.as_str(),
            row.key.mode(),
            row.key.fast(),
            display.provider.as_str(),
        ),
        SelectedNewRow::Profile(profile) => (
            profile_model,
            profile.effort.as_str(),
            None,
            None,
            profile_kind,
        ),
        SelectedNewRow::Team(_) => ("", "", None, None, ""),
    };

    let mut parts = Vec::new();
    let model_val =
        if !model_label.is_empty() && switches_provider && !effective_provider.is_empty() {
            format!("{model_label} → {effective_provider}")
        } else if !model_label.is_empty() {
            model_label.to_owned()
        } else if !effective_provider.is_empty() && (switches_provider || active_field.is_none()) {
            format!("→ {effective_provider}")
        } else {
            String::new()
        };

    if active_field == Some(FormField::Model) {
        let shown = if model_val.is_empty() {
            "provider default"
        } else {
            model_val.as_str()
        };
        parts.push(format!("[model {shown}]"));
    } else {
        let show_model = active_field.is_some()
            || model_label != row_model
            || effective_provider != row_provider;
        if show_model && !model_val.is_empty() {
            parts.push(model_val);
        }
    }

    if effort_status != EffortAuthority::None {
        if active_field == Some(FormField::Effort) {
            let shown = if strip_effort_value.is_empty() {
                "provider default"
            } else {
                strip_effort_value
            };
            parts.push(format!("[effort {shown}]"));
        } else if !strip_effort_value.is_empty()
            && (active_field.is_some() || strip_effort_value != row_effort)
        {
            if active_field.is_some() {
                parts.push(strip_effort_value.to_owned());
            } else {
                parts.push(format!("effort {strip_effort_value}"));
            }
        }
    }

    if active_field == Some(FormField::Where) {
        if where_strip.contains(", ") {
            parts.push(format!("[{where_strip}]"));
        } else {
            parts.push(format!("[where {where_strip}]"));
        }
    } else {
        parts.push(where_strip);
    }

    if active_field == Some(FormField::Open) {
        parts.push(format!("[{open_text}]"));
    } else {
        parts.push(open_text.to_owned());
    }

    if active_field == Some(FormField::Mode) {
        parts.push(format!(
            "[mode {}]",
            mode_strip.unwrap_or("profile default")
        ));
    } else if let Some(mode_label) = mode_strip
        && fields.mode != row_mode
    {
        parts.push(mode_label.to_owned());
    }

    if supports_fast {
        if active_field == Some(FormField::Fast) {
            let fast_val = match fields.fast {
                Some(true) => "fast",
                Some(false) => "no fast",
                None => "profile default",
            };
            parts.push(format!("[fast {fast_val}]"));
        } else if let Some(fast_on) = fields.fast
            && fields.fast != row_fast
        {
            parts.push(if fast_on { "fast" } else { "no fast" }.to_owned());
        }
    }

    if active_field == Some(FormField::Name) {
        let name_val = fields.name.as_deref().unwrap_or("generated");
        parts.push(format!("[name {name_val}]"));
    } else if let Some(name) = fields.name.as_deref() {
        parts.push(format!("name {name}"));
    }

    if active_field == Some(FormField::Prompt) {
        parts.push("[prompt]".to_owned());
    } else if fields.prompt.is_some() {
        parts.push("prompt".to_owned());
    }

    if also_flag_count > 0 {
        parts.push(format!("+{also_flag_count}"));
    }

    format!("⇥ {}", parts.join(" · "))
}

fn permission_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto",
        PermissionMode::AutoApprove => "auto-approve",
        PermissionMode::Ask => "ask",
        PermissionMode::Yolo => "yolo",
        PermissionMode::Plan => "plan",
    }
}

fn account_layer_label(layer: AccountLayer) -> &'static str {
    match layer {
        AccountLayer::RoomPin => "room pin",
        AccountLayer::Project => "project",
        AccountLayer::Machine => "machine",
        AccountLayer::Flag => "--account",
        AccountLayer::ProviderDefault => "default",
    }
}

fn format_tuning_source(
    source: &TuningSource,
    provider: &str,
    resolved_model: Option<&str>,
) -> Option<String> {
    match source {
        TuningSource::Profile(_) | TuningSource::Role(_) => Some("profile".to_owned()),
        TuningSource::KindBase(kind) | TuningSource::BuiltInKindBase(kind) => {
            Some(format!("{kind} default"))
        }
        TuningSource::BuiltIn => resolved_model
            .filter(|m| !m.is_empty())
            .map(|m| format!("{m} default"))
            .or_else(|| (!provider.is_empty()).then(|| format!("{provider} default"))),
        TuningSource::MachineDefault => Some("machine".to_owned()),
        TuningSource::Target(_) => Some("target".to_owned()),
        TuningSource::Recorded => Some("recorded".to_owned()),
        TuningSource::Flag(_) => None,
    }
}

fn set_form_row(
    form: &mut NewFormView,
    field: FormField,
    segments: Vec<FormSegment>,
    mark: Option<String>,
    mark_faint: bool,
) {
    if let Some(row) = form.rows.iter_mut().find(|row| row.field == Some(field)) {
        row.segments = segments;
        row.mark = mark;
        row.mark_faint = mark_faint;
    }
}

fn set_account_row(
    form: &mut NewFormView,
    segments: Vec<FormSegment>,
    mark: Option<String>,
    mark_faint: bool,
) {
    if let Some(row) = form
        .rows
        .iter_mut()
        .find(|row| row.display == Some(DisplayRow::Account))
    {
        row.segments = segments;
        row.mark = mark;
        row.mark_faint = mark_faint;
    }
}

fn dim_draft_not_ready(form: &mut NewFormView) {
    for row in &mut form.rows {
        if row.display == Some(DisplayRow::Account) {
            row.segments = vec![FormSegment::faint("—")];
        } else {
            for seg in &mut row.segments {
                seg.tone = FormTone::Faint;
            }
        }
        row.mark = None;
        row.mark_faint = true;
    }
}

fn account_segments_and_mark(
    account: Option<&PreviewAccount>,
    has_account_warning: bool,
) -> (Vec<FormSegment>, Option<String>) {
    let Some(acct) = account else {
        return (vec![FormSegment::muted("—")], None);
    };
    let mut segs = vec![FormSegment::body(acct.login.to_string())];
    let warned = has_account_warning || matches!(acct.status, CachedAccountStatus::Unavailable(_));
    if warned {
        segs.push(FormSegment::warn(" ⚠"));
    }
    (segs, Some(account_layer_label(acct.layer).to_owned()))
}

fn warning_same_for_revalidation(a: &PreviewWarning, b: &PreviewWarning) -> bool {
    match (a, b) {
        (
            PreviewWarning::AccountUnavailable {
                login: la,
                reason: ra,
                ..
            },
            PreviewWarning::AccountUnavailable {
                login: lb,
                reason: rb,
                ..
            },
        ) => {
            la == lb
                && match (ra, rb) {
                    (
                        TierSkipReason::DailyCap { window: wa, .. },
                        TierSkipReason::DailyCap { window: wb, .. },
                    ) => {
                        TierSkipReason::cap_window_label(*wa)
                            == TierSkipReason::cap_window_label(*wb)
                    }
                    _ => ra == rb,
                }
        }
        _ => a == b,
    }
}

pub(super) fn first_unseen_warning<'a>(
    new_warnings: &'a [PreviewWarning],
    shown: &[PreviewWarning],
) -> Option<&'a PreviewWarning> {
    let mut ordered: Vec<(bool, Option<WarningRow>, usize, &'a PreviewWarning)> = new_warnings
        .iter()
        .enumerate()
        .map(|(idx, warning)| {
            let row = warning.row();
            (row.is_none(), row, idx, warning)
        })
        .collect();
    ordered.sort_by_key(|(is_overflow, row, idx, _)| (*is_overflow, *row, *idx));
    ordered
        .into_iter()
        .map(|(_, _, _, warning)| warning)
        .find(|warning| {
            !shown
                .iter()
                .any(|prev| warning_same_for_revalidation(warning, prev))
        })
}

pub(super) fn format_revalidation_warning(warning: &PreviewWarning, now: Timestamp) -> String {
    if let Some(text) = warning.short(now) {
        return text;
    }
    let rendered = warning.to_string();
    rendered
        .strip_prefix("warning: ")
        .unwrap_or(&rendered)
        .to_owned()
}

fn build_preview_warnings(
    warnings: &[PreviewWarning],
    now: Timestamp,
    faint: bool,
) -> (PreviewWarningsView, Option<StripWarning>) {
    let mut lines: Vec<String> = Vec::new();
    let mut overflow_count = 0usize;
    collect_preview_warning_lines(warnings, now, None, &mut lines, &mut overflow_count);
    finalize_preview_warnings(lines, overflow_count, faint)
}

fn mode_segments_and_mark(
    preview_mode: &PreviewMode,
    fields: &ResolvedFields,
    provider: &str,
    has_mode_warning: bool,
) -> (Vec<FormSegment>, Option<String>, bool, &'static str) {
    let eff_label = permission_mode_label(preview_mode.effective);
    let remapped = preview_mode.effective != preview_mode.requested || has_mode_warning;
    let base = if preview_mode.effective == PermissionMode::Yolo {
        FormSegment::warn(eff_label)
    } else {
        FormSegment::body(eff_label)
    };
    let mut segs = vec![base];
    if remapped {
        segs.push(FormSegment::warn(" ⚠"));
    }
    let (mark, mark_faint) = if preview_mode.effective != preview_mode.requested {
        (
            Some(format!(
                "← {}",
                permission_mode_label(preview_mode.requested)
            )),
            false,
        )
    } else if fields.mode.is_some() || matches!(preview_mode.source, Some(TuningSource::Flag(_))) {
        (Some("← default".to_owned()), false)
    } else {
        match preview_mode
            .source
            .as_ref()
            .and_then(|src| format_tuning_source(src, provider, None))
        {
            Some(label) => (Some(label), false),
            None => (Some("default".to_owned()), true),
        }
    };
    (segs, mark, mark_faint, eff_label)
}

fn fast_segments_and_mark(
    preview_fast: &PreviewFast,
    profile: &Profile,
    fields: &ResolvedFields,
    provider: &str,
) -> (Vec<FormSegment>, Option<String>, bool, bool) {
    match preview_fast.state {
        PreviewFastState::Unsupported => {
            let msg = if !provider.is_empty() && provider != "command" {
                format!("not on {provider}")
            } else {
                "not supported".to_owned()
            };
            (vec![FormSegment::muted(msg)], None, false, false)
        }
        PreviewFastState::On => {
            let (mark, mark_faint) = if fields.fast == Some(true)
                || matches!(preview_fast.source, Some(TuningSource::Flag(_)))
            {
                ((!profile.fast).then(|| "← default".to_owned()), false)
            } else {
                match preview_fast
                    .source
                    .as_ref()
                    .and_then(|src| format_tuning_source(src, provider, None))
                {
                    Some(label) => (Some(label), false),
                    None => (Some("default".to_owned()), true),
                }
            };
            (vec![FormSegment::body("on")], mark, mark_faint, true)
        }
        PreviewFastState::Off => {
            let (mark, mark_faint) = if fields.fast == Some(false)
                || matches!(preview_fast.source, Some(TuningSource::Flag(_)))
            {
                (profile.fast.then(|| "← default".to_owned()), false)
            } else {
                match preview_fast
                    .source
                    .as_ref()
                    .and_then(|src| format_tuning_source(src, provider, None))
                {
                    Some(label) => (Some(label), false),
                    None => (Some("default".to_owned()), true),
                }
            };
            (vec![FormSegment::body("off")], mark, mark_faint, true)
        }
    }
}

fn apply_preview_fresh(
    input: &ResolveInput<'_>,
    profile: &Profile,
    fields: &ResolvedFields,
    preview: &ResolutionPreview,
    projected: &mut ProjectedForm,
) -> (PreviewWarningsView, Option<StripWarning>) {
    let catalog = &input.setup.catalog;
    let profile_model = profile.display_model(catalog);
    let profile_kind = profile.brand_key().unwrap_or(&profile.kind);

    let preview_provider = preview.provider.as_str();
    let effective_provider = if !preview_provider.is_empty() {
        preview_provider.to_owned()
    } else {
        projected.summary.effective_provider.clone()
    };
    let brand_key = provider_brand_key(&effective_provider);
    let switches_provider = !effective_provider.is_empty()
        && !profile_kind.is_empty()
        && effective_provider != profile_kind;

    projected.summary.effective_provider = effective_provider.clone();
    projected.summary.effective_brand_key = brand_key.clone();

    let resolved_model_label = preview
        .model
        .as_deref()
        .map(|m| fold_model_name(catalog, m).to_owned())
        .unwrap_or_default();
    let model_differs =
        !resolved_model_label.is_empty() && resolved_model_label != profile_model.as_ref();

    let mut model_segs = Vec::new();
    if resolved_model_label.is_empty() {
        model_segs.push(FormSegment::muted("provider default"));
    } else {
        model_segs.push(FormSegment::body(&resolved_model_label));
    }
    if switches_provider {
        model_segs.push(FormSegment::muted("  "));
        let arrow = format!("→ {effective_provider}");
        if let Some(key) = brand_key.as_deref() {
            model_segs.push(FormSegment::brand(arrow, key));
        } else {
            model_segs.push(FormSegment::muted(arrow));
        }
    }
    let model_mark = if let Some(tier) = &preview.tier {
        Some(format!("tier {}", tier.tier))
    } else if fields.model.is_some() || matches!(preview.model_source, Some(TuningSource::Flag(_)))
    {
        model_differs.then(|| {
            if profile_model.is_empty() {
                "← default".to_owned()
            } else {
                format!("← {profile_model}")
            }
        })
    } else {
        preview
            .model_source
            .as_ref()
            .and_then(|src| format_tuning_source(src, &effective_provider, None))
    };
    set_form_row(
        &mut projected.form,
        FormField::Model,
        model_segs,
        model_mark,
        false,
    );
    if !resolved_model_label.is_empty() {
        projected.summary.described_model = Some(catalog.describe(&resolved_model_label));
        projected.summary.effective_model_label = resolved_model_label.clone();
        projected.launch_summary.model = model_differs.then(|| resolved_model_label.clone());
    } else {
        projected.summary.described_model = None;
        projected.summary.effective_model_label.clear();
        projected.launch_summary.model = None;
    }

    let effort_status = projected
        .summary
        .described_model
        .as_ref()
        .map_or(EffortAuthority::Unchecked, |d| d.effort.status);
    projected.summary.effort_status = effort_status;

    let has_effort_warn = preview.effort_asked.is_some()
        || preview
            .warnings
            .iter()
            .any(|w| w.row() == Some(WarningRow::Effort));
    let (effort_segs, effort_mark, strip_effort_value) =
        if effort_status == EffortAuthority::None && preview.effort.is_none() && !has_effort_warn {
            (
                vec![FormSegment::muted("takes no effort")],
                None,
                String::new(),
            )
        } else {
            let mut segs = match preview.effort.as_deref() {
                Some(eff) => vec![FormSegment::body(eff)],
                None if effort_status == EffortAuthority::None => {
                    vec![FormSegment::muted("takes no effort")]
                }
                None => vec![FormSegment::muted("provider default")],
            };
            if has_effort_warn {
                segs.push(FormSegment::warn(" ⚠"));
            }
            let mark = if let Some(asked) = preview.effort_asked.as_deref() {
                Some(format!("← {asked}"))
            } else if fields.effort.is_some()
                || matches!(preview.effort_source, Some(TuningSource::Flag(_)))
            {
                preview.effort.as_deref().and_then(|eff| {
                    (eff != profile.effort).then(|| {
                        if profile.effort.is_empty() {
                            "← default".to_owned()
                        } else {
                            format!("← {}", profile.effort)
                        }
                    })
                })
            } else {
                preview.effort_source.as_ref().and_then(|src| {
                    format_tuning_source(
                        src,
                        &effective_provider,
                        (!resolved_model_label.is_empty()).then_some(resolved_model_label.as_str()),
                    )
                })
            };
            let strip_val = preview.effort.clone().unwrap_or_default();
            (segs, mark, strip_val)
        };
    set_form_row(
        &mut projected.form,
        FormField::Effort,
        effort_segs,
        effort_mark,
        false,
    );
    if effort_status == EffortAuthority::None {
        projected.summary.effective_effort = None;
        projected.summary.baseline_effort = None;
    } else {
        projected.summary.effective_effort = preview.effort.clone();
        if projected.summary.baseline_effort.is_none() {
            projected.summary.baseline_effort = preview.effort_baseline.clone();
        }
    }

    let has_account_warn = preview
        .warnings
        .iter()
        .any(|w| w.row() == Some(WarningRow::Account));
    let (acct_segs, acct_mark) =
        account_segments_and_mark(preview.account.as_ref(), has_account_warn);
    set_account_row(&mut projected.form, acct_segs, acct_mark, false);

    let has_mode_warn = preview
        .warnings
        .iter()
        .any(|w| w.row() == Some(WarningRow::Mode));
    let mut mode_strip = projected.mode_strip;
    if let Some(pm) = &preview.mode {
        let (mode_segs, mode_mark, mode_mark_faint, eff_label) =
            mode_segments_and_mark(pm, fields, &effective_provider, has_mode_warn);
        set_form_row(
            &mut projected.form,
            FormField::Mode,
            mode_segs,
            mode_mark,
            mode_mark_faint,
        );
        if fields.mode.is_some() {
            mode_strip = Some(eff_label);
        }
    }

    if let Some(pf) = &preview.fast {
        let (fast_segs, fast_mark, fast_mark_faint, supports_fast) =
            fast_segments_and_mark(pf, profile, fields, &effective_provider);
        projected.summary.supports_fast = supports_fast;
        set_form_row(
            &mut projected.form,
            FormField::Fast,
            fast_segs,
            fast_mark,
            fast_mark_faint,
        );
    }

    projected.strip = project_strip(
        input.selected,
        profile_model.as_ref(),
        profile_kind,
        fields,
        &projected.summary.effective_model_label,
        &effective_provider,
        switches_provider,
        projected.summary.effort_status,
        &strip_effort_value,
        projected.where_strip.clone(),
        &projected.open_text,
        mode_strip,
        projected.summary.supports_fast,
        projected.also_flag_count,
        input.active_field,
    );

    build_preview_warnings(&preview.warnings, input.setup.now(), false)
}

fn strip_argv_flag<'a>(argv: &'a [String], flag: &str) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(argv.len());
    let mut idx = 0;
    while idx < argv.len() {
        let arg = argv[idx].as_str();
        if arg == "--" {
            out.extend(argv[idx..].iter().map(String::as_str));
            break;
        }
        if arg == flag {
            idx += 2;
            continue;
        }
        if arg
            .strip_prefix(flag)
            .is_some_and(|rest| rest.starts_with('='))
        {
            idx += 1;
            continue;
        }
        out.push(arg);
        idx += 1;
    }
    out
}

fn argv_without_prompt(argv: &[String]) -> Vec<String> {
    strip_argv_flag(argv, "--prompt")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn argv_without_effort(argv: &[String]) -> Vec<&str> {
    strip_argv_flag(argv, "--effort")
}

fn apply_preview_resolving(
    input: &ResolveInput<'_>,
    profile: &Profile,
    fields: &ResolvedFields,
    previous: Option<&ResolutionPreview>,
    previous_effort_baseline: Option<&str>,
    resolving_slow: bool,
    projected: &mut ProjectedForm,
) -> (PreviewWarningsView, Option<StripWarning>) {
    let mut warnings_out = PreviewWarningsView::default();
    let mut strip_warn_out = None;

    if projected.summary.effort_status != EffortAuthority::None
        && projected.summary.baseline_effort.is_none()
        && let Some(baseline) = previous_effort_baseline
    {
        projected.summary.baseline_effort = Some(baseline.to_owned());
    }

    if let Some(prev) = previous {
        let prev_provider = prev.provider.as_str();
        if !prev_provider.is_empty()
            && fields.model.is_none()
            && fields.tier.is_none()
            && fields.harness.is_none()
        {
            projected.summary.effective_provider = prev_provider.to_owned();
            projected.summary.effective_brand_key = provider_brand_key(prev_provider);
        }
        let provider_for_format = if !prev_provider.is_empty() {
            prev_provider
        } else {
            projected.summary.effective_provider.as_str()
        };
        if let Some(pm) = &prev.mode
            && (fields.mode.is_none() || fields.mode == Some(pm.requested))
        {
            let has_mode_warn = prev
                .warnings
                .iter()
                .any(|w| w.row() == Some(WarningRow::Mode));
            let (mode_segs, mode_mark, mode_mark_faint, _) =
                mode_segments_and_mark(pm, fields, provider_for_format, has_mode_warn);
            set_form_row(
                &mut projected.form,
                FormField::Mode,
                mode_segs,
                mode_mark,
                mode_mark_faint,
            );
        }
        if let Some(pf) = &prev.fast
            && fields.fast.is_none()
        {
            let (fast_segs, fast_mark, fast_mark_faint, _) =
                fast_segments_and_mark(pf, profile, fields, provider_for_format);
            set_form_row(
                &mut projected.form,
                FormField::Fast,
                fast_segs,
                fast_mark,
                fast_mark_faint,
            );
        }
        if !resolving_slow {
            let has_acct_warn = prev
                .warnings
                .iter()
                .any(|w| w.row() == Some(WarningRow::Account));
            let (acct_segs, acct_mark) =
                account_segments_and_mark(prev.account.as_ref(), has_acct_warn);
            set_account_row(&mut projected.form, acct_segs, acct_mark, true);
        }
        let (warnings, strip_warn) =
            build_preview_warnings(&prev.warnings, input.setup.now(), true);
        warnings_out = warnings;
        strip_warn_out = strip_warn;
    }

    for row in &mut projected.form.rows {
        for seg in &mut row.segments {
            seg.tone = FormTone::Faint;
        }
        row.mark_faint = true;
    }

    if resolving_slow {
        set_account_row(
            &mut projected.form,
            vec![FormSegment::faint("resolving…")],
            None,
            true,
        );
    }

    (warnings_out, strip_warn_out)
}

fn project_form_and_strip(
    input: &ResolveInput<'_>,
    profile: &Profile,
    fields: &ResolvedFields,
    preview_outcome: Option<&PreviewOutcome>,
    preview_place: Option<WorktreeClass>,
    query_slots: QuerySlots,
    not_ready: bool,
) -> ProjectedForm {
    let catalog = &input.setup.catalog;
    let profile_model = profile.display_model(catalog);
    let profile_kind = profile.brand_key().unwrap_or(&profile.kind);

    let (model_label, model_differs) =
        model_label_and_differs(profile, catalog, fields.model.as_deref(), fields.tier);
    let resolved_provider = resolve_provider_and_fast(
        profile,
        catalog,
        fields.model.as_deref(),
        fields.tier,
        fields.harness.as_deref(),
    );
    let described_model = resolved_provider.described;
    let effective_provider = resolved_provider.provider;
    let switches_provider = resolved_provider.switches;
    let brand_key = resolved_provider.brand_key;
    let supports_fast = resolved_provider.supports_fast;

    let mut model_segs = Vec::new();
    if model_label.is_empty() {
        model_segs.push(FormSegment::muted("provider default"));
    } else {
        model_segs.push(FormSegment::body(&model_label));
    }
    if switches_provider && !effective_provider.is_empty() {
        model_segs.push(FormSegment::muted("  "));
        let arrow = format!("→ {effective_provider}");
        if let Some(key) = brand_key.as_deref() {
            model_segs.push(FormSegment::brand(arrow, key));
        } else {
            model_segs.push(FormSegment::muted(arrow));
        }
    }
    let model_mark = model_differs.then(|| {
        if profile_model.is_empty() {
            "← default".to_owned()
        } else {
            format!("← {profile_model}")
        }
    });

    let effort = project_effort(
        catalog,
        input.selected,
        profile,
        &query_slots,
        fields,
        described_model.as_ref(),
        preview_outcome,
        not_ready,
    );

    let baseline_where = input.opener_place.label.as_str();
    let has_channel_extra = extra_flag_value(&fields.extras, "--channel").is_some();
    let default_place = if fields.place.is_some() {
        DefaultPlace::Opener
    } else if has_channel_extra {
        DefaultPlace::Channel
    } else if (input.omit_opener_place && input.opener_place.place != Place::Root)
        || place_conflicts_with_extras(&input.opener_place.place, fields.existing, &fields.extras)
    {
        DefaultPlace::Root
    } else {
        DefaultPlace::Opener
    };
    let (where_segs, where_mark, where_strip, launch_place, launch_short_place) = project_where(
        input,
        default_place,
        baseline_where,
        fields.place.as_ref(),
        &fields.extras,
        preview_place,
    );

    let (open_text, open_is_default) = match fields.placement {
        Some(Placement::NewPane) => (open_pane_label(fields.bg, input.opener_split), false),
        None | Some(Placement::NewTab | Placement::SamePane) => {
            (open_tab_label(fields.bg).to_owned(), !fields.bg)
        }
    };
    let open_mark = (!open_is_default).then(|| "← new tab".to_owned());

    let (mode_segs, mode_mark, mode_strip) = match fields.mode.and_then(mode_display) {
        None => (vec![FormSegment::muted("profile default")], None, None),
        Some(meta) => {
            let seg = if meta.warn {
                FormSegment::warn(meta.label)
            } else {
                FormSegment::body(meta.label)
            };
            (vec![seg], Some("← default".to_owned()), Some(meta.label))
        }
    };

    let (fast_segs, fast_mark) = if !supports_fast {
        let msg = if !effective_provider.is_empty() && effective_provider != "command" {
            format!("not on {effective_provider}")
        } else {
            "not supported".to_owned()
        };
        (vec![FormSegment::muted(msg)], None)
    } else {
        match fields.fast {
            None => (vec![FormSegment::muted("profile default")], None),
            Some(true) => (
                vec![FormSegment::body("on")],
                (!profile.fast).then(|| "← default".to_owned()),
            ),
            Some(false) => (
                vec![FormSegment::body("off")],
                profile.fast.then(|| "← default".to_owned()),
            ),
        }
    };

    let (name_segs, name_mark) = match fields.name.as_deref() {
        Some(name) => (
            vec![FormSegment::body(name)],
            Some("← generated".to_owned()),
        ),
        None => (vec![FormSegment::muted("generated")], None),
    };

    let (prompt_segs, prompt_mark) = prompt_row_segments_and_mark(
        fields.prompt.as_deref(),
        "none",
        input.active_field == Some(FormField::Prompt),
    );

    let account_in_form = matches!(
        preview_outcome,
        Some(PreviewOutcome::Resolved(preview)) if preview.account.is_some()
    );
    let also_extras = extras_for_also(
        &fields.extras,
        default_place == DefaultPlace::Channel,
        account_in_form,
    );
    let mut also_tokens: Vec<String> = Vec::new();
    if fields.existing {
        also_tokens.push("--existing".to_owned());
    }
    also_tokens.extend(also_extras.iter().map(|tok| quote_word(tok)));
    if !fields.passthrough.is_empty() {
        also_tokens.push("--".to_owned());
        also_tokens.extend(fields.passthrough.iter().map(|tok| quote_word(tok)));
    }
    let also_flag_count = also_extras
        .iter()
        .filter(|tok| tok.starts_with('-'))
        .count()
        + usize::from(fields.existing)
        + usize::from(!fields.passthrough.is_empty());

    let mut rows = vec![
        FormRow {
            field: Some(FormField::Model),
            display: None,
            segments: model_segs,
            mark: model_mark,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Effort),
            display: None,
            segments: effort.segments,
            mark: effort.mark,
            mark_faint: effort.mark_faint,
        },
        FormRow {
            field: None,
            display: Some(DisplayRow::Account),
            segments: vec![FormSegment::muted("—")],
            mark: None,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Where),
            display: None,
            segments: where_segs,
            mark: where_mark,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Open),
            display: None,
            segments: vec![FormSegment::body(open_text.clone())],
            mark: open_mark,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Mode),
            display: None,
            segments: mode_segs,
            mark: mode_mark,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Fast),
            display: None,
            segments: fast_segs,
            mark: fast_mark,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Name),
            display: None,
            segments: name_segs,
            mark: name_mark,
            mark_faint: false,
        },
        FormRow {
            field: Some(FormField::Prompt),
            display: None,
            segments: prompt_segs,
            mark: prompt_mark,
            mark_faint: false,
        },
    ];
    if !also_tokens.is_empty() {
        rows.push(FormRow {
            field: None,
            display: Some(DisplayRow::Also),
            segments: vec![FormSegment::body(also_tokens.join(" "))],
            mark: None,
            mark_faint: false,
        });
    }

    let strip = project_strip(
        input.selected,
        profile_model.as_ref(),
        profile_kind,
        fields,
        &model_label,
        &effective_provider,
        switches_provider,
        effort.status,
        &effort.strip_value,
        where_strip.clone(),
        &open_text,
        mode_strip,
        supports_fast,
        also_flag_count,
        input.active_field,
    );

    let launch_summary = LaunchingSummary {
        profile: profile.name.clone(),
        model: (model_differs && !model_label.is_empty()).then(|| model_label.clone()),
        place: launch_place,
        short_place: launch_short_place,
        verb: LaunchingVerb::Launch,
        splits_pane: fields.placement == Some(Placement::NewPane),
    };

    let effective_effort = (effort.status != EffortAuthority::None
        && !effort.strip_value.is_empty())
    .then_some(effort.strip_value);

    let summary = DraftSummary {
        is_team: false,
        effective_model_label: model_label,
        described_model,
        effective_provider,
        effective_brand_key: brand_key,
        harness: fields.harness.clone(),
        effort_status: effort.status,
        effort: fields.effort.clone(),
        effective_effort,
        baseline_effort: effort.baseline,
        supports_fast,
        fast: fields.fast,
        mode: fields.mode,
        place: fields.place.clone(),
        default_place,
        has_channel_extra,
        placement: fields.placement,
        bg: fields.bg,
        name: fields.name.clone(),
        prompt: fields.prompt.clone(),
        has_explicit_tier: fields.tier.is_some(),
        query_slots,
    };

    ProjectedForm {
        form: NewFormView { rows },
        strip,
        where_strip,
        open_text,
        mode_strip,
        also_flag_count,
        launch_summary,
        summary,
    }
}

fn project_where(
    input: &ResolveInput<'_>,
    default_place: DefaultPlace,
    baseline_where: &str,
    explicit: Option<&OwnedPlace>,
    extras: &[String],
    preview_place: Option<WorktreeClass>,
) -> (Vec<FormSegment>, Option<String>, String, String, String) {
    let setup = input.setup;
    let opener_place = input.opener_place;
    let worktree_classes = input.worktree_classes;
    let mark_if_differs = || Some(format!("← {baseline_where}"));

    match explicit {
        None => {
            if let Some(channel) = extra_flag_value(extras, "--channel") {
                let stripped = channel.strip_prefix('#').unwrap_or(channel);
                let label = format!("#{stripped}");
                return (
                    vec![
                        FormSegment::body(&label),
                        FormSegment::muted("  "),
                        FormSegment::muted("channel"),
                    ],
                    mark_if_differs(),
                    label.clone(),
                    label.clone(),
                    label,
                );
            }
            if default_place == DefaultPlace::Root {
                let root_name = root_checkout_name(&setup.root);
                return (
                    vec![
                        FormSegment::body(&root_name),
                        FormSegment::muted("  "),
                        FormSegment::muted("root checkout"),
                    ],
                    mark_if_differs(),
                    root_name.clone(),
                    root_name.clone(),
                    root_name,
                );
            }
            let (place, short_place) = match &opener_place.place {
                Place::Cwd(path) => cwd_launch_place_labels(path),
                Place::Root | Place::Tree(_) => {
                    (opener_place.label.clone(), opener_place.label.clone())
                }
            };
            (
                vec![
                    FormSegment::body(&opener_place.label),
                    FormSegment::muted("  "),
                    FormSegment::muted("current checkout"),
                ],
                None,
                opener_place.label.clone(),
                place,
                short_place,
            )
        }
        Some(OwnedPlace::Worktree { name, from_trunk }) => {
            let resolved_class = cached_worktree_class(worktree_classes, name).or(preview_place);
            if name.is_empty() {
                let (place, short_place) = worktree_launch_place_labels("", true);
                (
                    vec![FormSegment::body("new worktree, name generated")],
                    mark_if_differs(),
                    "new worktree, name generated".to_owned(),
                    place,
                    short_place,
                )
            } else if resolved_class == Some(WorktreeClass::Unmanaged) {
                let (place, short_place) = worktree_launch_place_labels(name, false);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted("not managed"),
                    ],
                    mark_if_differs(),
                    format!("{name}, not managed"),
                    place,
                    short_place,
                )
            } else if let Some(existing) = setup.tree_for(name) {
                let same_as_opener =
                    matches!(&opener_place.place, Place::Tree(open) if open == &existing.name);
                let detail = if same_as_opener {
                    "current checkout"
                } else {
                    "worktree"
                };
                let (place, short_place) = worktree_launch_place_labels(name, false);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted(detail),
                    ],
                    (!same_as_opener).then(|| format!("← {baseline_where}")),
                    name.clone(),
                    place,
                    short_place,
                )
            } else if resolved_class == Some(WorktreeClass::Managed) {
                let same_as_opener =
                    matches!(&opener_place.place, Place::Tree(open) if open == name);
                let detail = if same_as_opener {
                    "current checkout"
                } else {
                    "worktree"
                };
                let (place, short_place) = worktree_launch_place_labels(name, false);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted(detail),
                    ],
                    (!same_as_opener).then(|| format!("← {baseline_where}")),
                    name.clone(),
                    place,
                    short_place,
                )
            } else if *from_trunk {
                let (place, short_place) = worktree_launch_place_labels(name, true);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted("new, from trunk"),
                    ],
                    mark_if_differs(),
                    format!("{name}, new"),
                    place,
                    short_place,
                )
            } else {
                let (place, short_place) = worktree_launch_place_labels(name, true);
                (
                    vec![
                        FormSegment::body(name),
                        FormSegment::muted("  "),
                        FormSegment::muted("new"),
                    ],
                    mark_if_differs(),
                    format!("{name}, new"),
                    place,
                    short_place,
                )
            }
        }
        Some(OwnedPlace::Cwd(path)) => {
            let resolved = resolve_cwd_path(path, &setup.root);
            let same_as_opener = match &opener_place.place {
                Place::Root => same_path(&resolved, &setup.root),
                Place::Cwd(open) => same_path(&resolved, open),
                Place::Tree(tree_name) => setup
                    .trees
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|tree| tree.name == *tree_name)
                    .is_some_and(|tree| same_path(&resolved, &tree.path)),
            };
            let is_root = same_path(&resolved, &setup.root);
            let (display, short) = if is_root {
                let root_name = root_checkout_name(&setup.root);
                (root_name.clone(), root_name)
            } else {
                cwd_launch_place_labels(path)
            };
            let detail = if same_as_opener {
                "current checkout"
            } else if is_root {
                "root checkout"
            } else {
                "directory"
            };
            (
                vec![
                    FormSegment::body(&display),
                    FormSegment::muted("  "),
                    FormSegment::muted(detail),
                ],
                (!same_as_opener).then(|| format!("← {baseline_where}")),
                display.clone(),
                display,
                short,
            )
        }
    }
}
