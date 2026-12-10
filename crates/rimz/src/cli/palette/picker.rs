//! New-mode field pickers (model, effort, where, open, mode, fast) and inline text fields
//! (name, prompt), driven strictly through `draft::set_flag`.

use std::cmp::Reverse;
use std::path::PathBuf;

use rimz::agents::definition::PermissionMode;
use rimz::agents::{DisplayTierSource, EffortAuthority, ModelCatalog, ModelEntry, find_runtime};
use rimz::config::tiers::ModelTier;
use rimz::launcher::placement::Placement;
use rimz::utils::path::normalize_path_lexical;

use crate::cli::agents_cmd::draft::{Slot, quote_word, set_flag};

use super::launch::{LaunchSetup, Place, PlaceOption, Profile, fold_model_name};
use super::model::{Candidate, InputMode, Notice, NoticeTone, SelectedNewRow};
use super::new_draft::{
    DraftSummary, OwnedPlace, nearest_catalog_model, permission_mode_flag, place_flag_text,
    provider_supports_fast,
};
use super::score::{
    ModelField, OptionField, WhereField, fuzzy_match, score_model, score_option, score_where,
};

/// Single switch for Shift-Tab (`BackTab`) binding and `⇧⇥` hints (round2 [G13]). Flipping this
/// removes the binding and hints in one edit if a live mux probe fails.
pub(super) const ENABLE_SHIFT_TAB: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FormField {
    Model,
    Effort,
    Where,
    Open,
    Mode,
    Fast,
    Name,
    Prompt,
}

impl FormField {
    const ALL: [Self; 8] = [
        Self::Model,
        Self::Effort,
        Self::Where,
        Self::Open,
        Self::Mode,
        Self::Fast,
        Self::Name,
        Self::Prompt,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Where => "where",
            Self::Open => "open",
            Self::Mode => "mode",
            Self::Fast => "fast",
            Self::Name => "name",
            Self::Prompt => "prompt",
        }
    }

    pub(super) const fn is_text(self) -> bool {
        matches!(self, Self::Name | Self::Prompt)
    }

    pub(super) fn is_available(self, summary: &DraftSummary) -> bool {
        match self {
            Self::Effort => summary.effort_status != EffortAuthority::None,
            Self::Fast => summary.supports_fast,
            Self::Model | Self::Where | Self::Open | Self::Mode | Self::Name | Self::Prompt => true,
        }
    }

    pub(super) fn step(self, forward: bool, summary: &DraftSummary) -> Self {
        let idx = Self::ALL
            .iter()
            .position(|&field| field == self)
            .unwrap_or(0);
        let len = Self::ALL.len();
        for offset in 1..=len {
            let next_idx = if forward {
                (idx + offset) % len
            } else {
                (idx + len - offset) % len
            };
            let candidate = Self::ALL[next_idx];
            if candidate.is_available(summary) {
                return candidate;
            }
        }
        self
    }
}

/// Active picker or text-field state held while editing one form field in New mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveField {
    pub(super) kind: FormField,
    /// Filter string in pickers, or editable text in `Name` / `Prompt`.
    pub(super) text: String,
    /// Highlighted selectable index (0-based among selectable choices; unused in text fields).
    pub(super) selected: usize,
    /// Vertical scroll offset inside the picker list.
    pub(super) scroll: usize,
    /// Horizontal scroll offset for `text` in the breadcrumb input line.
    pub(super) input_scroll: usize,
    /// List `InputMode` to restore when `Enter` or empty-filter `Backspace` closes the field.
    pub(super) return_input_mode: InputMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PickerChoice {
    ModelEntry(String),
    ModelUnknown(String),
    ModelReset,
    Effort(String),
    WhereRoot,
    WhereTree(String),
    WhereCwd(PathBuf),
    WhereNewUnnamed,
    WhereNewNamed(String),
    Open {
        placement: Option<Placement>,
        bg: bool,
    },
    Mode(Option<PermissionMode>),
    Fast(Option<bool>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ModelTag {
    Profile,
    Matched { text: String, indices: Vec<usize> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PickerDisplayRow {
    Header {
        label: String,
        count: Option<usize>,
        /// Optional right-aligned text with optional provider brand key (used by Effort header).
        right_brand: Option<(String, Option<String>)>,
    },
    Model {
        selectable_idx: usize,
        checked: bool,
        name: String,
        name_indices: Vec<usize>,
        tag: Option<ModelTag>,
        provider: Option<(String, Option<String>)>,
    },
    ModelUnknown {
        selectable_idx: usize,
        filter: String,
        provider: Option<(String, Option<String>)>,
    },
    ModelReset {
        selectable_idx: usize,
        checked: bool,
        label: String,
        indices: Vec<usize>,
    },
    Effort {
        selectable_idx: usize,
        checked: bool,
        level: String,
        indices: Vec<usize>,
        note: Option<String>,
        as_written: bool,
    },
    Where {
        selectable_idx: usize,
        checked: bool,
        label: String,
        label_indices: Vec<usize>,
        note: String,
        note_indices: Vec<usize>,
    },
    Option {
        selectable_idx: usize,
        checked: bool,
        label: String,
        label_indices: Vec<usize>,
        label_warn: bool,
        right: String,
        right_indices: Vec<usize>,
    },
    Info(String),
    PromptText(String),
}

impl PickerDisplayRow {
    pub(super) fn selectable_idx(&self) -> Option<usize> {
        match self {
            Self::Model { selectable_idx, .. }
            | Self::ModelUnknown { selectable_idx, .. }
            | Self::ModelReset { selectable_idx, .. }
            | Self::Effort { selectable_idx, .. }
            | Self::Where { selectable_idx, .. }
            | Self::Option { selectable_idx, .. } => Some(*selectable_idx),
            Self::Header { .. } | Self::Info(_) | Self::PromptText(_) => None,
        }
    }

    pub(super) fn is_header(&self) -> bool {
        matches!(self, Self::Header { .. })
    }
}

pub(super) struct PickerView {
    pub(super) rows: Vec<PickerDisplayRow>,
    pub(super) choices: Vec<PickerChoice>,
    pub(super) selected: Option<usize>,
    pub(super) checked_index: Option<usize>,
    pub(super) notice: Option<Notice>,
    pub(super) invalid_where_name: bool,
    pub(super) empty_message: Option<&'static str>,
    pub(super) details_extra: Vec<String>,
}

impl PickerView {
    pub(super) fn selected_choice(&self) -> Option<&PickerChoice> {
        self.selected.and_then(|idx| self.choices.get(idx))
    }

    pub(super) fn selectable_count(&self) -> usize {
        self.choices.len()
    }
}

pub(super) struct PickerContext<'a> {
    pub(super) setup: &'a LaunchSetup,
    pub(super) selected_row: &'a SelectedNewRow<'a>,
    pub(super) summary: &'a DraftSummary,
    pub(super) opener_place: &'a PlaceOption,
    pub(super) opener_known: bool,
    pub(super) opener_label: Option<&'a str>,
    pub(super) cards: &'a [Candidate],
}

pub(super) fn build_picker_view(ctx: &PickerContext<'_>, active: &ActiveField) -> PickerView {
    match active.kind {
        FormField::Model => build_model_picker(ctx, &active.text, active.selected),
        FormField::Effort => build_effort_picker(ctx, &active.text, active.selected),
        FormField::Where => build_where_picker(ctx, &active.text, active.selected),
        FormField::Open => build_open_picker(ctx, &active.text, active.selected),
        FormField::Mode => build_mode_picker(ctx, &active.text, active.selected),
        FormField::Fast => build_fast_picker(ctx, &active.text, active.selected),
        FormField::Name => PickerView {
            rows: vec![
                PickerDisplayRow::Header {
                    label: "NAME".to_owned(),
                    count: None,
                    right_brand: None,
                },
                PickerDisplayRow::Info("empty: RimZ picks a name".to_owned()),
            ],
            choices: Vec::new(),
            selected: None,
            checked_index: None,
            notice: None,
            invalid_where_name: false,
            empty_message: None,
            details_extra: Vec::new(),
        },
        FormField::Prompt => {
            let mut rows = vec![PickerDisplayRow::Header {
                label: "PROMPT".to_owned(),
                count: None,
                right_brand: None,
            }];
            if !active.text.is_empty() {
                rows.push(PickerDisplayRow::PromptText(active.text.clone()));
            }
            PickerView {
                rows,
                choices: Vec::new(),
                selected: None,
                checked_index: None,
                notice: None,
                invalid_where_name: false,
                empty_message: None,
                details_extra: Vec::new(),
            }
        }
    }
}

fn profile_of<'a>(selected_row: &'a SelectedNewRow<'a>) -> &'a Profile {
    match selected_row {
        SelectedNewRow::Recent { profile, .. } | SelectedNewRow::Profile(profile) => profile,
    }
}

fn row_key_of<'a>(
    selected_row: &'a SelectedNewRow<'a>,
) -> Option<&'a rimz::config::CombinationKey> {
    match selected_row {
        SelectedNewRow::Recent { row, .. } => Some(&row.key),
        SelectedNewRow::Profile(_) => None,
    }
}

fn provider_column_for(
    profile: &Profile,
    model_spelling: &str,
    catalog_provider: Option<&str>,
) -> Option<(String, Option<String>)> {
    if let Some(runtime) = profile.brand_key().and_then(find_runtime)
        && let Some(switched) = ModelCatalog::switches_provider(runtime, model_spelling)
    {
        return Some((format!("→ {switched}"), Some(switched.to_owned())));
    }
    catalog_provider.map(|prov| {
        let brand = (!prov.is_empty() && prov != "command").then(|| prov.to_owned());
        (prov.to_owned(), brand)
    })
}

fn tier_group_index(tier: Option<ModelTier>) -> usize {
    match tier {
        Some(ModelTier::Principal) => 0,
        Some(ModelTier::Senior) => 1,
        Some(ModelTier::Junior) => 2,
        Some(ModelTier::Intern) => 3,
        None => 4,
    }
}

fn tier_group_header(group_idx: usize) -> &'static str {
    match group_idx {
        0 => "PRINCIPAL",
        1 => "SENIOR",
        2 => "JUNIOR",
        3 => "INTERN",
        _ => "OTHER",
    }
}

fn build_model_picker(ctx: &PickerContext<'_>, filter: &str, selected_in: usize) -> PickerView {
    let catalog = &ctx.setup.catalog;
    let profile = profile_of(ctx.selected_row);
    let row_key = row_key_of(ctx.selected_row);
    let profile_folded =
        (!profile.model.is_empty()).then(|| fold_model_name(catalog, &profile.model));
    let current_model = (!ctx.summary.has_explicit_tier
        && !ctx.summary.effective_model_label.is_empty())
    .then_some(ctx.summary.effective_model_label.as_str());

    let mut rows = vec![PickerDisplayRow::Header {
        label: format!("MODEL for {}", profile.name),
        count: None,
        right_brand: None,
    }];
    let mut choices = Vec::new();
    let mut checked_index = None;

    struct ModelGroupItem<'a> {
        entry: &'a ModelEntry,
        scored: Option<(bool, super::score::FieldMatch<ModelField>)>,
    }
    let mut groups: [Vec<ModelGroupItem<'_>>; 5] = Default::default();
    for entry in catalog.entries() {
        let group = tier_group_index(entry.display_tier);
        if filter.is_empty() {
            groups[group].push(ModelGroupItem {
                entry,
                scored: None,
            });
        } else if let Some(matched) = score_model(filter, entry) {
            let exact = entry.name.eq_ignore_ascii_case(filter)
                || entry
                    .id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(filter));
            groups[group].push(ModelGroupItem {
                entry,
                scored: Some((exact, matched)),
            });
        }
    }

    let mut group_order: Vec<usize> = (0..5).filter(|&g| !groups[g].is_empty()).collect();
    if !filter.is_empty() {
        for &g in &group_order {
            groups[g].sort_by_key(|item| {
                item.scored
                    .as_ref()
                    .map(|(exact, m)| Reverse((*exact, m.rank())))
            });
        }
        group_order.sort_by_key(|&g| {
            let best = groups[g].first().and_then(|item| {
                item.scored
                    .as_ref()
                    .map(|(exact, m)| (*exact, m.matched.class))
            });
            (Reverse(best), g)
        });
    }

    for g in group_order {
        rows.push(PickerDisplayRow::Header {
            label: tier_group_header(g).to_owned(),
            count: None,
            right_brand: None,
        });
        for item in &groups[g] {
            let entry = item.entry;
            let scored = &item.scored;
            let idx = choices.len();
            let checked = current_model == Some(entry.name.as_str());
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            let is_profile_model = profile_folded == Some(entry.name.as_str());
            let (name_indices, tag) = match scored {
                Some((_, m)) => match m.field {
                    ModelField::Name => (
                        m.matched.indices.clone(),
                        is_profile_model.then_some(ModelTag::Profile),
                    ),
                    ModelField::Id => (
                        Vec::new(),
                        entry.id.as_ref().map(|id| ModelTag::Matched {
                            text: id.clone(),
                            indices: m.matched.indices.clone(),
                        }),
                    ),
                    ModelField::Alias(alias_idx) => (
                        Vec::new(),
                        entry.aliases.get(alias_idx).map(|alias| ModelTag::Matched {
                            text: alias.clone(),
                            indices: m.matched.indices.clone(),
                        }),
                    ),
                },
                None => (Vec::new(), is_profile_model.then_some(ModelTag::Profile)),
            };
            let provider = provider_column_for(profile, &entry.name, entry.provider.as_deref());
            choices.push(PickerChoice::ModelEntry(entry.name.clone()));
            rows.push(PickerDisplayRow::Model {
                selectable_idx: idx,
                checked,
                name: entry.name.clone(),
                name_indices,
                tag,
                provider,
            });
        }
    }

    // `↺` row, last, only when the profile has no concrete model.
    let show_reset = profile.model.is_empty()
        && (profile.tier.is_some()
            || row_key.is_none_or(|k| k.model().is_none() && k.tier().is_none()));
    if show_reset {
        let reset_label = match profile.tier {
            Some(tier) => format!("↺ profile tier {tier}"),
            None => "↺ provider default".to_owned(),
        };
        let reset_match = if filter.is_empty() {
            Some(Vec::new())
        } else {
            fuzzy_match(filter, &reset_label).map(|m| m.indices)
        };
        if let Some(indices) = reset_match {
            let idx = choices.len();
            let checked = match profile.tier {
                Some(tier) => ctx.summary.effective_model_label == format!("tier {tier}"),
                None => ctx.summary.effective_model_label.is_empty(),
            };
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(PickerChoice::ModelReset);
            rows.push(PickerDisplayRow::ModelReset {
                selectable_idx: idx,
                checked,
                label: reset_label,
                indices,
            });
        }
    }

    let mut notice = None;
    if choices.is_empty() && !filter.is_empty() {
        let described = catalog.describe(filter);
        let provider = described
            .provider
            .as_deref()
            .and_then(|prov| provider_column_for(profile, filter, Some(prov)));
        choices.push(PickerChoice::ModelUnknown(filter.to_owned()));
        rows.push(PickerDisplayRow::ModelUnknown {
            selectable_idx: 0,
            filter: filter.to_owned(),
            provider,
        });
        let suggestion = nearest_catalog_model(catalog, filter);
        let text = match suggestion {
            Some(s) => {
                format!(
                    "{filter} is not a model RimZ knows: did you mean {s}? Enter uses it as written"
                )
            }
            None => format!("{filter} is not a model RimZ knows; Enter uses it as written"),
        };
        notice = Some(Notice {
            tone: NoticeTone::Warn,
            text,
        });
    }

    let selected = (!choices.is_empty()).then(|| selected_in.min(choices.len() - 1));
    let details_extra = selected
        .and_then(|idx| choices.get(idx))
        .map(|choice| model_facts_lines(catalog, profile, choice))
        .unwrap_or_default();

    PickerView {
        rows,
        choices,
        selected,
        checked_index,
        notice,
        invalid_where_name: false,
        empty_message: None,
        details_extra,
    }
}

fn model_facts_lines(
    catalog: &ModelCatalog,
    profile: &Profile,
    choice: &PickerChoice,
) -> Vec<String> {
    let profile_kind = profile.brand_key().unwrap_or(&profile.kind);
    match choice {
        PickerChoice::ModelEntry(name) => {
            let entry = catalog.describe(name);
            let mut head_parts = vec![entry.name.as_str()];
            if let Some(id) = entry.id.as_deref() {
                head_parts.push(id);
            }
            if let Some(prov) = entry.provider.as_deref() {
                head_parts.push(prov);
            }
            let line1 = head_parts.join(" · ");
            let line2 = match (entry.display_tier, entry.tier_source) {
                (Some(tier), Some(DisplayTierSource::Routing)) => format!("routed in {tier}"),
                (
                    Some(tier),
                    Some(
                        DisplayTierSource::BuiltinDisplay
                        | DisplayTierSource::ConfigDisplay
                        | DisplayTierSource::Inherited,
                    ),
                ) => format!("display tier {tier} · not in routing"),
                _ => "not in routing".to_owned(),
            };
            let line3 = match entry.effort.status {
                EffortAuthority::None => "takes no effort".to_owned(),
                EffortAuthority::Unchecked => match entry.provider.as_deref() {
                    Some(prov) => format!("effort not checked for {prov}"),
                    None => "effort not checked".to_owned(),
                },
                EffortAuthority::Authoritative => {
                    let range = match (entry.effort.levels.first(), entry.effort.levels.last()) {
                        (Some(first), Some(last)) if first != last => format!("{first}–{last}"),
                        (Some(only), _) => only.clone(),
                        (None, _) => String::new(),
                    };
                    match entry.effort.default.as_deref() {
                        Some(def) => format!("effort {range}, checked · default {def}"),
                        None => format!("effort {range}, checked"),
                    }
                }
            };
            let line4 = if entry.fast {
                "fast: yes".to_owned()
            } else if let Some(prov) = entry.provider.as_deref() {
                format!("fast: not on {prov}")
            } else {
                "fast: no".to_owned()
            };
            vec![line1, line2, line3, line4]
        }
        PickerChoice::ModelUnknown(spelling) => {
            let described = catalog.describe(spelling);
            let line1 = format!("{spelling} · not a model RimZ knows");
            let line2 = if let Some(runtime) = profile.brand_key().and_then(find_runtime)
                && let Some(switched) = ModelCatalog::switches_provider(runtime, spelling)
            {
                format!("runs on {switched}")
            } else if !profile_kind.is_empty() {
                format!("runs on {profile_kind}, the profile's provider")
            } else if let Some(prov) = described.provider.as_deref() {
                format!("runs on {prov}")
            } else {
                "provider determined at launch".to_owned()
            };
            vec![line1, line2]
        }
        PickerChoice::ModelReset => {
            let line = match profile.tier {
                Some(tier) => format!("uses profile tier {tier}"),
                None if !profile_kind.is_empty() => format!("uses {profile_kind}'s default model"),
                None => "uses provider default model".to_owned(),
            };
            vec![line]
        }
        _ => Vec::new(),
    }
}

fn build_effort_picker(ctx: &PickerContext<'_>, filter: &str, selected_in: usize) -> PickerView {
    let model_label = if ctx.summary.effective_model_label.is_empty() {
        "model"
    } else {
        ctx.summary.effective_model_label.as_str()
    };
    let provider = ctx.summary.effective_provider.as_str();
    let right_brand = (!provider.is_empty()).then(|| {
        let brand = (provider != "command").then(|| provider.to_owned());
        (provider.to_owned(), brand)
    });

    let authoritative = ctx.summary.effort_status == EffortAuthority::Authoritative;
    let header_label = if authoritative {
        format!("EFFORT on {model_label}")
    } else {
        format!("EFFORT on {model_label} · not checked")
    };

    let mut rows = vec![PickerDisplayRow::Header {
        label: header_label,
        count: None,
        right_brand,
    }];
    let mut choices = Vec::new();
    let mut checked_index = None;

    let mut levels: Vec<(String, Option<String>)> = Vec::new();
    if let Some(described) = ctx.summary.described_model.as_ref() {
        for level in &described.effort.levels {
            let note = (ctx.summary.baseline_effort.as_deref() == Some(level.as_str()))
                .then(|| "default".to_owned());
            levels.push((level.clone(), note));
        }
        if authoritative
            && let Some(lowered) = described.effort.max_runs_as.as_deref()
            && !levels.iter().any(|(l, _)| l == "max")
        {
            levels.push((
                "max".to_owned(),
                Some(format!("runs as {lowered}, with a warning")),
            ));
        }
    } else {
        for level in ["low", "medium", "high", "xhigh", "max"] {
            let note = (ctx.summary.baseline_effort.as_deref() == Some(level))
                .then(|| "default".to_owned());
            levels.push((level.to_owned(), note));
        }
    }

    let current_effort = ctx.summary.effective_effort.as_deref();
    for (level, note) in levels {
        let indices = if filter.is_empty() {
            Vec::new()
        } else if let Some(m) = fuzzy_match(filter, &level) {
            m.indices
        } else {
            continue;
        };
        let idx = choices.len();
        let checked = current_effort == Some(level.as_str());
        if checked && checked_index.is_none() {
            checked_index = Some(idx);
        }
        choices.push(PickerChoice::Effort(level.clone()));
        rows.push(PickerDisplayRow::Effort {
            selectable_idx: idx,
            checked,
            level,
            indices,
            note,
            as_written: false,
        });
    }

    if choices.is_empty() && !filter.is_empty() && !authoritative {
        choices.push(PickerChoice::Effort(filter.to_owned()));
        rows.push(PickerDisplayRow::Effort {
            selectable_idx: 0,
            checked: false,
            level: format!("+ use {filter} as written"),
            indices: Vec::new(),
            note: None,
            as_written: true,
        });
    }

    let empty_message = choices.is_empty().then_some("no matching effort");
    let selected = (!choices.is_empty()).then(|| selected_in.min(choices.len() - 1));
    let details_extra = if authoritative {
        vec![format!("levels checked by RimZ for {model_label}")]
    } else {
        let prov = if provider.is_empty() {
            "this provider"
        } else {
            provider
        };
        vec![format!(
            "{prov} passes any level as typed; type one that is not listed to use it"
        )]
    };

    PickerView {
        rows,
        choices,
        selected,
        checked_index,
        notice: None,
        invalid_where_name: false,
        empty_message,
        details_extra,
    }
}

fn agent_count_for_tree(cards: &[Candidate], tree: &super::launch::Tree) -> usize {
    let norm_tree = normalize_path_lexical(&tree.path);
    cards
        .iter()
        .filter(|card| {
            card.agent
                && match card.checkout.as_deref() {
                    Some(checkout) => normalize_path_lexical(checkout) == norm_tree,
                    None => {
                        card.worktree != rimz::ids::LaneName::TRUNK && card.worktree == tree.name
                    }
                }
        })
        .count()
}

fn root_label(setup: &LaunchSetup) -> String {
    setup.root.file_name().map_or_else(
        || setup.root.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn is_checked_where(ctx: &PickerContext<'_>, choice: &PickerChoice) -> bool {
    let same_path = |a: &std::path::Path, b: &std::path::Path| {
        normalize_path_lexical(a) == normalize_path_lexical(b)
    };
    match &ctx.summary.place {
        None => match (&ctx.opener_place.place, choice) {
            (Place::Root, PickerChoice::WhereRoot) => true,
            (Place::Tree(a), PickerChoice::WhereTree(b)) => a == b,
            (Place::Cwd(a), PickerChoice::WhereCwd(b)) => same_path(a, b),
            (Place::New, PickerChoice::WhereNewUnnamed) => true,
            _ => false,
        },
        Some(OwnedPlace::Worktree { name, from_trunk }) => {
            if name.is_empty() {
                matches!(choice, PickerChoice::WhereNewUnnamed)
            } else if *from_trunk {
                matches!(choice, PickerChoice::WhereNewNamed(n) if n == name)
                    || matches!(choice, PickerChoice::WhereNewUnnamed)
            } else {
                matches!(choice, PickerChoice::WhereTree(t) if t == name)
            }
        }
        Some(OwnedPlace::Cwd(path)) => match choice {
            PickerChoice::WhereRoot => same_path(path, &ctx.setup.root),
            PickerChoice::WhereCwd(other) => same_path(path, other),
            PickerChoice::WhereTree(name) => ctx
                .setup
                .trees
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|tree| tree.name == *name)
                .is_some_and(|tree| same_path(path, &tree.path)),
            _ => false,
        },
    }
}

fn build_where_picker(ctx: &PickerContext<'_>, filter: &str, selected_in: usize) -> PickerView {
    let trees = ctx.setup.trees.as_deref().unwrap_or_default();
    let root_name = root_label(ctx.setup);
    let opener = ctx.opener_place;

    let opener_choice = match &opener.place {
        Place::Root => PickerChoice::WhereRoot,
        Place::Tree(name) => PickerChoice::WhereTree(name.clone()),
        Place::Cwd(path) => PickerChoice::WhereCwd(path.clone()),
        Place::New => PickerChoice::WhereNewUnnamed,
    };
    let opener_note = if opener.place == Place::Root {
        "current checkout · root"
    } else {
        "current checkout"
    };

    // Split managed trees (excluding opener if opener is a tree) into AGENTS HERE and OTHER
    // WORKTREES.
    let mut active_trees: Vec<(&super::launch::Tree, usize)> = Vec::new();
    let mut other_trees: Vec<&super::launch::Tree> = Vec::new();
    for tree in trees {
        if matches!(&opener.place, Place::Tree(open_name) if open_name == &tree.name) {
            continue;
        }
        let count = agent_count_for_tree(ctx.cards, tree);
        if count > 0 {
            active_trees.push((tree, count));
        } else {
            other_trees.push(tree);
        }
    }
    active_trees.sort_by(|(a, ca), (b, cb)| cb.cmp(ca).then_with(|| a.name.cmp(&b.name)));
    other_trees.sort_by(|a, b| a.name.cmp(&b.name));

    let mut rows = Vec::new();
    let mut choices = Vec::new();
    let mut checked_index = None;
    let mut notice = None;
    let mut invalid_where_name = false;

    if filter.is_empty() {
        rows.push(PickerDisplayRow::Header {
            label: "WHERE".to_owned(),
            count: None,
            right_brand: None,
        });
        // 1. Opener checkout
        {
            let idx = choices.len();
            let checked = is_checked_where(ctx, &opener_choice);
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(opener_choice);
            rows.push(PickerDisplayRow::Where {
                selectable_idx: idx,
                checked,
                label: opener.label.clone(),
                label_indices: Vec::new(),
                note: opener_note.to_owned(),
                note_indices: Vec::new(),
            });
        }
        // 2. `+ new worktree` (second, when in a git repo)
        if ctx.setup.trees.is_some() {
            let idx = choices.len();
            let choice = PickerChoice::WhereNewUnnamed;
            let checked = is_checked_where(ctx, &choice);
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(choice);
            rows.push(PickerDisplayRow::Where {
                selectable_idx: idx,
                checked,
                label: "+ new worktree".to_owned(),
                label_indices: Vec::new(),
                note: "from trunk · type to name it".to_owned(),
                note_indices: Vec::new(),
            });
        }
        // 3. Root checkout (when not the opener)
        if opener.place != Place::Root {
            let idx = choices.len();
            let choice = PickerChoice::WhereRoot;
            let checked = is_checked_where(ctx, &choice);
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(choice);
            rows.push(PickerDisplayRow::Where {
                selectable_idx: idx,
                checked,
                label: root_name,
                label_indices: Vec::new(),
                note: "root checkout".to_owned(),
                note_indices: Vec::new(),
            });
        }
        if !active_trees.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: "AGENTS HERE".to_owned(),
                count: Some(active_trees.len()),
                right_brand: None,
            });
            for (tree, count) in active_trees {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(tree.name.clone());
                let checked = is_checked_where(ctx, &choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                choices.push(choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: tree.name.clone(),
                    label_indices: Vec::new(),
                    note: if count == 1 {
                        "1 agent".to_owned()
                    } else {
                        format!("{count} agents")
                    },
                    note_indices: Vec::new(),
                });
            }
        }
        if !other_trees.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: "OTHER WORKTREES".to_owned(),
                count: Some(other_trees.len()),
                right_brand: None,
            });
            for tree in other_trees {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(tree.name.clone());
                let checked = is_checked_where(ctx, &choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                choices.push(choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: tree.name.clone(),
                    label_indices: Vec::new(),
                    note: String::new(),
                    note_indices: Vec::new(),
                });
            }
        }
    } else {
        // Non-empty filter: check exact match against existing places first.
        let parsed_new = rimz::worktree::parse_requested_name(filter);
        let parsed_dashed = parsed_new.as_ref().ok().map(|req| req.name.as_str());
        let is_exact_existing = opener.label == filter
            || (opener.place != Place::Root && root_name == filter)
            || trees
                .iter()
                .any(|tree| tree.name == filter || parsed_dashed == Some(tree.name.as_str()));

        struct WhereGroupItem {
            choice: PickerChoice,
            label: String,
            label_indices: Vec<usize>,
            note: String,
            note_indices: Vec<usize>,
        }
        let mut where_group: Vec<WhereGroupItem> = Vec::new();
        if !is_exact_existing && ctx.setup.trees.is_some() {
            match parsed_new {
                Ok(req) => match rimz::worktree::admit_fresh_name(&req.name) {
                    Ok(()) => {
                        where_group.push(WhereGroupItem {
                            choice: PickerChoice::WhereNewNamed(filter.to_owned()),
                            label: format!("+ new worktree {filter}"),
                            label_indices: Vec::new(),
                            note: "from trunk".to_owned(),
                            note_indices: Vec::new(),
                        });
                    }
                    Err(err) => {
                        invalid_where_name = true;
                        notice = Some(Notice {
                            tone: NoticeTone::Alarm,
                            text: err.to_string(),
                        });
                    }
                },
                Err(err) => {
                    invalid_where_name = true;
                    notice = Some(Notice {
                        tone: NoticeTone::Alarm,
                        text: err.to_string(),
                    });
                }
            }
        }

        if let Some(m) = score_where(filter, &opener.label, &opener.branch) {
            let (label_indices, note, note_indices) = match m.field {
                WhereField::Name => (m.matched.indices, opener_note.to_owned(), Vec::new()),
                WhereField::Branch => (
                    Vec::new(),
                    format!("branch {}", opener.branch),
                    m.matched.indices.iter().map(|&i| i + 7).collect(),
                ),
            };
            where_group.push(WhereGroupItem {
                choice: opener_choice,
                label: opener.label.clone(),
                label_indices,
                note,
                note_indices,
            });
        }
        if opener.place != Place::Root
            && let Some(m) = score_where(filter, &root_name, "")
        {
            where_group.push(WhereGroupItem {
                choice: PickerChoice::WhereRoot,
                label: root_name,
                label_indices: m.matched.indices,
                note: "root checkout".to_owned(),
                note_indices: Vec::new(),
            });
        }

        let mut matched_active = Vec::new();
        for (tree, count) in active_trees {
            if let Some(m) = score_where(filter, &tree.name, &tree.branch) {
                let exact = tree.name == filter;
                matched_active.push((Reverse((exact, m.rank())), tree, count, m));
            }
        }
        matched_active.sort_by_key(|(rank, _, _, _)| *rank);

        let mut matched_other = Vec::new();
        for tree in other_trees {
            if let Some(m) = score_where(filter, &tree.name, &tree.branch) {
                let exact = tree.name == filter;
                matched_other.push((Reverse((exact, m.rank())), tree, m));
            }
        }
        matched_other.sort_by_key(|(rank, _, _)| *rank);

        if !where_group.is_empty() || invalid_where_name {
            rows.push(PickerDisplayRow::Header {
                label: "WHERE".to_owned(),
                count: None,
                right_brand: None,
            });
            for item in where_group {
                let idx = choices.len();
                let checked = is_checked_where(ctx, &item.choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                choices.push(item.choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: item.label,
                    label_indices: item.label_indices,
                    note: item.note,
                    note_indices: item.note_indices,
                });
            }
        }
        if !matched_active.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: "AGENTS HERE".to_owned(),
                count: Some(matched_active.len()),
                right_brand: None,
            });
            for (_, tree, count, m) in matched_active {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(tree.name.clone());
                let checked = is_checked_where(ctx, &choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                let base_note = if count == 1 {
                    "1 agent".to_owned()
                } else {
                    format!("{count} agents")
                };
                let (label_indices, note, note_indices) = match m.field {
                    WhereField::Name => (m.matched.indices, base_note, Vec::new()),
                    WhereField::Branch => {
                        let prefix = format!("{base_note} · branch ");
                        let shift = prefix.chars().count();
                        (
                            Vec::new(),
                            format!("{prefix}{}", tree.branch),
                            m.matched.indices.iter().map(|&i| i + shift).collect(),
                        )
                    }
                };
                choices.push(choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: tree.name.clone(),
                    label_indices,
                    note,
                    note_indices,
                });
            }
        }
        if !matched_other.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: "OTHER WORKTREES".to_owned(),
                count: Some(matched_other.len()),
                right_brand: None,
            });
            for (_, tree, m) in matched_other {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(tree.name.clone());
                let checked = is_checked_where(ctx, &choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                let (label_indices, note, note_indices) = match m.field {
                    WhereField::Name => (m.matched.indices, String::new(), Vec::new()),
                    WhereField::Branch => (
                        Vec::new(),
                        format!("branch {}", tree.branch),
                        m.matched.indices.iter().map(|&i| i + 7).collect(),
                    ),
                };
                choices.push(choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: tree.name.clone(),
                    label_indices,
                    note,
                    note_indices,
                });
            }
        }
    }

    let selected = (!choices.is_empty()).then(|| selected_in.min(choices.len() - 1));
    let empty_message = (choices.is_empty() && !invalid_where_name).then_some("no matching place");

    PickerView {
        rows,
        choices,
        selected,
        checked_index,
        notice,
        invalid_where_name,
        empty_message,
        details_extra: Vec::new(),
    }
}

fn build_open_picker(ctx: &PickerContext<'_>, filter: &str, selected_in: usize) -> PickerView {
    let pane_target = match ctx.opener_label {
        Some(handle) if !handle.is_empty() => format!("pane beside {handle}"),
        _ => "pane beside the opener".to_owned(),
    };

    let mut items = vec![
        (
            PickerChoice::Open {
                placement: None,
                bg: false,
            },
            "new tab".to_owned(),
            "default".to_owned(),
        ),
        (
            PickerChoice::Open {
                placement: None,
                bg: true,
            },
            "new tab, stay here".to_owned(),
            "--bg".to_owned(),
        ),
    ];
    if ctx.opener_known {
        items.push((
            PickerChoice::Open {
                placement: Some(Placement::NewPane),
                bg: false,
            },
            pane_target.clone(),
            "--new-pane".to_owned(),
        ));
        items.push((
            PickerChoice::Open {
                placement: Some(Placement::NewPane),
                bg: true,
            },
            format!("{pane_target}, stay here"),
            "--new-pane --bg".to_owned(),
        ));
    }

    let current_is_pane = ctx.summary.placement == Some(Placement::NewPane);
    let current_bg = ctx.summary.bg;

    let mut rows = vec![PickerDisplayRow::Header {
        label: "OPEN".to_owned(),
        count: None,
        right_brand: None,
    }];
    let mut choices = Vec::new();
    let mut checked_index = None;

    for (choice, label, right) in items {
        let (label_indices, right_indices) = if filter.is_empty() {
            (Vec::new(), Vec::new())
        } else if let Some(m) = score_option(filter, &label, &right) {
            match m.field {
                OptionField::Label => (m.matched.indices, Vec::new()),
                OptionField::Detail => (Vec::new(), m.matched.indices),
            }
        } else {
            continue;
        };
        let idx = choices.len();
        let checked = match &choice {
            PickerChoice::Open { placement, bg } => {
                (placement.as_ref() == Some(&Placement::NewPane)) == current_is_pane
                    && *bg == current_bg
            }
            _ => false,
        };
        if checked && checked_index.is_none() {
            checked_index = Some(idx);
        }
        choices.push(choice);
        rows.push(PickerDisplayRow::Option {
            selectable_idx: idx,
            checked,
            label,
            label_indices,
            label_warn: false,
            right,
            right_indices,
        });
    }

    if !ctx.opener_known && (filter.is_empty() || fuzzy_match(filter, "pane").is_some()) {
        rows.push(PickerDisplayRow::Info(
            "no pane offered: the palette does not know its opener".to_owned(),
        ));
    }

    let selected = (!choices.is_empty()).then(|| selected_in.min(choices.len() - 1));
    let empty_message = choices.is_empty().then_some("no matching option");

    PickerView {
        rows,
        choices,
        selected,
        checked_index,
        notice: None,
        invalid_where_name: false,
        empty_message,
        details_extra: Vec::new(),
    }
}

fn build_mode_picker(ctx: &PickerContext<'_>, filter: &str, selected_in: usize) -> PickerView {
    let items = [
        (None, "profile default", "", false),
        (
            Some(PermissionMode::Ask),
            "ask",
            "asks before tool use",
            false,
        ),
        (
            Some(PermissionMode::AutoApprove),
            "auto-approve",
            "approves on eligible providers",
            false,
        ),
        (
            Some(PermissionMode::Yolo),
            "yolo",
            "skips permission prompts",
            true,
        ),
    ];

    let mut rows = vec![PickerDisplayRow::Header {
        label: "MODE".to_owned(),
        count: None,
        right_brand: None,
    }];
    let mut choices = Vec::new();
    let mut checked_index = None;

    for (mode, label, detail, warn) in items {
        let (label_indices, right_indices) = if filter.is_empty() {
            (Vec::new(), Vec::new())
        } else if let Some(m) = score_option(filter, label, detail) {
            match m.field {
                OptionField::Label => (m.matched.indices, Vec::new()),
                OptionField::Detail => (Vec::new(), m.matched.indices),
            }
        } else {
            continue;
        };
        let idx = choices.len();
        let checked = ctx.summary.mode == mode;
        if checked && checked_index.is_none() {
            checked_index = Some(idx);
        }
        choices.push(PickerChoice::Mode(mode));
        rows.push(PickerDisplayRow::Option {
            selectable_idx: idx,
            checked,
            label: label.to_owned(),
            label_indices,
            label_warn: warn,
            right: detail.to_owned(),
            right_indices,
        });
    }

    let selected = (!choices.is_empty()).then(|| selected_in.min(choices.len() - 1));
    let empty_message = choices.is_empty().then_some("no matching option");

    PickerView {
        rows,
        choices,
        selected,
        checked_index,
        notice: None,
        invalid_where_name: false,
        empty_message,
        details_extra: Vec::new(),
    }
}

fn build_fast_picker(ctx: &PickerContext<'_>, filter: &str, selected_in: usize) -> PickerView {
    let items = [
        (None, "profile default", ""),
        (Some(true), "on", "--fast"),
        (Some(false), "off", "--no-fast"),
    ];

    let mut rows = vec![PickerDisplayRow::Header {
        label: "FAST".to_owned(),
        count: None,
        right_brand: None,
    }];
    let mut choices = Vec::new();
    let mut checked_index = None;

    for (fast, label, flag) in items {
        let (label_indices, right_indices) = if filter.is_empty() {
            (Vec::new(), Vec::new())
        } else if let Some(m) = score_option(filter, label, flag) {
            match m.field {
                OptionField::Label => (m.matched.indices, Vec::new()),
                OptionField::Detail => (Vec::new(), m.matched.indices),
            }
        } else {
            continue;
        };
        let idx = choices.len();
        let checked = ctx.summary.fast == fast;
        if checked && checked_index.is_none() {
            checked_index = Some(idx);
        }
        choices.push(PickerChoice::Fast(fast));
        rows.push(PickerDisplayRow::Option {
            selectable_idx: idx,
            checked,
            label: label.to_owned(),
            label_indices,
            label_warn: false,
            right: flag.to_owned(),
            right_indices,
        });
    }

    let selected = (!choices.is_empty()).then(|| selected_in.min(choices.len() - 1));
    let empty_message = choices.is_empty().then_some("no matching option");

    PickerView {
        rows,
        choices,
        selected,
        checked_index,
        notice: None,
        invalid_where_name: false,
        empty_message,
        details_extra: Vec::new(),
    }
}

/// Applies `choice` to `raw_query` (the text after `+`) strictly through `draft::set_flag`,
/// returning `(updated_raw, removal_notice)`.
pub(super) fn apply_choice_to_query(
    raw_query: &str,
    ctx: &PickerContext<'_>,
    choice: &PickerChoice,
) -> (String, Option<Notice>) {
    let catalog = &ctx.setup.catalog;
    let profile = profile_of(ctx.selected_row);
    let row_key = row_key_of(ctx.selected_row);
    let mut raw = raw_query.to_owned();
    let mut notices: Vec<String> = Vec::new();

    match choice {
        PickerChoice::ModelEntry(name) | PickerChoice::ModelUnknown(name) => {
            let folded = fold_model_name(catalog, name);
            let row_has_tier = row_key.is_some_and(|k| k.tier().is_some())
                || (row_key.is_none() && profile.model.is_empty() && profile.tier.is_some());
            let row_baseline = row_key
                .and_then(|k| k.model())
                .map(|m| fold_model_name(catalog, m))
                .or_else(|| {
                    (!row_has_tier && !profile.model.is_empty())
                        .then(|| fold_model_name(catalog, &profile.model))
                });
            if !row_has_tier && row_baseline == Some(folded) {
                raw = set_flag(&raw, Slot::Model, None);
            } else {
                raw = set_flag(&raw, Slot::Model, Some(name));
            }
            if let Some(tier) = ctx.summary.query_slots.tier {
                raw = set_flag(&raw, Slot::Tier, None);
                notices.push(format!("--tier {tier} replaced by --model {name}"));
            }
            apply_model_pick_removals(&mut raw, &mut notices, ctx, profile, name);
        }
        PickerChoice::ModelReset => {
            raw = set_flag(&raw, Slot::Model, None);
            match profile.tier {
                Some(tier)
                    if row_key.is_some_and(|k| k.model().is_some() || k.tier() != Some(tier)) =>
                {
                    let tier_str = tier.to_string();
                    raw = set_flag(&raw, Slot::Tier, Some(&tier_str));
                }
                _ => {
                    raw = set_flag(&raw, Slot::Tier, None);
                }
            }
            if let Some(fast_on) = ctx.summary.query_slots.fast {
                let kind = profile.brand_key().unwrap_or(&profile.kind);
                if !provider_supports_fast(kind) {
                    raw = set_flag(&raw, Slot::Fast, None);
                    let flag = if fast_on { "--fast" } else { "--no-fast" };
                    let prov = if kind.is_empty() {
                        "this provider"
                    } else {
                        kind
                    };
                    notices.push(format!("{prov} has no fast mode; {flag} removed"));
                }
            }
        }
        PickerChoice::Effort(level) => {
            if ctx.summary.baseline_effort.as_deref() == Some(level.as_str()) {
                raw = set_flag(&raw, Slot::Effort, None);
            } else {
                raw = set_flag(&raw, Slot::Effort, Some(level));
            }
        }
        PickerChoice::WhereRoot => {
            let flag = if ctx.opener_place.place == Place::Root {
                None
            } else {
                place_flag_text(&Place::Cwd(ctx.setup.root.clone()))
            };
            raw = set_flag(&raw, Slot::Place, flag.as_deref());
            if ctx.summary.query_slots.place_is_cwd && ctx.opener_place.place == Place::Root {
                notices.push("--cwd removed".to_owned());
            }
        }
        PickerChoice::WhereTree(name) => {
            let flag = if matches!(&ctx.opener_place.place, Place::Tree(open) if open == name) {
                None
            } else {
                place_flag_text(&Place::Tree(name.clone()))
            };
            raw = set_flag(&raw, Slot::Place, flag.as_deref());
            if ctx.summary.query_slots.place_is_cwd {
                match flag.as_deref() {
                    Some(f) => notices.push(format!("--cwd replaced by {f}")),
                    None => notices.push("--cwd removed".to_owned()),
                }
            }
        }
        PickerChoice::WhereCwd(path) => {
            let same = matches!(
                &ctx.opener_place.place,
                Place::Cwd(open) if normalize_path_lexical(open) == normalize_path_lexical(path)
            );
            let flag = (!same)
                .then(|| place_flag_text(&Place::Cwd(path.clone())))
                .flatten();
            raw = set_flag(&raw, Slot::Place, flag.as_deref());
        }
        PickerChoice::WhereNewUnnamed => {
            let flag = if ctx.opener_place.place == Place::New {
                None
            } else {
                Some("-w --from-trunk".to_owned())
            };
            raw = set_flag(&raw, Slot::Place, flag.as_deref());
            if ctx.summary.query_slots.place_is_cwd {
                match flag.as_deref() {
                    Some(f) => notices.push(format!("--cwd replaced by {f}")),
                    None => notices.push("--cwd removed".to_owned()),
                }
            }
        }
        PickerChoice::WhereNewNamed(name) => {
            let flag = if name.starts_with('-') {
                format!("{} --from-trunk", quote_word(&format!("--worktree={name}")))
            } else {
                format!("-w {} --from-trunk", quote_word(name))
            };
            raw = set_flag(&raw, Slot::Place, Some(&flag));
            if ctx.summary.query_slots.place_is_cwd {
                notices.push(format!("--cwd replaced by {flag}"));
            }
        }
        PickerChoice::Open { placement, bg } => {
            let placement_flag = match placement {
                Some(Placement::NewPane) => Some("--new-pane"),
                _ => None,
            };
            let bg_flag = bg.then_some("--bg");
            raw = set_flag(&raw, Slot::Placement, placement_flag);
            raw = set_flag(&raw, Slot::Background, bg_flag);
        }
        PickerChoice::Mode(mode) => {
            let row_mode = row_key.and_then(|k| k.mode());
            let flag = match mode {
                Some(m) if row_mode != Some(*m) => permission_mode_flag(*m),
                _ => None,
            };
            raw = set_flag(&raw, Slot::Mode, flag);
        }
        PickerChoice::Fast(fast) => {
            let row_fast = row_key.and_then(|k| k.fast());
            let flag = match fast {
                Some(v) if row_fast != Some(*v) => Some(if *v { "--fast" } else { "--no-fast" }),
                _ => None,
            };
            raw = set_flag(&raw, Slot::Fast, flag);
        }
    }

    if raw.trim().is_empty() {
        raw.clear();
    }
    let notice = (!notices.is_empty()).then(|| Notice {
        tone: NoticeTone::Warn,
        text: notices.join(" · "),
    });
    (raw, notice)
}

fn apply_model_pick_removals(
    raw: &mut String,
    notices: &mut Vec<String>,
    ctx: &PickerContext<'_>,
    profile: &Profile,
    model_name: &str,
) {
    let catalog = &ctx.setup.catalog;
    let described = catalog.describe(model_name);
    let profile_kind = profile.brand_key().unwrap_or(&profile.kind);
    let effective_provider = if let Some(runtime) = profile.brand_key().and_then(find_runtime)
        && let Some(switched) = ModelCatalog::switches_provider(runtime, model_name)
    {
        switched.to_owned()
    } else if !profile_kind.is_empty() {
        profile_kind.to_owned()
    } else {
        described.provider.clone().unwrap_or_default()
    };
    let supports_fast = if described.provider.is_some() {
        described.fast
    } else if !effective_provider.is_empty() {
        provider_supports_fast(&effective_provider)
    } else {
        false
    };

    if let Some(effort) = ctx.summary.query_slots.effort.as_deref() {
        match described.effort.status {
            EffortAuthority::None => {
                *raw = set_flag(raw, Slot::Effort, None);
                notices.push(format!(
                    "{model_name} takes no effort; --effort {effort} removed"
                ));
            }
            EffortAuthority::Authoritative => {
                let accepted = described.effort.levels.iter().any(|l| l == effort)
                    || (effort == "max" && described.effort.max_runs_as.is_some());
                if !accepted {
                    *raw = set_flag(raw, Slot::Effort, None);
                    match described.effort.default.as_deref() {
                        Some(def) => notices.push(format!(
                            "{model_name} does not take {effort}; effort is its default, {def}"
                        )),
                        None => notices.push(format!(
                            "{model_name} does not take {effort}; --effort {effort} removed"
                        )),
                    }
                }
            }
            EffortAuthority::Unchecked => {}
        }
    }

    if let Some(fast_on) = ctx.summary.query_slots.fast
        && !supports_fast
    {
        *raw = set_flag(raw, Slot::Fast, None);
        let flag = if fast_on { "--fast" } else { "--no-fast" };
        let prov = if effective_provider.is_empty() {
            "this provider"
        } else {
            effective_provider.as_str()
        };
        notices.push(format!("{prov} has no fast mode; {flag} removed"));
    }
}

/// Applies the inline text value of `Name` or `Prompt` to `raw_query` strictly via
/// `draft::set_flag`.
pub(super) fn apply_text_field_to_query(raw_query: &str, kind: FormField, text: &str) -> String {
    let slot = match kind {
        FormField::Name => Slot::Name,
        FormField::Prompt => Slot::Prompt,
        _ => return raw_query.to_owned(),
    };
    let value = (!text.is_empty()).then_some(text);
    let mut updated = set_flag(raw_query, slot, value);
    if updated.trim().is_empty() {
        updated.clear();
    }
    updated
}
