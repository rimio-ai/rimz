//! New-mode launch draft resolution, form and strip projection, semantic validation, and the
//! off-thread effort preview worker.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use rimz::agents::definition::{FastSwitch, PermissionMode};
use rimz::agents::{EffortAuthority, ModelCatalog, ModelEntry, find_definition, find_runtime};
use rimz::config::tiers::ModelTier;
use rimz::config::{CombinationFields, CombinationKey, MachineConfig};
use rimz::launcher::placement::Placement;
use rimz::store::snapshot::SidebarSnapshot;
use rimz::utils::path::normalize_path_lexical;
use rimz::utils::suggest::nearest_name;
use rimz::{RuntimePaths, StatePaths};

use crate::cli::agents_cmd::draft::{
    DraftParse, DraftPlace, LaunchDraft, Pending, PreviewContext, Slot, quote_word, set_flag,
};

use super::launch::{
    LaunchSetup, Place, PlaceOption, Profile, canonicalize_pin_key, fold_model_name,
    launch_args_for_combination,
};
use super::model::{Action, Effect, FooterCommand, PaletteState, SelectedNewRow};
use super::picker::FormField;

const NEW_PANE_NO_OPENER: &str = "--new-pane needs the pane the palette was opened from, and it does not know it here; drop it to open a new tab";

/// Injectable parser hook (`LaunchDraft::parse` in production; a counting double in tests).
pub(super) type DraftParser = Arc<dyn Fn(&str) -> DraftParse + Send + Sync>;

/// Cached outcome of one `LaunchDraft::preview` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewOutcome {
    /// Preview succeeded and returned this resolved effort (`None` when the provider default
    /// applies with no explicit effort).
    Resolved(Option<String>),
    /// Preview returned an error; cached to avoid spinning retries while keeping the muted
    /// catalog default on screen.
    Failed,
}

/// One request sent to the background effort preview worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewRequest {
    pub(super) key: String,
    pub(super) query: String,
}

/// Result returned by the background effort preview worker for one draft key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewResult {
    pub(super) key: String,
    pub(super) effort: Option<String>,
    pub(super) ok: bool,
}

/// Already-loaded environment passed from the launch loader to the lazy effort preview worker.
#[derive(Clone)]
pub(super) struct PreviewEnv {
    pub(super) machine: Arc<MachineConfig>,
    pub(super) project_root: PathBuf,
    pub(super) runtime_paths: RuntimePaths,
    pub(super) state_paths: StatePaths,
}

struct PreviewShared {
    pending: Option<PreviewRequest>,
    in_flight: bool,
    completed: Vec<PreviewResult>,
    snapshot: Option<Arc<SidebarSnapshot>>,
    shutdown: bool,
}

type PreviewRunner =
    Box<dyn FnMut(&PreviewRequest, Option<&SidebarSnapshot>) -> PreviewResult + Send>;

/// Single-threaded worker running at most one `LaunchDraft::preview` call at a time. Rapid
/// updates overwrite the pending slot so intermediate drafts drop and the latest draft wins.
pub(super) struct PreviewWorker {
    shared: Arc<(Mutex<PreviewShared>, Condvar)>,
    runner: Option<PreviewRunner>,
    started: bool,
    last_requested: Option<String>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PreviewWorker {
    pub(super) fn new() -> Self {
        Self::from_runner(None)
    }

    pub(super) fn set_env(&mut self, env: Arc<PreviewEnv>) {
        if self.started || self.runner.is_some() {
            return;
        }
        let mut effective_cache: Option<Option<rimz::config::effective::LaunchAgents>> = None;
        self.runner = Some(Box::new(move |req, snapshot| {
            let effective = effective_cache.get_or_insert_with(|| {
                rimz::config::effective::load(&env.machine, &env.project_root).ok()
            });
            let Some(effective) = effective.as_ref() else {
                return PreviewResult {
                    key: req.key.clone(),
                    effort: None,
                    ok: false,
                };
            };
            let DraftParse::Ready(draft) = LaunchDraft::parse(&req.query) else {
                return PreviewResult {
                    key: req.key.clone(),
                    effort: None,
                    ok: false,
                };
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
            };
            match draft.preview(&ctx) {
                Ok(preview) => PreviewResult {
                    key: req.key.clone(),
                    effort: preview.effort,
                    ok: true,
                },
                Err(_) => PreviewResult {
                    key: req.key.clone(),
                    effort: None,
                    ok: false,
                },
            }
        }));
    }

    #[cfg(test)]
    pub(super) fn with_runner(
        runner: impl Fn(&PreviewRequest) -> PreviewResult + Send + 'static,
    ) -> Self {
        Self::from_runner(Some(Box::new(move |req, _| runner(req))))
    }

    fn from_runner(runner: Option<PreviewRunner>) -> Self {
        let shared = Arc::new((
            Mutex::new(PreviewShared {
                pending: None,
                in_flight: false,
                completed: Vec::new(),
                snapshot: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        Self {
            shared,
            runner,
            started: false,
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
        if self.started {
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
                            if let Some(req) = guard.pending.take() {
                                guard.in_flight = true;
                                break (req, guard.snapshot.clone());
                            }
                            guard = cvar.wait(guard).unwrap_or_else(|err| err.into_inner());
                        }
                    };
                    let result = runner(&req, snapshot.as_deref());
                    let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
                    guard.in_flight = false;
                    guard.completed.push(result);
                }
            }) {
            Ok(handle) => {
                self.started = true;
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
        if self.last_requested.as_deref() == Some(req.key.as_str()) {
            return;
        }
        if !self.ensure_started() {
            return;
        }
        self.last_requested = Some(req.key.clone());
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.pending = Some(req);
        cvar.notify_one();
    }

    pub(super) fn poll(&mut self, state: &mut PaletteState) -> bool {
        let completed = {
            let (lock, _) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            if guard.completed.is_empty() {
                return false;
            }
            std::mem::take(&mut guard.completed)
        };
        let mut changed = false;
        for result in completed {
            changed |= state.apply_preview_result(result);
        }
        changed
    }

    pub(super) fn is_busy(&self) -> bool {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        guard.in_flight || guard.pending.is_some()
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(|err| err.into_inner());
            guard.shutdown = true;
            guard.pending = None;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Reason Enter is blocked or inert on the current New-mode draft.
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

/// Semantic style token for a segment inside a form value (resolved to `PaletteTheme` on draw).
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
    pub(super) label: &'static str,
    pub(super) segments: Vec<FormSegment>,
    pub(super) mark: Option<String>,
}

/// Derived 8- or 9-row form (`also` present only when non-empty).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NewFormView {
    pub(super) rows: Vec<FormRow>,
}

/// Compact summary shown in the Launching footer (`launching <profile> [on <model>] in <place>…`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LaunchingSummary {
    pub(super) profile: String,
    pub(super) model: Option<String>,
    pub(super) place: String,
    pub(super) short_place: String,
}

impl LaunchingSummary {
    pub(super) fn from_draft(draft: &LaunchDraft, root_name: &str) -> Self {
        let slots = draft.slots();
        let model = slots
            .model
            .map(str::to_owned)
            .or_else(|| slots.tier.map(|tier| format!("tier {tier}")));
        let (place, short_place) = match slots.place {
            None => (root_name.to_owned(), root_name.to_owned()),
            Some(DraftPlace::Worktree { name, from_trunk }) => {
                if name.is_empty() {
                    ("new worktree".to_owned(), "new worktree".to_owned())
                } else if from_trunk {
                    (format!("new worktree {name}"), name.to_owned())
                } else {
                    (name.to_owned(), name.to_owned())
                }
            }
            Some(DraftPlace::Cwd(path)) => {
                let full = path.display().to_string();
                let short = short_cwd_label(path, &full);
                (full, short)
            }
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

fn short_cwd_label(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

/// Explicit flag slots present in the typed query before merging row/opener defaults, used by
/// pickers for rule 6.1.4 removals (`--tier`, `--effort`, `--fast`, `--cwd`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct QuerySlots {
    pub(super) tier: Option<ModelTier>,
    pub(super) effort: Option<String>,
    pub(super) fast: Option<bool>,
    pub(super) place_is_cwd: bool,
}

/// Resolved field values for one New-mode draft, shared between form projection and pickers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftSummary {
    pub(super) effective_model_label: String,
    pub(super) described_model: Option<ModelEntry>,
    pub(super) effective_provider: String,
    pub(super) effort_status: EffortAuthority,
    pub(super) effective_effort: Option<String>,
    pub(super) baseline_effort: Option<String>,
    pub(super) supports_fast: bool,
    pub(super) fast: Option<bool>,
    pub(super) mode: Option<PermissionMode>,
    pub(super) place: Option<OwnedPlace>,
    pub(super) placement: Option<Placement>,
    pub(super) bg: bool,
    pub(super) name: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) has_explicit_tier: bool,
    pub(super) query_slots: QuerySlots,
}

/// Everything derived from `(selected row, query, preview_cache)` for one New-mode frame or key.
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

/// Owned representation of the merged launch fields used to project the form, strip, and
/// warnings identically for both the empty-rest fast path and a parsed `LaunchDraft`.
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
        match key {
            Some(key) => Self {
                model: key.model().map(str::to_owned),
                tier: key.tier(),
                harness: key.harness().map(str::to_owned),
                effort: key.effort().map(str::to_owned),
                fast: key.fast(),
                mode: key.mode(),
                place: None,
                placement: None,
                bg: false,
                name: None,
                prompt: None,
                extras: Vec::new(),
                passthrough: Vec::new(),
            },
            None => Self {
                model: None,
                tier: None,
                harness: None,
                effort: None,
                fast: None,
                mode: None,
                place: None,
                placement: None,
                bg: false,
                name: None,
                prompt: None,
                extras: Vec::new(),
                passthrough: Vec::new(),
            },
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
            harness: slots.harness.map(|rt| rt.kind().to_owned()),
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

/// Inputs from `PaletteState` needed to resolve the selected New-mode row against `rest`.
pub(super) struct ResolveInput<'a> {
    pub(super) setup: &'a LaunchSetup,
    pub(super) selected: &'a SelectedNewRow<'a>,
    pub(super) opener_place: &'a PlaceOption,
    pub(super) opener_known: bool,
    pub(super) opener_label: Option<&'a str>,
    pub(super) rest: &'a str,
    pub(super) preview_cache: &'a HashMap<String, PreviewOutcome>,
    pub(super) parser: Option<&'a DraftParser>,
    pub(super) active_field: Option<FormField>,
}

/// Derives the complete New-mode view (form, strip, footer, notices, action, pin key, and
/// preview request) from the selected row and unparsed `rest`.
///
/// When `rest` is empty, no parser is invoked (round2b §2.6).
pub(super) fn resolve_new_draft(input: &ResolveInput<'_>) -> NewDraftView {
    let profile = match input.selected {
        SelectedNewRow::Recent { profile, .. } | SelectedNewRow::Profile(profile) => *profile,
    };
    let row_key = match input.selected {
        SelectedNewRow::Recent { row, .. } => Some(&row.key),
        SelectedNewRow::Profile(_) => None,
    };

    let base_args = launch_args_for_row(profile, row_key, &input.opener_place.place);
    let base_cmd = format_command_line(&base_args);
    let rest_trimmed = input.rest.trim_end();

    if rest_trimmed.is_empty() {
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
        DraftParse::Pending(pending) => {
            let hint = match pending {
                Pending::Value(flag) => format!("finish {flag}"),
                Pending::Flag(_) => "finish the flag".to_owned(),
                Pending::Quote => "close the quote".to_owned(),
            };
            build_blocked_parse_view(
                input,
                profile,
                row_key,
                &base_cmd,
                rest_trimmed,
                DraftBlock::Pending { hint },
            )
        }
        DraftParse::Error(message) => build_blocked_parse_view(
            input,
            profile,
            row_key,
            &base_cmd,
            rest_trimmed,
            DraftBlock::Error {
                notice: message,
                hint: "fix the flag to launch",
            },
        ),
        DraftParse::Ready(typed_draft) => {
            let typed_slots = typed_draft.slots();
            let query_slots = QuerySlots {
                tier: typed_slots.tier,
                effort: typed_slots.effort.map(str::to_owned),
                fast: typed_slots.fast,
                place_is_cwd: matches!(typed_slots.place, Some(DraftPlace::Cwd(_))),
            };
            let merged = merge_with_row_and_opener(
                typed_draft,
                &parse_input,
                row_key,
                &input.opener_place.place,
                input.parser,
            );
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
    match place {
        Place::Root => {}
        Place::Tree(name) => {
            if name.starts_with('-') {
                args.push(format!("--worktree={name}"));
            } else {
                args.extend(["-w".to_owned(), name.clone()]);
            }
        }
        Place::Cwd(path) => {
            let text = path.display().to_string();
            if text.starts_with('-') {
                args.push(format!("--cwd={text}"));
            } else {
                args.extend(["--cwd".to_owned(), text]);
            }
        }
        Place::New => {
            args.push("-w".to_owned());
            args.push("--from-trunk".to_owned());
        }
    }
    args
}

fn build_blocked_parse_view(
    input: &ResolveInput<'_>,
    profile: &Profile,
    row_key: Option<&CombinationKey>,
    base_cmd: &str,
    rest_trimmed: &str,
    block: DraftBlock,
) -> NewDraftView {
    let base_fields = ResolvedFields::from_row(row_key);
    let projected =
        project_form_and_strip(input, profile, &base_fields, None, QuerySlots::default());
    NewDraftView {
        form: projected.form,
        strip: projected.strip,
        footer: FooterCommand {
            text: format!("$ {base_cmd} {rest_trimmed}"),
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
    let block = validate_blocking(input, fields);
    let preview_outcome = input.preview_cache.get(&cmd_line);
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
        (projected.needs_preview && preview_outcome.is_none()).then(|| PreviewRequest {
            key: cmd_line.clone(),
            query: cmd_line,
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

/// Applies missing inherited fields from the selected recent row and opener checkout via
/// `draft::set_flag` so the final `LaunchDraft` remains the single canonical source of `argv`,
/// `command_line`, and `slots`.
fn merge_with_row_and_opener(
    typed: LaunchDraft,
    parse_input: &str,
    row_key: Option<&CombinationKey>,
    opener_place: &Place,
    parser: Option<&DraftParser>,
) -> LaunchDraft {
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
        }
        if slots.harness.is_none()
            && let Some(harness) = row_key.harness()
        {
            query = set_flag(&query, Slot::Harness, Some(harness));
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
            let flag = if fast { "--fast" } else { "--no-fast" };
            query = set_flag(&query, Slot::Fast, Some(flag));
            dirty = true;
        }
        if slots.mode.is_none()
            && let Some(mode) = row_key.mode()
            && let Some(flag) = permission_mode_flag(mode)
        {
            query = set_flag(&query, Slot::Mode, Some(flag));
            dirty = true;
        }
    }
    if slots.place.is_none()
        && let Some(place_flag) = place_flag_text(opener_place)
    {
        query = set_flag(&query, Slot::Place, Some(&place_flag));
        dirty = true;
    }

    if !dirty {
        return typed;
    }
    let reparsed = match parser {
        Some(parser) => parser(&query),
        None => LaunchDraft::parse(&query),
    };
    match reparsed {
        DraftParse::Ready(merged) => merged,
        DraftParse::Pending(_) | DraftParse::Error(_) => typed,
    }
}

pub(super) fn permission_mode_flag(mode: PermissionMode) -> Option<&'static str> {
    match mode {
        PermissionMode::Ask => Some("--ask"),
        PermissionMode::AutoApprove => Some("--auto-approve"),
        PermissionMode::Yolo => Some("--yolo"),
        PermissionMode::Auto | PermissionMode::Plan => None,
    }
}

pub(super) fn place_flag_text(place: &Place) -> Option<String> {
    match place {
        Place::Root => None,
        Place::Tree(name) => Some(if name.starts_with('-') {
            quote_word(&format!("--worktree={name}"))
        } else {
            format!("-w {}", quote_word(name))
        }),
        Place::Cwd(path) => {
            let text = path.to_string_lossy();
            Some(if text.starts_with('-') {
                quote_word(&format!("--cwd={text}"))
            } else {
                format!("--cwd {}", quote_word(&text))
            })
        }
        Place::New => Some("-w --from-trunk".to_owned()),
    }
}

fn format_command_line(args: &[String]) -> String {
    let mut line = String::from("rimz");
    for arg in args {
        line.push(' ');
        line.push_str(&quote_word(arg));
    }
    line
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
                let is_existing = input
                    .setup
                    .trees
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|tree| tree.name == *name || tree.name == req.name);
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

    if fields.placement == Some(Placement::NewPane) && !input.opener_known {
        return Some(DraftBlock::Error {
            notice: NEW_PANE_NO_OPENER.to_owned(),
            hint: "fix the flag to launch",
        });
    }

    None
}

pub(super) fn provider_supports_fast(provider: &str) -> bool {
    find_definition(provider).is_some_and(|def| {
        matches!(
            def.spec().launch.presets.fast,
            FastSwitch::Args { .. } | FastSwitch::ExtensionEnv
        )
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
    // 1. Unknown model warning (`--model` not listed in catalog).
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

    // 2. Effort warnings for explicit `--effort`.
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

    // 3. Fast warning on a provider without fast mode.
    if let Some(fast_on) = fields.fast
        && !supports_fast
    {
        let flag = if fast_on { "--fast" } else { "--no-fast" };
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

    // --- 1. Model & provider ---
    let (model_label, model_differs) = if let Some(explicit) = fields.model.as_deref() {
        let folded = fold_model_name(catalog, explicit);
        (folded.to_owned(), folded != profile_model.as_ref())
    } else if let Some(tier) = fields.tier {
        let label = format!("tier {tier}");
        (label.clone(), label != profile_model.as_ref())
    } else {
        (profile_model.as_ref().to_owned(), false)
    };

    let effective_model_spelling: Option<&str> = fields.model.as_deref().or_else(|| {
        (fields.tier.is_none() && !profile.model.is_empty()).then_some(profile.model.as_str())
    });
    let described_model = effective_model_spelling.map(|spelling| catalog.describe(spelling));

    let (effective_provider, switches_provider) = if let Some(harness) = fields.harness.as_deref() {
        let kind = find_runtime(harness).map_or(harness, |rt| rt.kind());
        (
            kind.to_owned(),
            !profile_kind.is_empty() && kind != profile_kind,
        )
    } else if fields.tier.is_some() {
        (profile_kind.to_owned(), false)
    } else if let Some(explicit) = fields.model.as_deref() {
        if let Some(runtime) = profile.brand_key().and_then(find_runtime)
            && let Some(switched) = ModelCatalog::switches_provider(runtime, explicit)
        {
            (switched.to_owned(), true)
        } else if !profile_kind.is_empty() {
            (profile_kind.to_owned(), false)
        } else {
            (
                described_model
                    .as_ref()
                    .and_then(|d| d.provider.clone())
                    .unwrap_or_default(),
                false,
            )
        }
    } else {
        (profile_kind.to_owned(), false)
    };

    let brand_key = (!effective_provider.is_empty() && effective_provider != "command")
        .then(|| effective_provider.clone());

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

    // --- 2. Effort (round2b §2.3 resolution order) ---
    let model_is_profiles_own = fields.tier.is_none()
        && fields.harness.is_none()
        && (fields.model.is_none()
            || (!profile.model.is_empty()
                && fields.model.as_deref().is_some_and(|explicit| {
                    fold_model_name(catalog, explicit) == fold_model_name(catalog, &profile.model)
                })));

    let effort_status = described_model
        .as_ref()
        .map_or(EffortAuthority::Unchecked, |d| d.effort.status);

    let row_key = match input.selected {
        SelectedNewRow::Recent { row, .. } => Some(&row.key),
        SelectedNewRow::Profile(_) => None,
    };
    let baseline_effort = if effort_status == EffortAuthority::None {
        None
    } else if let Some(row_eff) = row_key.and_then(|key| key.effort()) {
        Some(row_eff.to_owned())
    } else if model_is_profiles_own {
        (!profile.effort.is_empty()).then(|| profile.effort.clone())
    } else {
        match preview_outcome {
            Some(PreviewOutcome::Resolved(opt)) => opt.clone(),
            Some(PreviewOutcome::Failed) | None => described_model
                .as_ref()
                .and_then(|d| d.effort.default.clone()),
        }
    };

    let mut needs_preview = false;
    let (effort_segs, effort_mark, strip_effort_value) = if effort_status == EffortAuthority::None {
        (
            vec![FormSegment::muted("takes no effort")],
            None,
            String::new(),
        )
    } else if let Some(explicit) = fields.effort.as_deref() {
        let mark = (explicit != profile.effort).then(|| {
            if profile.effort.is_empty() {
                "← default".to_owned()
            } else {
                format!("← {}", profile.effort)
            }
        });
        (vec![FormSegment::body(explicit)], mark, explicit.to_owned())
    } else if model_is_profiles_own {
        if profile.effort.is_empty() {
            (
                vec![FormSegment::muted("provider default")],
                None,
                String::new(),
            )
        } else {
            (
                vec![FormSegment::body(&profile.effort)],
                None,
                profile.effort.clone(),
            )
        }
    } else {
        needs_preview = true;
        match preview_outcome {
            Some(PreviewOutcome::Resolved(Some(resolved))) => {
                let mark = (resolved != &profile.effort).then(|| {
                    if profile.effort.is_empty() {
                        "← default".to_owned()
                    } else {
                        format!("← {}", profile.effort)
                    }
                });
                (vec![FormSegment::body(resolved)], mark, resolved.clone())
            }
            Some(PreviewOutcome::Resolved(None)) => (
                vec![FormSegment::muted("provider default")],
                None,
                String::new(),
            ),
            Some(PreviewOutcome::Failed) | None => {
                let fallback = described_model
                    .as_ref()
                    .and_then(|d| d.effort.default.as_deref());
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

    // --- 3. Where ---
    let baseline_where = input.opener_place.label.as_str();
    let (where_segs, where_mark, where_strip, launch_place, launch_short_place) = project_where(
        input.setup,
        input.opener_place,
        baseline_where,
        fields.place.as_ref(),
    );

    // --- 4. Open ---
    let pane_label = match input.opener_label {
        Some(handle) if !handle.is_empty() => format!("pane beside {handle}"),
        _ => "pane beside the opener".to_owned(),
    };
    let (open_text, open_is_default) = match (fields.placement, fields.bg) {
        (None | Some(Placement::NewTab), false) => ("new tab".to_owned(), true),
        (None | Some(Placement::NewTab), true) => ("new tab, stay here".to_owned(), false),
        (Some(Placement::NewPane), false) => (pane_label, false),
        (Some(Placement::NewPane), true) => (format!("{pane_label}, stay here"), false),
        (Some(Placement::SamePane), _) => ("same pane".to_owned(), false),
    };
    let open_mark = (!open_is_default).then(|| "← new tab".to_owned());

    // --- 5. Mode ---
    let (mode_segs, mode_mark, mode_strip) = match fields.mode {
        None => (vec![FormSegment::muted("profile default")], None, None),
        Some(PermissionMode::Ask) => (
            vec![FormSegment::body("ask")],
            Some("← default".to_owned()),
            Some("ask"),
        ),
        Some(PermissionMode::AutoApprove) => (
            vec![FormSegment::body("auto-approve")],
            Some("← default".to_owned()),
            Some("auto-approve"),
        ),
        Some(PermissionMode::Yolo) => (
            vec![FormSegment::warn("yolo")],
            Some("← default".to_owned()),
            Some("yolo"),
        ),
        Some(PermissionMode::Auto) => (
            vec![FormSegment::body("auto")],
            Some("← default".to_owned()),
            Some("auto"),
        ),
        Some(PermissionMode::Plan) => (
            vec![FormSegment::body("plan")],
            Some("← default".to_owned()),
            Some("plan"),
        ),
    };

    // --- 6. Fast (round2b §2.3: catalog fast flag, falling back to effective provider) ---
    let supports_fast = if let Some(described) = described_model.as_ref()
        && described.provider.is_some()
        && fields.harness.is_none()
    {
        described.fast
    } else if !effective_provider.is_empty() {
        provider_supports_fast(&effective_provider)
    } else {
        false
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

    // --- 7. Name ---
    let (name_segs, name_mark) = match fields.name.as_deref() {
        Some(name) => (
            vec![FormSegment::body(name)],
            Some("← generated".to_owned()),
        ),
        None => (vec![FormSegment::muted("generated")], None),
    };

    // --- 8. Prompt (never carries a `←` mark) ---
    let prompt_segs = match fields.prompt.as_deref() {
        Some(prompt) => vec![FormSegment::body(prompt)],
        None => vec![FormSegment::muted("none")],
    };

    // --- 9. Also (omitted when empty) ---
    let mut also_tokens: Vec<String> = fields.extras.iter().map(|tok| quote_word(tok)).collect();
    if !fields.passthrough.is_empty() {
        also_tokens.push("--".to_owned());
        also_tokens.extend(fields.passthrough.iter().map(|tok| quote_word(tok)));
    }
    let also_flag_count = fields
        .extras
        .iter()
        .filter(|tok| tok.starts_with('-'))
        .count()
        + usize::from(!fields.passthrough.is_empty());

    let mut rows = vec![
        FormRow {
            label: "model",
            segments: model_segs,
            mark: model_mark,
        },
        FormRow {
            label: "effort",
            segments: effort_segs,
            mark: effort_mark,
        },
        FormRow {
            label: "where",
            segments: where_segs,
            mark: where_mark,
        },
        FormRow {
            label: "open",
            segments: vec![FormSegment::body(&open_text)],
            mark: open_mark,
        },
        FormRow {
            label: "mode",
            segments: mode_segs,
            mark: mode_mark,
        },
        FormRow {
            label: "fast",
            segments: fast_segs,
            mark: fast_mark,
        },
        FormRow {
            label: "name",
            segments: name_segs,
            mark: name_mark,
        },
        FormRow {
            label: "prompt",
            segments: prompt_segs,
            mark: None,
        },
    ];
    if !also_tokens.is_empty() {
        rows.push(FormRow {
            label: "also",
            segments: vec![FormSegment::body(also_tokens.join(" "))],
            mark: None,
        });
    }

    // --- Narrow-width strip (round2 §4.3, §5.9, round2b §2.4, §2.8) ---
    let (row_model, row_effort, row_mode, row_fast, row_provider) = match input.selected {
        SelectedNewRow::Recent { row, display, .. } => (
            display.model.as_str(),
            display.effort.as_str(),
            row.key.mode(),
            row.key.fast(),
            display.provider.as_str(),
        ),
        SelectedNewRow::Profile(profile) => (
            profile_model.as_ref(),
            profile.effort.as_str(),
            None,
            None,
            profile_kind,
        ),
    };

    let mut strip_parts = Vec::new();
    let active = input.active_field;
    if let Some(active_field) = active {
        let model_val =
            if !model_label.is_empty() && switches_provider && !effective_provider.is_empty() {
                format!("{model_label} → {effective_provider}")
            } else if !model_label.is_empty() {
                model_label.clone()
            } else if !effective_provider.is_empty() && switches_provider {
                format!("→ {effective_provider}")
            } else {
                String::new()
            };
        if active_field == FormField::Model {
            let shown = if model_val.is_empty() {
                "provider default"
            } else {
                model_val.as_str()
            };
            strip_parts.push(format!("[model {shown}]"));
        } else if !model_val.is_empty() {
            strip_parts.push(model_val);
        }

        if effort_status != EffortAuthority::None {
            if active_field == FormField::Effort {
                let shown = if strip_effort_value.is_empty() {
                    "provider default"
                } else {
                    strip_effort_value.as_str()
                };
                strip_parts.push(format!("[effort {shown}]"));
            } else if !strip_effort_value.is_empty() {
                strip_parts.push(strip_effort_value.clone());
            }
        }

        if active_field == FormField::Where {
            if where_strip.contains(", ") {
                strip_parts.push(format!("[{where_strip}]"));
            } else {
                strip_parts.push(format!("[where {where_strip}]"));
            }
        } else {
            strip_parts.push(where_strip);
        }

        if active_field == FormField::Open {
            strip_parts.push(format!("[{open_text}]"));
        } else {
            strip_parts.push(open_text);
        }

        if active_field == FormField::Mode {
            strip_parts.push(format!(
                "[mode {}]",
                mode_strip.unwrap_or("profile default")
            ));
        } else if let Some(mode_label) = mode_strip
            && fields.mode != row_mode
        {
            strip_parts.push(mode_label.to_owned());
        }

        if supports_fast {
            if active_field == FormField::Fast {
                let fast_val = match fields.fast {
                    Some(true) => "fast",
                    Some(false) => "no fast",
                    None => "profile default",
                };
                strip_parts.push(format!("[fast {fast_val}]"));
            } else if let Some(fast_on) = fields.fast
                && fields.fast != row_fast
            {
                strip_parts.push(if fast_on { "fast" } else { "no fast" }.to_owned());
            }
        }

        if active_field == FormField::Name {
            let name_val = fields.name.as_deref().unwrap_or("generated");
            strip_parts.push(format!("[name {name_val}]"));
        } else if let Some(name) = fields.name.as_deref() {
            strip_parts.push(format!("name {name}"));
        }

        if active_field == FormField::Prompt {
            strip_parts.push("[prompt]".to_owned());
        } else if fields.prompt.is_some() {
            strip_parts.push("prompt".to_owned());
        }
    } else {
        let model_differs_from_row =
            model_label != row_model || effective_provider.as_str() != row_provider;
        if model_differs_from_row {
            if !model_label.is_empty() && switches_provider && !effective_provider.is_empty() {
                strip_parts.push(format!("{model_label} → {effective_provider}"));
            } else if !model_label.is_empty() {
                strip_parts.push(model_label.clone());
            } else if !effective_provider.is_empty() {
                strip_parts.push(format!("→ {effective_provider}"));
            }
        }
        if effort_status != EffortAuthority::None
            && !strip_effort_value.is_empty()
            && strip_effort_value != row_effort
        {
            strip_parts.push(format!("effort {strip_effort_value}"));
        }
        strip_parts.push(where_strip);
        strip_parts.push(open_text);
        if let Some(mode_label) = mode_strip
            && fields.mode != row_mode
        {
            strip_parts.push(mode_label.to_owned());
        }
        if supports_fast
            && let Some(fast_on) = fields.fast
            && fields.fast != row_fast
        {
            strip_parts.push(if fast_on { "fast" } else { "no fast" }.to_owned());
        }
        if let Some(name) = fields.name.as_deref() {
            strip_parts.push(format!("name {name}"));
        }
        if fields.prompt.is_some() {
            strip_parts.push("prompt".to_owned());
        }
    }
    if also_flag_count > 0 {
        strip_parts.push(format!("+{also_flag_count}"));
    }

    let strip = format!("⇥ {}", strip_parts.join(" · "));

    let launch_summary = LaunchingSummary {
        profile: profile.name.clone(),
        model: (model_differs && !model_label.is_empty()).then(|| model_label.clone()),
        place: launch_place,
        short_place: launch_short_place,
    };

    let effective_effort = (effort_status != EffortAuthority::None
        && !strip_effort_value.is_empty())
    .then_some(strip_effort_value);

    let summary = DraftSummary {
        effective_model_label: model_label,
        described_model,
        effective_provider,
        effort_status,
        effective_effort,
        baseline_effort,
        supports_fast,
        fast: fields.fast,
        mode: fields.mode,
        place: fields.place.clone(),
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
        needs_preview,
        launch_summary,
        summary,
    }
}

fn project_where(
    setup: &LaunchSetup,
    opener_place: &PlaceOption,
    baseline_where: &str,
    explicit: Option<&OwnedPlace>,
) -> (Vec<FormSegment>, Option<String>, String, String, String) {
    let same_path =
        |left: &Path, right: &Path| normalize_path_lexical(left) == normalize_path_lexical(right);
    let mark_if_differs = || Some(format!("← {baseline_where}"));

    match explicit {
        None => match &opener_place.place {
            Place::New => (
                vec![FormSegment::body("new worktree, name generated")],
                None,
                "new worktree, name generated".to_owned(),
                "new worktree".to_owned(),
                "new worktree".to_owned(),
            ),
            Place::Cwd(path) => (
                vec![
                    FormSegment::body(&opener_place.label),
                    FormSegment::muted("  "),
                    FormSegment::muted(&opener_place.detail),
                ],
                None,
                opener_place.label.clone(),
                opener_place.label.clone(),
                short_cwd_label(path, &opener_place.label),
            ),
            Place::Root | Place::Tree(_) => (
                vec![
                    FormSegment::body(&opener_place.label),
                    FormSegment::muted("  "),
                    FormSegment::muted(&opener_place.detail),
                ],
                None,
                opener_place.label.clone(),
                opener_place.label.clone(),
                opener_place.label.clone(),
            ),
        },
        Some(OwnedPlace::Worktree { name, from_trunk }) => {
            if name.is_empty() {
                (
                    vec![FormSegment::body("new worktree, name generated")],
                    mark_if_differs(),
                    "new worktree, name generated".to_owned(),
                    "new worktree".to_owned(),
                    "new worktree".to_owned(),
                )
            } else {
                let is_existing = setup
                    .trees
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|tree| tree.name == *name);
                if *from_trunk {
                    (
                        vec![
                            FormSegment::body(name),
                            FormSegment::muted("  "),
                            FormSegment::muted("new, from trunk"),
                        ],
                        mark_if_differs(),
                        format!("{name}, new"),
                        format!("new worktree {name}"),
                        name.clone(),
                    )
                } else if is_existing {
                    let same_as_opener =
                        matches!(&opener_place.place, Place::Tree(open) if open == name);
                    let detail = if same_as_opener {
                        "current checkout"
                    } else {
                        "worktree"
                    };
                    (
                        vec![
                            FormSegment::body(name),
                            FormSegment::muted("  "),
                            FormSegment::muted(detail),
                        ],
                        (!same_as_opener).then(|| format!("← {baseline_where}")),
                        name.clone(),
                        name.clone(),
                        name.clone(),
                    )
                } else {
                    (
                        vec![
                            FormSegment::body(name),
                            FormSegment::muted("  "),
                            FormSegment::muted("new"),
                        ],
                        mark_if_differs(),
                        format!("{name}, new"),
                        format!("new worktree {name}"),
                        name.clone(),
                    )
                }
            }
        }
        Some(OwnedPlace::Cwd(path)) => {
            let display = path.display().to_string();
            let short = short_cwd_label(path, &display);
            let same_as_opener = match &opener_place.place {
                Place::Root => same_path(path, &setup.root),
                Place::Cwd(open) => same_path(path, open),
                Place::Tree(tree_name) => setup
                    .trees
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|tree| tree.name == *tree_name)
                    .is_some_and(|tree| same_path(path, &tree.path)),
                Place::New => false,
            };
            let detail = if same_as_opener {
                "current checkout"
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
