use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use rimz::agents::definition::PermissionMode;
use rimz::agents::{EffortAuthority, ModelCatalog, ModelEntry};
use rimz::config::tiers::ModelTier;
use rimz::config::{
    CombinationFields, CombinationKey, HarnessRefusal, HarnessTarget, HarnessTargetKind,
    HarnessTargetModel, MachineConfig,
};
use rimz::launcher::placement::Placement;
use rimz::store::snapshot::SidebarSnapshot;
use rimz::utils::suggest::nearest_name;
use rimz::{RuntimePaths, StatePaths};

use crate::cli::agents_cmd::draft::{
    DraftParse, DraftPlace, LaunchDraft, Pending, PreviewContext, Slot, quote_word, set_flag,
};
use crate::cli::render::render_harness_refusal;

use super::launch::{
    LaunchSetup, Place, PlaceOption, Profile, canonicalize_pin_key, fast_flag, fold_model_name,
    launch_args_for_combination, mode_display, model_label_and_differs, open_tab_label, place_args,
    place_flag_text, resolve_cwd_path, resolve_provider_and_fast, root_checkout_name, same_path,
    split_new_query,
};
use super::model::{Action, Effect, FooterCommand, PaletteState, SelectedNewRow, command_line};
use super::picker::FormField;

pub(super) const CANNOT_SPLIT_PANE_REASON: &str = "the palette cannot split a pane";

pub(super) fn new_pane_unavailable_notice() -> String {
    format!("{CANNOT_SPLIT_PANE_REASON}; run it in a shell or drop it for a new tab")
}

pub(super) fn open_picker_no_pane_info() -> String {
    format!("no pane offered: {CANNOT_SPLIT_PANE_REASON}")
}

pub(super) type DraftParser = Arc<dyn Fn(&str) -> DraftParse + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewOutcome {
    Resolved(Option<String>),
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewRequest {
    pub(super) query: String,
}

#[derive(Clone)]
pub(super) struct PreviewEnv {
    pub(super) machine: Arc<MachineConfig>,
    pub(super) project_root: PathBuf,
    pub(super) runtime_paths: RuntimePaths,
    pub(super) state_paths: StatePaths,
}

struct PreviewShared {
    pending: Option<PreviewRequest>,
    pin_queue: VecDeque<PreviewRequest>,
    in_flight: Option<String>,
    completed: Vec<(String, PreviewOutcome)>,
    snapshot: Option<Arc<SidebarSnapshot>>,
    shutdown: bool,
}

type PreviewRunner =
    Box<dyn FnMut(&PreviewRequest, Option<&SidebarSnapshot>) -> PreviewOutcome + Send>;

pub(super) struct PreviewWorker {
    shared: Arc<(Mutex<PreviewShared>, Condvar)>,
    runner: Option<PreviewRunner>,
    last_requested: Option<String>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PreviewWorker {
    pub(super) fn new() -> Self {
        Self::from_runner(None)
    }

    pub(super) fn set_env(&mut self, env: Arc<PreviewEnv>) {
        if self.handle.is_some() || self.runner.is_some() {
            return;
        }
        let mut effective_cache: Option<Option<rimz::config::effective::LaunchAgents>> = None;
        self.runner = Some(Box::new(move |req, snapshot| {
            let effective = effective_cache.get_or_insert_with(|| {
                rimz::config::effective::load(&env.machine, &env.project_root).ok()
            });
            let Some(effective) = effective.as_ref() else {
                return PreviewOutcome::Failed;
            };
            let DraftParse::Ready(draft) = LaunchDraft::parse(&req.query) else {
                return PreviewOutcome::Failed;
            };
            let lane = match draft.slots().place {
                Some(DraftPlace::Worktree { name, .. }) if !name.is_empty() => {
                    Some(rimz::ids::LaneName::dashed(name))
                }
                _ => None,
            };
            let ctx = PreviewContext {
                snapshot,
                machine: &env.machine,
                effective,
                room: Some((&env.runtime_paths, &env.state_paths)),
                lane: lane.as_ref(),
                cwd: &env.project_root,
                repo_root: None,
                now: jiff::Timestamp::now(),
            };
            match draft.preview(&ctx) {
                Ok(preview) => PreviewOutcome::Resolved(preview.effort),
                Err(_) => PreviewOutcome::Failed,
            }
        }));
    }

    #[cfg(test)]
    pub(super) fn with_runner(
        runner: impl Fn(&PreviewRequest) -> PreviewOutcome + Send + 'static,
    ) -> Self {
        Self::from_runner(Some(Box::new(move |req, _| runner(req))))
    }

    fn from_runner(runner: Option<PreviewRunner>) -> Self {
        let shared = Arc::new((
            Mutex::new(PreviewShared {
                pending: None,
                pin_queue: VecDeque::new(),
                in_flight: None,
                completed: Vec::new(),
                snapshot: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        Self {
            shared,
            runner,
            last_requested: None,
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
        let Some(mut runner) = self.runner.take() else {
            return false;
        };
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("rimz-palette-preview".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*shared;
                loop {
                    let (req, snapshot) = {
                        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                        loop {
                            if guard.shutdown {
                                return;
                            }
                            if let Some(req) =
                                guard.pending.take().or_else(|| guard.pin_queue.pop_front())
                            {
                                guard.in_flight = Some(req.query.clone());
                                break (req, guard.snapshot.clone());
                            }
                            guard = cvar.wait(guard).unwrap_or_else(|err| err.into_inner());
                        }
                    };
                    let outcome = runner(&req, snapshot.as_deref());
                    let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                    guard.in_flight = None;
                    guard.completed.push((req.query, outcome));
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

    pub(super) fn request(&mut self, req: PreviewRequest) {
        if self.last_requested.as_deref() == Some(req.query.as_str()) {
            return;
        }
        if !self.ensure_started() {
            return;
        }
        self.last_requested = Some(req.query.clone());
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.pin_queue.retain(|queued| queued.query != req.query);
        guard.pending = Some(req);
        cvar.notify_one();
    }

    pub(super) fn poll(&mut self, state: &mut PaletteState) -> bool {
        let completed = {
            let (lock, _) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            std::mem::take(&mut guard.completed)
        };
        let mut changed = false;
        for (query, outcome) in completed {
            changed |= state.apply_preview_result(query, outcome);
        }
        self.enqueue_pending_pins(state);
        changed
    }

    fn enqueue_pending_pins(&mut self, state: &PaletteState) {
        let mut queries = state.pending_pin_queries().peekable();
        if queries.peek().is_none() || !self.ensure_started() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        let mut pushed = false;
        for query in queries {
            let tracked = guard.in_flight.as_deref() == Some(query)
                || guard.pending.as_ref().is_some_and(|req| req.query == query)
                || guard.pin_queue.iter().any(|req| req.query == query)
                || guard.completed.iter().any(|(done, _)| done == query);
            if !tracked {
                guard.pin_queue.push_back(PreviewRequest {
                    query: query.to_owned(),
                });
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
        guard.in_flight.is_some()
            || guard.pending.is_some()
            || !guard.pin_queue.is_empty()
            || !guard.completed.is_empty()
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            guard.shutdown = true;
            guard.pending = None;
            guard.pin_queue.clear();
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
    Warn,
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

    fn warn(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Warn,
        }
    }

    fn brand(text: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: FormTone::Brand(kind.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormRow {
    pub(super) field: Option<FormField>,
    pub(super) segments: Vec<FormSegment>,
    pub(super) mark: Option<String>,
}

impl FormRow {
    pub(super) const fn label(&self) -> &'static str {
        match self.field {
            Some(field) => field.label(),
            None => "also",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NewFormView {
    pub(super) rows: Vec<FormRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchingSummary {
    pub(super) profile: String,
    pub(super) model: Option<String>,
    pub(super) place: String,
    pub(super) short_place: String,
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
        }
    }

    pub(super) fn footer_text(&self, short: bool) -> String {
        let place = if short {
            self.short_place.as_str()
        } else {
            self.place.as_str()
        };
        match &self.model {
            Some(model) => format!("launching {} on {model} in {place}…", self.profile),
            None => format!("launching {} in {place}…", self.profile),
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
    pub(super) footer: FooterCommand,
    pub(super) action: Option<Action>,
    pub(super) pin_key: Option<CombinationKey>,
    pub(super) block: Option<DraftBlock>,
    pub(super) warning: Option<String>,
    pub(super) preview_needed: Option<PreviewRequest>,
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

pub(super) struct ResolveInput<'a> {
    pub(super) setup: &'a LaunchSetup,
    pub(super) selected: &'a SelectedNewRow<'a>,
    pub(super) opener_place: &'a PlaceOption,
    pub(super) omit_opener_place: bool,
    pub(super) rest: &'a str,
    pub(super) preview_cache: &'a HashMap<String, PreviewOutcome>,
    pub(super) parser: Option<&'a DraftParser>,
    pub(super) active_field: Option<FormField>,
}

pub(super) fn resolve_new_draft(input: &ResolveInput<'_>) -> NewDraftView {
    let profile = input.selected.profile();
    let row_key = input.selected.row_key();

    let rest_trimmed = trim_unescaped_trailing_whitespace(input.rest);

    if rest_trimmed.is_empty() {
        let base_place = if input.omit_opener_place {
            &Place::Root
        } else {
            &input.opener_place.place
        };
        let base_args = launch_args_for_row(profile, row_key, base_place);
        let base_cmd = command_line(&base_args);
        let fields = ResolvedFields::from_row(row_key);
        let action = Action {
            args: base_args,
            effect: Effect::Launch,
        };
        let footer = FooterCommand {
            text: format!("$ {base_cmd}"),
            prompt: action.split_trailing_prompt(),
            enabled: true,
        };
        return build_ready_view(
            input,
            profile,
            &fields,
            QuerySlots::default(),
            action,
            footer,
            base_cmd,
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
                    let cmd_line = merged.command_line();
                    let fields = ResolvedFields::from_draft(&merged, &argv);
                    let action = Action {
                        args: argv,
                        effect: Effect::Launch,
                    };
                    let footer = FooterCommand {
                        text: format!("$ {cmd_line}"),
                        prompt: action.split_trailing_prompt(),
                        enabled: true,
                    };
                    build_ready_view(
                        input,
                        profile,
                        &fields,
                        query_slots,
                        action,
                        footer,
                        cmd_line,
                    )
                }
            }
        }
    }
}

fn trim_unescaped_trailing_whitespace(input: &str) -> &str {
    let mut end = input.len();
    while end > 0 {
        let Some((idx, ch)) = input[..end].char_indices().next_back() else {
            break;
        };
        if !ch.is_whitespace() {
            break;
        }
        let backslashes = input[..idx]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count();
        if backslashes % 2 == 1 {
            break;
        }
        end = idx;
    }
    &input[..end]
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

fn extras_for_also(extras: &[String], omit_channel: bool) -> Vec<&str> {
    if !omit_channel {
        return extras.iter().map(String::as_str).collect();
    }
    let mut kept = Vec::with_capacity(extras.len());
    let mut idx = 0;
    while idx < extras.len() {
        let tok = extras[idx].as_str();
        if tok == "--channel" {
            idx += if idx + 1 < extras.len() { 2 } else { 1 };
            continue;
        }
        if tok
            .strip_prefix("--channel")
            .is_some_and(|tail| tail.starts_with('='))
        {
            idx += 1;
            continue;
        }
        kept.push(tok);
        idx += 1;
    }
    kept
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShellToken {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) text: String,
    pub(super) unclosed: bool,
}

pub(super) fn split_shell_tokens(input: &str) -> Vec<ShellToken> {
    enum State {
        Unquoted,
        SingleQuote,
        DoubleQuote,
        AnsiCQuote,
    }

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut start: Option<usize> = None;
    let mut end = 0;
    let mut state = State::Unquoted;
    let mut chars = input.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        match state {
            State::Unquoted => match ch {
                ' ' | '\t' | '\n' | '\r' => {
                    if let Some(tok_start) = start.take() {
                        tokens.push(ShellToken {
                            start: tok_start,
                            end,
                            text: std::mem::take(&mut current),
                            unclosed: false,
                        });
                    }
                }
                '\'' => {
                    start.get_or_insert(idx);
                    end = idx + 1;
                    state = State::SingleQuote;
                }
                '"' => {
                    start.get_or_insert(idx);
                    end = idx + 1;
                    state = State::DoubleQuote;
                }
                '$' if chars.peek().is_some_and(|&(_, next)| next == '\'') => {
                    if let Some((quote_idx, _)) = chars.next() {
                        start.get_or_insert(idx);
                        end = quote_idx + 1;
                        state = State::AnsiCQuote;
                    }
                }
                '\\' => match chars.next() {
                    Some((nl_idx, '\n')) => {
                        if start.is_some() {
                            end = nl_idx + 1;
                        }
                    }
                    Some((esc_idx, escaped)) => {
                        start.get_or_insert(idx);
                        end = esc_idx + escaped.len_utf8();
                        current.push(escaped);
                    }
                    None => {
                        tokens.push(ShellToken {
                            start: start.unwrap_or(idx),
                            end: input.len(),
                            text: current,
                            unclosed: true,
                        });
                        return tokens;
                    }
                },
                other => {
                    start.get_or_insert(idx);
                    end = idx + other.len_utf8();
                    current.push(other);
                }
            },
            State::SingleQuote => {
                end = idx + ch.len_utf8();
                if ch == '\'' {
                    state = State::Unquoted;
                } else {
                    current.push(ch);
                }
            }
            State::DoubleQuote => match ch {
                '"' => {
                    end = idx + 1;
                    state = State::Unquoted;
                }
                '\\' => match chars.next() {
                    Some((nl_idx, '\n')) => {
                        end = nl_idx + 1;
                    }
                    Some((esc_idx, escaped @ ('"' | '\\' | '$' | '`'))) => {
                        end = esc_idx + escaped.len_utf8();
                        current.push(escaped);
                    }
                    Some((esc_idx, other)) => {
                        end = esc_idx + other.len_utf8();
                        current.push('\\');
                        current.push(other);
                    }
                    None => break,
                },
                other => {
                    end = idx + other.len_utf8();
                    current.push(other);
                }
            },
            State::AnsiCQuote => match ch {
                '\'' => {
                    end = idx + 1;
                    state = State::Unquoted;
                }
                '\\' => match chars.next() {
                    Some((esc_idx, escaped)) => {
                        end = esc_idx + escaped.len_utf8();
                        match escaped {
                            'n' => current.push('\n'),
                            'r' => current.push('\r'),
                            't' => current.push('\t'),
                            '\\' => current.push('\\'),
                            '\'' => current.push('\''),
                            '"' => current.push('"'),
                            other => {
                                current.push('\\');
                                current.push(other);
                            }
                        }
                    }
                    None => break,
                },
                other => {
                    end = idx + other.len_utf8();
                    current.push(other);
                }
            },
        }
    }

    if let Some(tok_start) = start {
        let unclosed = !matches!(state, State::Unquoted);
        tokens.push(ShellToken {
            start: tok_start,
            end: if unclosed { input.len() } else { end },
            text: current,
            unclosed,
        });
    }

    tokens
}

pub(super) fn strip_long_flag_value(raw: &str, flag: &str) -> (String, bool) {
    let (filter, rest) = split_new_query(raw);
    let tokens = split_shell_tokens(rest);
    let mut kept: Vec<&str> = Vec::with_capacity(tokens.len());
    let mut removed = false;
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok.text == "--" {
            for rem in &tokens[idx..] {
                kept.push(&rest[rem.start..rem.end]);
            }
            break;
        }
        if matches!(tok.text.as_str(), "--prompt" | "-n" | "--name") && idx + 1 < tokens.len() {
            kept.push(&rest[tok.start..tok.end]);
            let val = &tokens[idx + 1];
            kept.push(&rest[val.start..val.end]);
            idx += 2;
            continue;
        }
        if tok.text == flag {
            removed = true;
            if idx + 1 < tokens.len() && tokens[idx + 1].text != "--" {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }
        if tok
            .text
            .strip_prefix(flag)
            .is_some_and(|tail| tail.starts_with('='))
        {
            removed = true;
            idx += 1;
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

fn place_conflicts_with_extras(place: &Place, extras: &[String]) -> bool {
    match place {
        Place::Root => false,
        Place::Tree(_) => has_extra_flag(extras, "--channel"),
        Place::Cwd(_) => has_extra_flag(extras, "--existing"),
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
    let tokens = split_shell_tokens(rest_trimmed);
    let (mut fields, query_slots, recovered_end) = if let Some((fields, slots)) = typed_fallback {
        (fields, slots, rest_trimmed.len())
    } else {
        let mut recovered = None;
        let mut attempts = 0usize;
        for cut in (1..tokens.len()).rev() {
            let boundary = &tokens[cut];
            if cut + 1 != tokens.len() && !boundary.unclosed && !boundary.text.starts_with('-') {
                continue;
            }
            if attempts >= 4 {
                break;
            }
            attempts += 1;
            let prefix_end = tokens[cut - 1].end;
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

    extract_text_flag_values(&tokens, recovered_end, &mut fields);
    (fields, query_slots)
}

fn extract_text_flag_values(tokens: &[ShellToken], min_start: usize, fields: &mut ResolvedFields) {
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok.text == "--" {
            break;
        }
        if tok.start < min_start {
            idx += 1;
            continue;
        }
        if tok.unclosed {
            break;
        }
        if matches!(tok.text.as_str(), "-n" | "--name") {
            if let Some(val) = tokens.get(idx + 1)
                && !val.unclosed
                && val.text != "--"
            {
                fields.name = Some(val.text.clone());
                idx += 2;
                continue;
            }
        } else if let Some(val) = tok
            .text
            .strip_prefix("--name=")
            .or_else(|| tok.text.strip_prefix("-n="))
        {
            fields.name = Some(val.to_owned());
        } else if tok.text == "--prompt" {
            if let Some(val) = tokens.get(idx + 1)
                && !val.unclosed
                && val.text != "--"
            {
                fields.prompt = Some(val.text.clone());
                idx += 2;
                continue;
            }
        } else if let Some(val) = tok.text.strip_prefix("--prompt=") {
            fields.prompt = Some(val.to_owned());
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
    let projected = project_form_and_strip(input, profile, &base_fields, None, query_slots);
    NewDraftView {
        form: projected.form,
        strip: projected.strip,
        footer: FooterCommand {
            text: format!(
                "$ rimz agents launch {} {rest_trimmed}",
                quote_word(&profile.name)
            ),
            prompt: None,
            enabled: false,
        },
        action: None,
        pin_key: None,
        block: Some(block),
        warning: None,
        preview_needed: None,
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
    cmd_line: String,
) -> NewDraftView {
    let block = validate_blocking(input, fields, &action.args);
    let preview_query = if fields.effort.is_some() {
        set_flag(&cmd_line, Slot::Effort, None)
    } else {
        cmd_line
    };
    let preview_outcome = input.preview_cache.get(&preview_query);
    let projected = project_form_and_strip(input, profile, fields, preview_outcome, query_slots);

    if let Some(block) = block {
        footer.enabled = false;
        return NewDraftView {
            form: projected.form,
            strip: projected.strip,
            footer,
            action: None,
            pin_key: None,
            block: Some(block),
            warning: None,
            preview_needed: None,
            launch_summary: projected.launch_summary,
            summary: projected.summary,
        };
    }

    let warning = compute_warning(
        &input.setup.catalog,
        fields,
        &projected.summary.effective_model_label,
        projected.summary.described_model.as_ref(),
        &projected.summary.effective_provider,
        projected.summary.supports_fast,
    );
    let pin_key = fields
        .combination_key(&profile.name)
        .map(|key| canonicalize_pin_key(&key, profile, &input.setup.catalog));
    let preview_needed =
        (projected.needs_preview && preview_outcome.is_none()).then_some(PreviewRequest {
            query: preview_query,
        });

    NewDraftView {
        form: projected.form,
        strip: projected.strip,
        footer,
        action: Some(action),
        pin_key,
        block: None,
        warning,
        preview_needed,
        launch_summary: projected.launch_summary,
        summary: projected.summary,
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
        && !place_conflicts_with_extras(opener_place, slots.extras)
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

fn validate_blocking(
    input: &ResolveInput<'_>,
    fields: &ResolvedFields,
    args: &[String],
) -> Option<DraftBlock> {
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

    if fields.placement == Some(Placement::NewPane) {
        return Some(DraftBlock::Error {
            notice: new_pane_unavailable_notice(),
            hint: "fix the flag to launch",
        });
    }

    if let Some(harness) = fields
        .harness
        .as_deref()
        .and_then(rimz::agents::find_runtime)
    {
        let profile = input.selected.profile();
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

    if args.iter().any(|arg| arg.contains('\0')) {
        return Some(DraftBlock::Error {
            notice: "null byte cannot be passed to a launch".to_owned(),
            hint: "fix the flag to launch",
        });
    }

    None
}

fn compute_warning(
    catalog: &ModelCatalog,
    fields: &ResolvedFields,
    effective_model_label: &str,
    described_model: Option<&ModelEntry>,
    effective_provider: &str,
    supports_fast: bool,
) -> Option<String> {
    if let Some(raw_model) = fields.model.as_deref()
        && catalog.entry_for(raw_model).is_none()
    {
        let suggestion = nearest_catalog_model(catalog, raw_model);
        return Some(match suggestion {
            Some(suggested) => format!(
                "{raw_model} is not a model RimZ knows: did you mean {suggested}? Enter launches it as written"
            ),
            None => {
                format!("{raw_model} is not a model RimZ knows; Enter launches it as written")
            }
        });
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
    let candidates = catalog.entries().iter().flat_map(|entry| {
        std::iter::once(entry.name.as_str())
            .chain(entry.id.as_deref())
            .chain(entry.aliases.iter().map(String::as_str))
    });
    nearest_name(raw, candidates).map(|matched| fold_model_name(catalog, matched))
}

struct ProjectedForm {
    form: NewFormView,
    strip: String,
    needs_preview: bool,
    launch_summary: LaunchingSummary,
    summary: DraftSummary,
}

struct ProjectedEffort {
    status: EffortAuthority,
    baseline: Option<String>,
    segments: Vec<FormSegment>,
    mark: Option<String>,
    strip_value: String,
    needs_preview: bool,
}

fn project_effort(
    catalog: &ModelCatalog,
    profile: &Profile,
    row_key: Option<&CombinationKey>,
    overrides_model: bool,
    fields: &ResolvedFields,
    described_model: Option<&ModelEntry>,
    preview_outcome: Option<&PreviewOutcome>,
) -> ProjectedEffort {
    let model_is_profiles_own = fields.tier.is_none()
        && fields.harness.is_none()
        && (fields.model.is_none()
            || (!profile.model.is_empty()
                && fields.model.as_deref().is_some_and(|explicit| {
                    fold_model_name(catalog, explicit) == fold_model_name(catalog, &profile.model)
                })));

    let status = described_model.map_or(EffortAuthority::Unchecked, |d| d.effort.status);
    let mut needs_preview = false;
    let baseline = if status == EffortAuthority::None {
        None
    } else if !overrides_model && let Some(row_eff) = row_key.and_then(|key| key.effort()) {
        Some(row_eff.to_owned())
    } else if model_is_profiles_own && !profile.effort.is_empty() {
        Some(profile.effort.clone())
    } else {
        needs_preview = true;
        match preview_outcome {
            Some(PreviewOutcome::Resolved(opt)) => opt.clone(),
            Some(PreviewOutcome::Failed) | None => None,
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

    let (segments, mark, strip_value) = if status == EffortAuthority::None {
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
        needs_preview = true;
        match preview_outcome {
            Some(PreviewOutcome::Resolved(Some(resolved))) => {
                let mark = (!model_is_profiles_own)
                    .then(|| override_mark(resolved))
                    .flatten();
                (vec![FormSegment::body(resolved)], mark, resolved.clone())
            }
            Some(PreviewOutcome::Resolved(None)) => (
                vec![FormSegment::muted("provider default")],
                None,
                String::new(),
            ),
            Some(PreviewOutcome::Failed) | None => {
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
        strip_value,
        needs_preview,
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

fn project_form_and_strip(
    input: &ResolveInput<'_>,
    profile: &Profile,
    fields: &ResolvedFields,
    preview_outcome: Option<&PreviewOutcome>,
    query_slots: QuerySlots,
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
        profile,
        input.selected.row_key(),
        query_slots.overrides_model,
        fields,
        described_model.as_ref(),
        preview_outcome,
    );

    let baseline_where = input.opener_place.label.as_str();
    let has_channel_extra = extra_flag_value(&fields.extras, "--channel").is_some();
    let default_place = if fields.place.is_some() {
        DefaultPlace::Opener
    } else if has_channel_extra {
        DefaultPlace::Channel
    } else if (input.omit_opener_place && input.opener_place.place != Place::Root)
        || place_conflicts_with_extras(&input.opener_place.place, &fields.extras)
    {
        DefaultPlace::Root
    } else {
        DefaultPlace::Opener
    };
    let (where_segs, where_mark, where_strip, launch_place, launch_short_place) = project_where(
        input.setup,
        input.opener_place,
        default_place,
        baseline_where,
        fields.place.as_ref(),
        &fields.extras,
    );

    let (open_text, open_is_default) = match fields.placement {
        Some(Placement::NewPane) => (
            if fields.bg {
                "new pane, stay here"
            } else {
                "new pane"
            },
            false,
        ),
        None | Some(Placement::NewTab | Placement::SamePane) => {
            (open_tab_label(fields.bg), !fields.bg)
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

    let prompt_segs = match fields.prompt.as_deref() {
        Some(prompt) => vec![FormSegment::body(prompt)],
        None => vec![FormSegment::muted("none")],
    };

    let also_extras = extras_for_also(&fields.extras, default_place == DefaultPlace::Channel);
    let mut also_tokens: Vec<String> = also_extras.iter().map(|tok| quote_word(tok)).collect();
    if !fields.passthrough.is_empty() {
        also_tokens.push("--".to_owned());
        also_tokens.extend(fields.passthrough.iter().map(|tok| quote_word(tok)));
    }
    let also_flag_count = also_extras
        .iter()
        .filter(|tok| tok.starts_with('-'))
        .count()
        + usize::from(!fields.passthrough.is_empty());

    let mut rows = vec![
        FormRow {
            field: Some(FormField::Model),
            segments: model_segs,
            mark: model_mark,
        },
        FormRow {
            field: Some(FormField::Effort),
            segments: effort.segments,
            mark: effort.mark,
        },
        FormRow {
            field: Some(FormField::Where),
            segments: where_segs,
            mark: where_mark,
        },
        FormRow {
            field: Some(FormField::Open),
            segments: vec![FormSegment::body(open_text)],
            mark: open_mark,
        },
        FormRow {
            field: Some(FormField::Mode),
            segments: mode_segs,
            mark: mode_mark,
        },
        FormRow {
            field: Some(FormField::Fast),
            segments: fast_segs,
            mark: fast_mark,
        },
        FormRow {
            field: Some(FormField::Name),
            segments: name_segs,
            mark: name_mark,
        },
        FormRow {
            field: Some(FormField::Prompt),
            segments: prompt_segs,
            mark: None,
        },
    ];
    if !also_tokens.is_empty() {
        rows.push(FormRow {
            field: None,
            segments: vec![FormSegment::body(also_tokens.join(" "))],
            mark: None,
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
        where_strip,
        open_text,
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
    };

    let effective_effort = (effort.status != EffortAuthority::None
        && !effort.strip_value.is_empty())
    .then_some(effort.strip_value);

    let summary = DraftSummary {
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
        needs_preview: effort.needs_preview,
        launch_summary,
        summary,
    }
}

fn project_where(
    setup: &LaunchSetup,
    opener_place: &PlaceOption,
    default_place: DefaultPlace,
    baseline_where: &str,
    explicit: Option<&OwnedPlace>,
    extras: &[String],
) -> (Vec<FormSegment>, Option<String>, String, String, String) {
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
            if name.is_empty() {
                let (place, short_place) = worktree_launch_place_labels("", true);
                (
                    vec![FormSegment::body("new worktree, name generated")],
                    mark_if_differs(),
                    "new worktree, name generated".to_owned(),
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
