//! The `+` mode: load profiles, model catalog, and launch history; fold aliases; rank and launch
//! a profile or recent combination.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use rimz::agents::definition::PermissionMode;
use rimz::agents::{EffortAuthority, ModelCatalog};
use rimz::config::tiers::ModelTier;
use rimz::config::{CombinationFields, CombinationKey, PaletteConfig};
use rimz::launch_history::{CombinationStats, LaunchHistoryView};
use rimz::utils::path::normalize_path_lexical;

/// One launchable profile, as `rimz agents profiles` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Profile {
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) brand_kind: Option<String>,
    pub(super) model: String,
    pub(super) tier: Option<ModelTier>,
    pub(super) effort: String,
    pub(super) fast: bool,
    pub(super) description: String,
}

impl Profile {
    pub(super) fn brand_key(&self) -> Option<&str> {
        self.brand_kind
            .as_deref()
            .or((!self.kind.is_empty() && self.kind != "command").then_some(self.kind.as_str()))
    }

    /// Model label as shown on profile rows and details: the catalog's canonical name when
    /// unambiguous, falling back to the configured spelling or tier label.
    pub(super) fn display_model<'a>(&'a self, catalog: &'a ModelCatalog) -> Cow<'a, str> {
        if !self.model.is_empty() {
            Cow::Borrowed(fold_model_name(catalog, &self.model))
        } else if let Some(tier) = self.tier {
            Cow::Owned(format!("tier {tier}"))
        } else {
            Cow::Borrowed("")
        }
    }

    /// Secondary model spellings (catalog id, catalog aliases, raw profile spelling) distinct from
    /// [`Self::display_model`], searched when filtering profile rows.
    pub(super) fn model_aliases<'a>(&'a self, catalog: &'a ModelCatalog) -> Vec<&'a str> {
        if self.model.is_empty() {
            return Vec::new();
        }
        let displayed = fold_model_name(catalog, &self.model);
        let mut out = Vec::new();
        let mut push = |spelling: &'a str| {
            if !spelling.is_empty() && spelling != displayed && !out.contains(&spelling) {
                out.push(spelling);
            }
        };
        push(&self.model);
        if let Some(entry) = catalog.entry_for(&self.model) {
            if let Some(id) = entry.id.as_deref() {
                push(id);
            }
            for alias in &entry.aliases {
                push(alias.as_str());
            }
        }
        out
    }
}

/// A RimZ-managed worktree `-w NAME` enters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tree {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) branch: String,
}

/// One folded recent or pinned launch combination.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RecentRow {
    /// Folded combination key (`model` mapped through [`fold_model_name`]).
    pub(super) key: CombinationKey,
    /// Distinct raw keys from `combinations.json` / `config.toml` that folded into this row.
    pub(super) member_keys: Vec<CombinationKey>,
    pub(super) pinned: bool,
    pub(super) stats: Option<CombinationStats>,
}

/// Folded launch history held in memory for the lifetime of a palette session.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FoldedHistory {
    pub(super) pins: Vec<RecentRow>,
    pub(super) recents: Vec<RecentRow>,
    pub(super) load_notice: Option<String>,
    pub(super) config_path: String,
}

impl Default for FoldedHistory {
    fn default() -> Self {
        Self {
            pins: Vec::new(),
            recents: Vec::new(),
            load_notice: None,
            config_path: machine_config_display_path(),
        }
    }
}

impl FoldedHistory {
    pub(super) fn from_view(view: LaunchHistoryView, catalog: &ModelCatalog) -> Self {
        let config_path = machine_config_display_path();
        let mut pins: Vec<RecentRow> = Vec::new();
        for pin in view.pins {
            let folded = fold_combination_key(&pin.key, catalog);
            if let Some(existing) = pins.iter_mut().find(|row| row.key == folded) {
                push_unique_key(&mut existing.member_keys, pin.key);
                merge_opt_stats(&mut existing.stats, pin.stats);
            } else {
                pins.push(RecentRow {
                    key: folded,
                    member_keys: vec![pin.key],
                    pinned: true,
                    stats: pin.stats,
                });
            }
        }

        let mut recents: Vec<RecentRow> = Vec::new();
        for recent in view.recents {
            let folded = fold_combination_key(&recent.key, catalog);
            if let Some(existing) = pins.iter_mut().find(|row| row.key == folded) {
                push_unique_key(&mut existing.member_keys, recent.key);
                merge_opt_stats(&mut existing.stats, Some(recent.stats));
            } else if let Some(existing) = recents.iter_mut().find(|row| row.key == folded) {
                push_unique_key(&mut existing.member_keys, recent.key);
                merge_opt_stats(&mut existing.stats, Some(recent.stats));
            } else {
                recents.push(RecentRow {
                    key: folded,
                    member_keys: vec![recent.key],
                    pinned: false,
                    stats: Some(recent.stats),
                });
            }
        }

        let load_notice = view
            .notices
            .first()
            .map(|notice| format!("pin {} in {}: {}", notice.index, config_path, notice.reason));

        let mut history = Self {
            pins,
            recents,
            load_notice,
            config_path,
        };
        history.sort_recents();
        history
    }

    /// Fallback when `launch_history::view` fails to read `combinations.json`: keep valid pins
    /// from the already-loaded `MachineConfig` and surface the single-shot unreadable notice.
    pub(super) fn from_unreadable_history(
        palette: &PaletteConfig,
        profile_exists: impl Fn(&str) -> bool,
        catalog: &ModelCatalog,
    ) -> Self {
        let config_path = machine_config_display_path();
        let mut pins: Vec<RecentRow> = Vec::new();
        for (_, key) in palette.indexed_pins() {
            if !profile_exists(key.profile()) {
                continue;
            }
            let folded = fold_combination_key(key, catalog);
            if let Some(existing) = pins.iter_mut().find(|row| row.key == folded) {
                push_unique_key(&mut existing.member_keys, key.clone());
            } else {
                pins.push(RecentRow {
                    key: folded,
                    member_keys: vec![key.clone()],
                    pinned: true,
                    stats: None,
                });
            }
        }
        Self {
            pins,
            recents: Vec::new(),
            load_notice: Some("launch history could not be read; recents are hidden".to_owned()),
            config_path,
        }
    }

    pub(super) fn sort_recents(&mut self) {
        self.recents.sort_by(|left, right| {
            let left_stats = left.stats.as_ref();
            let right_stats = right.stats.as_ref();
            right_stats
                .map_or(0.0, |s| s.current_score)
                .total_cmp(&left_stats.map_or(0.0, |s| s.current_score))
                .then_with(|| {
                    right_stats
                        .map(|s| s.last_used)
                        .cmp(&left_stats.map(|s| s.last_used))
                })
                .then_with(|| {
                    right_stats
                        .map_or(0, |s| s.count)
                        .cmp(&left_stats.map_or(0, |s| s.count))
                })
                .then_with(|| left.key.display_text().cmp(&right.key.display_text()))
        });
    }
}

fn push_unique_key(keys: &mut Vec<CombinationKey>, key: CombinationKey) {
    if !keys.contains(&key) {
        keys.push(key);
    }
}

fn merge_opt_stats(target: &mut Option<CombinationStats>, incoming: Option<CombinationStats>) {
    let Some(incoming) = incoming else {
        return;
    };
    match target {
        Some(existing) => {
            existing.count = existing.count.saturating_add(incoming.count);
            existing.by_origin.palette = existing
                .by_origin
                .palette
                .saturating_add(incoming.by_origin.palette);
            existing.by_origin.shell = existing
                .by_origin
                .shell
                .saturating_add(incoming.by_origin.shell);
            if incoming.first_used < existing.first_used {
                existing.first_used = incoming.first_used;
            }
            if incoming.last_used > existing.last_used {
                existing.last_used = incoming.last_used;
            }
            existing.current_score += incoming.current_score;
        }
        None => *target = Some(incoming),
    }
}

/// Home-relative display path for machine `config.toml` (`~/.rimz/config.toml` under default home).
pub(super) fn machine_config_display_path() -> String {
    let path = rimz::disk::paths::rimz_home().join("config.toml");
    rimz::theme::fmt::home_relative(&path.display().to_string())
}

/// Maps a model spelling to its catalog entry name unless two catalog entries share that spelling
/// as a name, id, or alias, in which case the spelling stays as written.
pub(super) fn fold_model_name<'a>(catalog: &'a ModelCatalog, spelling: &'a str) -> &'a str {
    let mut matched: Option<&'a str> = None;
    for entry in catalog.entries() {
        let hits = entry.name == spelling
            || entry.id.as_deref() == Some(spelling)
            || entry.aliases.iter().any(|alias| alias == spelling);
        if hits {
            if matched.is_some() {
                return spelling;
            }
            matched = Some(entry.name.as_str());
        }
    }
    matched.unwrap_or(spelling)
}

fn fold_combination_key(key: &CombinationKey, catalog: &ModelCatalog) -> CombinationKey {
    let Some(raw_model) = key.model() else {
        return key.clone();
    };
    let folded = fold_model_name(catalog, raw_model);
    if folded == raw_model {
        return key.clone();
    }
    CombinationKey::new(CombinationFields {
        profile: key.profile().to_owned(),
        model: Some(folded.to_owned()),
        tier: key.tier(),
        harness: key.harness().map(str::to_owned),
        effort: key.effort().map(str::to_owned),
        fast: key.fast(),
        mode: key.mode(),
    })
    .unwrap_or_else(|_| key.clone())
}

/// Canonicalizes a launch combination key before pinning: folds model aliases and drops fields
/// equal to the profile's own default values, mirroring record-time canonicalization.
pub(super) fn canonicalize_pin_key(
    key: &CombinationKey,
    profile: &Profile,
    catalog: &ModelCatalog,
) -> CombinationKey {
    let folded_model = key.model().map(|model| fold_model_name(catalog, model));
    let model = match folded_model {
        Some(folded)
            if key.harness().is_none()
                && profile.tier.is_none()
                && !profile.model.is_empty()
                && folded == fold_model_name(catalog, &profile.model) =>
        {
            None
        }
        other => other.map(str::to_owned),
    };
    let same_model_as_profile = model.is_none() && key.tier().is_none() && key.harness().is_none();
    let effort = key.effort().and_then(|effort| {
        let is_default =
            same_model_as_profile && !profile.effort.is_empty() && effort == profile.effort;
        (!is_default).then(|| effort.to_owned())
    });
    let fast = key.fast().and_then(|fast| {
        let is_default = same_model_as_profile && fast == profile.fast;
        (!is_default).then_some(fast)
    });
    CombinationKey::new(CombinationFields {
        profile: key.profile().to_owned(),
        model,
        tier: key.tier(),
        harness: key.harness().map(str::to_owned),
        effort,
        fast,
        mode: key.mode(),
    })
    .unwrap_or_else(|_| key.clone())
}

fn strip_leading_word<'a>(input: &'a str, word: &str) -> Option<&'a str> {
    let rest = input.strip_prefix(word)?;
    if rest.is_empty() {
        return Some(rest);
    }
    rest.chars()
        .next()
        .is_some_and(char::is_whitespace)
        .then(|| rest.trim_start())
}

/// Drops an optional pasted `rimz agents launch` or `rimz agents` command prefix before splitting
/// the New-mode query into its filter word and unparsed flag rest.
fn strip_launch_prefix(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    let Some(after_rimz) = strip_leading_word(trimmed, "rimz") else {
        return trimmed;
    };
    let Some(after_agents) = strip_leading_word(after_rimz, "agents") else {
        return trimmed;
    };
    strip_leading_word(after_agents, "launch").unwrap_or(after_agents)
}

/// Splits a New-mode query (after `+`) into its first bare filter word and the unparsed rest.
/// A pasted `rimz agents [launch]` prefix is dropped first; a query whose first token starts with
/// `-` has an empty filter word.
pub(super) fn split_new_query(raw: &str) -> (&str, &str) {
    let trimmed = strip_launch_prefix(raw);
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return ("", trimmed);
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
        None => (trimmed, ""),
    }
}

/// One extra flag label shown at the end of a recent row (`fast`, `no fast`, `yolo`, `via …`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentExtra {
    pub(super) text: String,
    pub(super) warn: bool,
}

/// Resolved display fields for one recent or pinned combination row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentDisplay {
    pub(super) model: String,
    pub(super) effort: String,
    pub(super) extras: Vec<RecentExtra>,
    pub(super) provider: String,
    pub(super) brand_key: Option<String>,
}

impl RecentDisplay {
    /// Human-readable combination summary for Ctrl-s / Ctrl-x notice lines.
    pub(super) fn combo_text(&self, profile_name: &str) -> String {
        let mut parts = vec![profile_name.to_owned()];
        if !self.model.is_empty() {
            parts.push(self.model.clone());
        }
        if !self.effort.is_empty() {
            parts.push(self.effort.clone());
        }
        for extra in &self.extras {
            parts.push(extra.text.clone());
        }
        parts.join(" · ")
    }
}

pub(super) fn recent_display(
    key: &CombinationKey,
    profile: &Profile,
    catalog: &ModelCatalog,
) -> RecentDisplay {
    let profile_model = profile.display_model(catalog);
    let (model, model_differs) = if let Some(explicit) = key.model() {
        let folded = fold_model_name(catalog, explicit);
        (folded.to_owned(), folded != profile_model.as_ref())
    } else if let Some(tier) = key.tier() {
        let label = format!("tier {tier}");
        (label.clone(), label != profile_model.as_ref())
    } else {
        (profile_model.into_owned(), false)
    };

    let effort = if let Some(explicit) = key.effort() {
        explicit.to_owned()
    } else if let Some(explicit_model) = key.model().filter(|_| model_differs) {
        let described = catalog.describe(explicit_model);
        if described.effort.status == EffortAuthority::None {
            String::new()
        } else {
            described
                .effort
                .default
                .unwrap_or_else(|| profile.effort.clone())
        }
    } else {
        profile.effort.clone()
    };

    let mut extras = Vec::new();
    if let Some(fast) = key.fast() {
        extras.push(RecentExtra {
            text: if fast { "fast" } else { "no fast" }.to_owned(),
            warn: false,
        });
    }
    if let Some(mode) = key.mode() {
        let (text, warn) = match mode {
            PermissionMode::Auto => ("auto", false),
            PermissionMode::AutoApprove => ("auto-approve", false),
            PermissionMode::Ask => ("ask", false),
            PermissionMode::Yolo => ("yolo", true),
            PermissionMode::Plan => ("plan", false),
        };
        extras.push(RecentExtra {
            text: text.to_owned(),
            warn,
        });
    }
    if let Some(harness) = key.harness() {
        extras.push(RecentExtra {
            text: format!("via {harness}"),
            warn: false,
        });
    }

    let profile_kind = profile.brand_key().unwrap_or(&profile.kind);
    let provider = if let Some(harness) = key.harness() {
        rimz::agents::find_runtime(harness)
            .map_or(harness, |rt| rt.kind())
            .to_owned()
    } else if key.tier().is_some() {
        profile_kind.to_owned()
    } else if let Some(explicit_model) = key.model() {
        if let Some(runtime) = profile.brand_key().and_then(rimz::agents::find_runtime)
            && let Some(switched) = ModelCatalog::switches_provider(runtime, explicit_model)
        {
            switched.to_owned()
        } else if !profile_kind.is_empty() {
            profile_kind.to_owned()
        } else {
            catalog
                .describe(explicit_model)
                .provider
                .unwrap_or_default()
        }
    } else {
        profile_kind.to_owned()
    };

    let brand_key = (!provider.is_empty() && provider != "command").then(|| provider.clone());

    RecentDisplay {
        model,
        effort,
        extras,
        provider,
        brand_key,
    }
}

/// Secondary model spellings for a recent row (catalog id/aliases and raw member keys) distinct
/// from the displayed model label.
pub(super) fn recent_model_aliases<'a>(
    row: &'a RecentRow,
    profile: &'a Profile,
    display_model: &str,
    catalog: &'a ModelCatalog,
) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut push = |spelling: &'a str| {
        if !spelling.is_empty() && spelling != display_model && !out.contains(&spelling) {
            out.push(spelling);
        }
    };
    for member in &row.member_keys {
        if let Some(model) = member.model() {
            push(model);
        }
    }
    let lookup = row
        .key
        .model()
        .or((row.key.tier().is_none() && !profile.model.is_empty()).then_some(&profile.model));
    if let Some(spelling) = lookup {
        push(spelling);
        if let Some(entry) = catalog.entry_for(spelling) {
            if let Some(id) = entry.id.as_deref() {
                push(id);
            }
            for alias in &entry.aliases {
                push(alias.as_str());
            }
        }
    }
    out
}

/// Stable entry id for a folded recent/pinned combination row.
pub(super) fn recent_entry_id(key: &CombinationKey) -> String {
    format!("recent:{}", key.display_text())
}

/// What the `+` mode reads once when launch inputs are ready.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LaunchSetup {
    pub(super) profiles: Vec<Profile>,
    pub(super) root: PathBuf,
    /// `None` when the room cannot hold worktrees, so no `-w` entry is offered.
    pub(super) trees: Option<Vec<Tree>>,
    pub(super) catalog: ModelCatalog,
    pub(super) history: FoldedHistory,
    pub(super) now: Timestamp,
}

impl LaunchSetup {
    pub(super) fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.name == name)
    }

    pub(super) fn tree_for(&self, name: &str) -> Option<&Tree> {
        let trees = self.trees.as_deref()?;
        let dashed = rimz::worktree::parse_requested_name(name)
            .ok()
            .map(|req| req.name);
        trees
            .iter()
            .find(|tree| tree.name == name || dashed.as_deref() == Some(tree.name.as_str()))
    }
}

/// Typed loading and availability state for `+` mode's launch inputs.
///
/// The off-thread launch loader feeds transitions via
/// [`super::model::PaletteState::set_launch_state`] and
/// [`super::model::PaletteState::mark_launch_loading_slow`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum LaunchDataState {
    /// Launch inputs have not been delivered yet; `slow` flips true after 150 ms.
    Loading { slow: bool },
    /// Launch inputs loaded and ready to filter and launch.
    Ready(Box<LaunchSetup>),
    /// The room's multiplexer session is not live (`warn` in the list area).
    NoLiveRoom(String),
    /// Machine config could not be loaded (`alarm` in the list area).
    ConfigError(String),
}

impl Default for LaunchDataState {
    fn default() -> Self {
        Self::Loading { slow: false }
    }
}

impl LaunchDataState {
    pub(super) fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    pub(super) fn ready(&self) -> Option<&LaunchSetup> {
        match self {
            Self::Ready(setup) => Some(setup),
            _ => None,
        }
    }

    pub(super) fn ready_mut(&mut self) -> Option<&mut LaunchSetup> {
        match self {
            Self::Ready(setup) => Some(setup),
            _ => None,
        }
    }
}

/// One candidate checkout in `places`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlaceOption {
    pub(super) place: Place,
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Root,
    Tree(String),
    Cwd(PathBuf),
    New,
}

/// Checkouts in priority order: current checkout first, then root, then managed trees, then new.
pub(super) fn places(setup: &LaunchSetup, current: Option<&Path>) -> Vec<PlaceOption> {
    let trees = setup.trees.as_deref().unwrap_or_default();
    // A tree's marker keeps its configured `dir` unresolved (`<root>/../<root>-worktrees/NAME`),
    // while a card names the same checkout normalized.
    let same =
        |left: &Path, right: &Path| normalize_path_lexical(left) == normalize_path_lexical(right);
    let current_place = match current.filter(|path| !same(path, &setup.root)) {
        None => Place::Root,
        Some(path) => trees
            .iter()
            .find(|tree| same(&tree.path, path))
            .map_or_else(
                || Place::Cwd(path.to_owned()),
                |tree| Place::Tree(tree.name.clone()),
            ),
    };
    let mut ordered = vec![current_place.clone()];
    if current_place != Place::Root {
        ordered.push(Place::Root);
    }
    ordered.extend(
        trees
            .iter()
            .map(|tree| Place::Tree(tree.name.clone()))
            .filter(|place| *place != current_place),
    );
    if setup.trees.is_some() {
        ordered.push(Place::New);
    }
    ordered
        .into_iter()
        .enumerate()
        .map(|(index, place)| {
            let is_current = index == 0 && place != Place::New;
            let (label, detail, branch) = match &place {
                Place::Root => (
                    setup.root.file_name().map_or_else(
                        || setup.root.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    ),
                    if is_current {
                        "current checkout".to_owned()
                    } else {
                        "root checkout".to_owned()
                    },
                    String::new(),
                ),
                Place::Tree(name) => (
                    name.clone(),
                    if is_current {
                        "current checkout".to_owned()
                    } else {
                        "worktree".to_owned()
                    },
                    trees
                        .iter()
                        .find(|tree| tree.name == *name)
                        .map(|tree| tree.branch.clone())
                        .unwrap_or_default(),
                ),
                Place::Cwd(path) => (
                    path.display().to_string(),
                    if is_current {
                        "current checkout".to_owned()
                    } else {
                        "checkout".to_owned()
                    },
                    String::new(),
                ),
                Place::New => (
                    "+ new worktree".to_owned(),
                    "from trunk · name next".to_owned(),
                    String::new(),
                ),
            };
            PlaceOption {
                place,
                label,
                detail,
                branch,
            }
        })
        .collect()
}

fn push_flag_value(args: &mut Vec<String>, flag: &str, value: &str) {
    if value.starts_with('-') {
        args.push(format!("{flag}={value}"));
    } else {
        args.push(flag.to_owned());
        args.push(value.to_owned());
    }
}

/// Canonical `agents launch …` argv for a combination row and checkout, in `LaunchDraft::argv`
/// flag order.
pub(super) fn launch_args_for_combination(key: &CombinationKey, place: &Place) -> Vec<String> {
    let mut args = vec![
        "agents".to_owned(),
        "launch".to_owned(),
        key.profile().to_owned(),
    ];
    if let Some(model) = key.model() {
        push_flag_value(&mut args, "--model", model);
    } else if let Some(tier) = key.tier() {
        args.push("--tier".to_owned());
        args.push(tier.to_string());
    }
    if let Some(harness) = key.harness() {
        args.push("--harness".to_owned());
        args.push(harness.to_owned());
    }
    if let Some(effort) = key.effort() {
        push_flag_value(&mut args, "--effort", effort);
    }
    match key.fast() {
        Some(true) => args.push("--fast".to_owned()),
        Some(false) => args.push("--no-fast".to_owned()),
        None => {}
    }
    if let Some(mode) = key.mode() {
        match mode {
            PermissionMode::Ask => args.push("--ask".to_owned()),
            PermissionMode::AutoApprove => args.push("--auto-approve".to_owned()),
            PermissionMode::Yolo => args.push("--yolo".to_owned()),
            _ => {}
        }
    }
    match place {
        Place::Root => {}
        Place::Tree(name) => {
            if name.starts_with('-') {
                args.push(format!("--worktree={name}"));
            } else {
                args.extend(["-w".to_owned(), name.clone()]);
            }
        }
        Place::Cwd(path) => push_flag_value(&mut args, "--cwd", &path.display().to_string()),
        Place::New => {
            args.push("-w".to_owned());
            args.push("--from-trunk".to_owned());
        }
    }
    args
}
