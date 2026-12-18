use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;

use rimz::agents::definition::PermissionMode;
use rimz::agents::{DisplayTierSource, EffortAuthority, ModelCatalog, ModelEntry};
use rimz::config::tiers::ModelTier;
use rimz::launcher::placement::Placement;
use rimz::worktree::WorktreeClass;

use crate::cli::agents_cmd::draft::{Slot, TeamSlot, quote_word, set_flag, set_team_flag};

use super::launch::{
    LaunchSetup, Place, PlaceOption, Profile, Team, fast_flag, fold_model_name, mode_display,
    open_pane_label, open_tab_label, place_flag_text, provider_brand_key, resolve_cwd_path,
    resolve_provider_and_fast, root_checkout_name, same_path, split_new_query, strip_launch_prefix,
    switched_provider, team_open_label, worktree_flag_text,
};
use super::model::{Candidate, InputMode, Notice, NoticeTone, SelectedNewRow};
use super::new_draft::{
    CachedWorktreeClass, DefaultPlace, DraftSummary, LiveTeamLane, NO_PANE_TO_SPLIT, OwnedPlace,
    cached_worktree_class, collect_live_team_lanes, nearest_catalog_model, strip_long_flag_value,
};
use super::score::{
    ModelField, OptionField, WhereField, fuzzy_match, score_model, score_option, score_where,
};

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

    pub(super) const fn first(summary: &DraftSummary) -> Self {
        if summary.is_team {
            Self::Where
        } else {
            Self::Model
        }
    }

    pub(super) fn is_available(self, summary: &DraftSummary) -> bool {
        if summary.is_team {
            return matches!(self, Self::Where | Self::Open | Self::Prompt);
        }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveField {
    pub(super) kind: FormField,
    pub(super) text: String,
    pub(super) selected: Option<PickerChoice>,
    pub(super) scroll: usize,
    pub(super) return_input_mode: InputMode,
    pub(super) touched: bool,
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
    Open { pane: bool, bg: bool },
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
    Unavailable {
        label: &'static str,
        reason: &'static str,
    },
    Info(String),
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
            Self::Header { .. } | Self::Unavailable { .. } | Self::Info(_) => None,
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
    pub(super) opener_split: Option<&'a str>,
    pub(super) cards: &'a [Candidate],
    pub(super) worktree_classes: &'a HashMap<String, CachedWorktreeClass>,
}

fn resolve_picker_selected(
    choices: &[PickerChoice],
    selected: Option<&PickerChoice>,
) -> Option<usize> {
    if choices.is_empty() {
        return None;
    }
    selected
        .and_then(|target| choices.iter().position(|choice| choice == target))
        .or(Some(0))
}

pub(super) fn build_picker_view(ctx: &PickerContext<'_>, active: &ActiveField) -> PickerView {
    let selected = active.selected.as_ref();
    match active.kind {
        FormField::Model => build_model_picker(ctx, &active.text, selected),
        FormField::Effort => build_effort_picker(ctx, &active.text, selected),
        FormField::Where => build_where_picker(ctx, &active.text, selected),
        FormField::Open => build_open_picker(ctx, &active.text, selected),
        FormField::Mode => build_mode_picker(ctx, &active.text, selected),
        FormField::Fast => build_fast_picker(ctx, &active.text, selected),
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
        FormField::Prompt => PickerView {
            rows: Vec::new(),
            choices: Vec::new(),
            selected: None,
            checked_index: None,
            notice: None,
            invalid_where_name: false,
            empty_message: None,
            details_extra: Vec::new(),
        },
    }
}

fn provider_column_for(
    profile: &Profile,
    model_spelling: &str,
    catalog_provider: Option<&str>,
) -> Option<(String, Option<String>)> {
    if let Some(switched) = switched_provider(profile, model_spelling) {
        return Some((format!("→ {switched}"), Some(switched.to_owned())));
    }
    catalog_provider.map(|prov| (prov.to_owned(), provider_brand_key(prov)))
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

fn build_model_picker(
    ctx: &PickerContext<'_>,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    let catalog = &ctx.setup.catalog;
    let Some(profile) = ctx.selected_row.profile() else {
        return PickerView {
            rows: Vec::new(),
            choices: Vec::new(),
            selected: None,
            checked_index: None,
            notice: None,
            invalid_where_name: false,
            empty_message: None,
            details_extra: Vec::new(),
        };
    };
    let row_key = ctx.selected_row.row_key();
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

    let show_reset = profile.tier.is_some()
        || (profile.model.is_empty()
            && ctx.summary.harness.is_none()
            && row_key.is_none_or(|k| k.model().is_none() && k.tier().is_none()));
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

    let selected = resolve_picker_selected(&choices, selected_in);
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
            let resolved = resolve_provider_and_fast(profile, catalog, Some(spelling), None, None);
            let line1 = format!("{spelling} · not a model RimZ knows");
            let line2 = if resolved.switches {
                format!("runs on {}", resolved.provider)
            } else if !profile_kind.is_empty() {
                format!("runs on {profile_kind}, the profile's provider")
            } else if !resolved.provider.is_empty() {
                format!("runs on {}", resolved.provider)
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

fn build_effort_picker(
    ctx: &PickerContext<'_>,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    let model_label = if ctx.summary.effective_model_label.is_empty() {
        "model"
    } else {
        ctx.summary.effective_model_label.as_str()
    };
    let provider = ctx.summary.effective_provider.as_str();
    let right_brand =
        (!provider.is_empty()).then(|| (provider.to_owned(), provider_brand_key(provider)));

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
    let selected = resolve_picker_selected(&choices, selected_in);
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
    cards
        .iter()
        .filter(|card| {
            card.agent
                && match card.checkout.as_deref() {
                    Some(checkout) => same_path(checkout, &tree.path),
                    None => {
                        card.worktree != rimz::ids::LaneName::TRUNK && card.worktree == tree.name
                    }
                }
        })
        .count()
}

fn is_checked_where(ctx: &PickerContext<'_>, choice: &PickerChoice) -> bool {
    match &ctx.summary.place {
        None => match (ctx.summary.default_place, &ctx.opener_place.place, choice) {
            (DefaultPlace::Channel, _, _) => false,
            (DefaultPlace::Root, _, PickerChoice::WhereRoot) => true,
            (DefaultPlace::Root, _, _) => false,
            (DefaultPlace::Opener, Place::Root, PickerChoice::WhereRoot) => true,
            (DefaultPlace::Opener, Place::Tree(a), PickerChoice::WhereTree(b)) => a == b,
            (DefaultPlace::Opener, Place::Cwd(a), PickerChoice::WhereCwd(b)) => same_path(a, b),
            _ => false,
        },
        Some(OwnedPlace::Worktree { name, from_trunk }) => {
            if name.is_empty() {
                matches!(choice, PickerChoice::WhereNewUnnamed)
            } else if cached_worktree_class(ctx.worktree_classes, name)
                == Some(WorktreeClass::Unmanaged)
            {
                matches!(choice, PickerChoice::WhereTree(t) if t == name)
            } else if let Some(tree) = ctx.setup.tree_for(name) {
                matches!(choice, PickerChoice::WhereTree(t) if t == &tree.name)
            } else if cached_worktree_class(ctx.worktree_classes, name)
                == Some(WorktreeClass::Managed)
            {
                matches!(choice, PickerChoice::WhereTree(t) if t == name)
            } else if *from_trunk {
                matches!(choice, PickerChoice::WhereNewNamed(n) if n == name)
            } else {
                matches!(choice, PickerChoice::WhereTree(t) if t == name)
            }
        }
        Some(OwnedPlace::Cwd(path)) => {
            let resolved = resolve_cwd_path(path, &ctx.setup.root);
            match choice {
                PickerChoice::WhereRoot => same_path(&resolved, &ctx.setup.root),
                PickerChoice::WhereCwd(other) => same_path(&resolved, other),
                PickerChoice::WhereTree(name) => ctx
                    .setup
                    .trees
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|tree| tree.name == *name)
                    .is_some_and(|tree| same_path(&resolved, &tree.path)),
                _ => false,
            }
        }
    }
}

fn build_where_picker(
    ctx: &PickerContext<'_>,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    if let SelectedNewRow::Team(team) = ctx.selected_row {
        return build_team_where_picker(ctx, team, filter, selected_in);
    }
    let trees = ctx.setup.trees.as_deref().unwrap_or_default();
    let root_name = root_checkout_name(&ctx.setup.root);
    let opener = ctx.opener_place;

    let opener_choice = match &opener.place {
        Place::Root => PickerChoice::WhereRoot,
        Place::Tree(name) => PickerChoice::WhereTree(name.clone()),
        Place::Cwd(path) => PickerChoice::WhereCwd(path.clone()),
    };
    let opener_note = if opener.place == Place::Root {
        "current checkout · root"
    } else {
        "current checkout"
    };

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
            if let Some(OwnedPlace::Worktree { name, from_trunk }) = &ctx.summary.place
                && !name.is_empty()
            {
                let class = cached_worktree_class(ctx.worktree_classes, name);
                if class == Some(WorktreeClass::Unmanaged) {
                    let idx = choices.len();
                    let choice = PickerChoice::WhereTree(name.clone());
                    let checked = is_checked_where(ctx, &choice);
                    if checked && checked_index.is_none() {
                        checked_index = Some(idx);
                    }
                    choices.push(choice);
                    rows.push(PickerDisplayRow::Where {
                        selectable_idx: idx,
                        checked,
                        label: name.clone(),
                        label_indices: Vec::new(),
                        note: "not managed".to_owned(),
                        note_indices: Vec::new(),
                    });
                } else if *from_trunk
                    && ctx.setup.tree_for(name).is_none()
                    && class != Some(WorktreeClass::Managed)
                {
                    let idx = choices.len();
                    let choice = PickerChoice::WhereNewNamed(name.clone());
                    let checked = is_checked_where(ctx, &choice);
                    if checked && checked_index.is_none() {
                        checked_index = Some(idx);
                    }
                    choices.push(choice);
                    rows.push(PickerDisplayRow::Where {
                        selectable_idx: idx,
                        checked,
                        label: format!("+ new worktree {name}"),
                        label_indices: Vec::new(),
                        note: "from trunk".to_owned(),
                        note_indices: Vec::new(),
                    });
                }
            }
        }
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
        let parsed_new = rimz::worktree::parse_requested_name(filter);
        let canonical_filter = parsed_new
            .as_ref()
            .ok()
            .map(|req| req.name.as_str())
            .filter(|name| *name != filter);
        let is_exact_existing = opener.label == filter
            || (opener.place != Place::Root && root_name == filter)
            || ctx.setup.tree_for(filter).is_some();

        struct WhereGroupItem {
            choice: PickerChoice,
            label: String,
            label_indices: Vec<usize>,
            note: String,
            note_indices: Vec<usize>,
        }
        let mut where_group: Vec<WhereGroupItem> = Vec::new();
        if !is_exact_existing && ctx.setup.trees.is_some() {
            let filter_class = cached_worktree_class(ctx.worktree_classes, filter);
            if filter_class == Some(WorktreeClass::Unmanaged) {
                let target = parsed_new
                    .as_ref()
                    .map_or(filter, |req| req.name.as_str())
                    .to_owned();
                where_group.push(WhereGroupItem {
                    choice: PickerChoice::WhereTree(target.clone()),
                    label: target,
                    label_indices: Vec::new(),
                    note: "not managed".to_owned(),
                    note_indices: Vec::new(),
                });
            } else if filter_class == Some(WorktreeClass::Managed) {
                let target = parsed_new
                    .as_ref()
                    .map_or(filter, |req| req.name.as_str())
                    .to_owned();
                where_group.push(WhereGroupItem {
                    choice: PickerChoice::WhereTree(target.clone()),
                    label: target,
                    label_indices: Vec::new(),
                    note: String::new(),
                    note_indices: Vec::new(),
                });
            } else {
                match &parsed_new {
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
        }

        let score_place = |name: &str, branch: &str| {
            score_where(filter, name, branch)
                .or_else(|| canonical_filter.and_then(|canon| score_where(canon, name, branch)))
        };

        if let Some(m) = score_place(&opener.label, &opener.branch) {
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
            && let Some(m) = score_place(&root_name, "")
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
            if let Some(m) = score_place(&tree.name, &tree.branch) {
                let exact = tree.name == filter || canonical_filter == Some(tree.name.as_str());
                matched_active.push((Reverse((exact, m.rank())), tree, count, m));
            }
        }
        matched_active.sort_by_key(|(rank, _, _, _)| *rank);

        let mut matched_other = Vec::new();
        for tree in other_trees {
            if let Some(m) = score_place(&tree.name, &tree.branch) {
                let exact = tree.name == filter || canonical_filter == Some(tree.name.as_str());
                matched_other.push((Reverse((exact, m.rank())), tree, m));
            }
        }
        matched_other.sort_by_key(|(rank, _, _)| *rank);

        if !where_group.is_empty() {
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

    let selected = resolve_picker_selected(&choices, selected_in);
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

fn find_live_lane<'a>(live_lanes: &'a [(LiveTeamLane, String)], name: &str) -> Option<&'a str> {
    let canonical = rimz::worktree::parse_requested_name(name)
        .ok()
        .map(|req| req.name);
    live_lanes
        .iter()
        .find(|(lane, _)| lane.name == name || canonical.as_deref() == Some(lane.name.as_str()))
        .map(|(lane, _)| lane.name.as_str())
}

fn is_checked_team_where(
    ctx: &PickerContext<'_>,
    live_lanes: &[(LiveTeamLane, String)],
    choice: &PickerChoice,
) -> bool {
    match &ctx.summary.place {
        None => {
            ctx.summary.default_place == DefaultPlace::Root
                && matches!(choice, PickerChoice::WhereRoot)
        }
        Some(OwnedPlace::Worktree { name, .. }) => {
            if name.is_empty() {
                matches!(choice, PickerChoice::WhereNewUnnamed)
            } else if let Some(lane) = find_live_lane(live_lanes, name) {
                matches!(choice, PickerChoice::WhereTree(t) if t == lane)
            } else if let Some(tree) = ctx.setup.tree_for(name) {
                matches!(choice, PickerChoice::WhereTree(t) if t == &tree.name)
            } else if matches!(
                cached_worktree_class(ctx.worktree_classes, name),
                Some(WorktreeClass::Unmanaged | WorktreeClass::Managed)
            ) {
                matches!(choice, PickerChoice::WhereTree(t) if t == name)
            } else {
                matches!(choice, PickerChoice::WhereNewNamed(n) if n == name)
            }
        }
        Some(OwnedPlace::Cwd(_)) => false,
    }
}

fn build_team_where_picker(
    ctx: &PickerContext<'_>,
    team: &Team,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    let trees = ctx.setup.trees.as_deref().unwrap_or_default();
    let root_name = root_checkout_name(&ctx.setup.root);
    let root_note = format!("room checkout, lane #{}", team.name);

    let live_lanes: Vec<(LiveTeamLane, String)> = collect_live_team_lanes(ctx.cards, team)
        .into_iter()
        .map(|lane| {
            let branch = ctx
                .setup
                .tree_for(&lane.name)
                .map_or_else(|| lane.branch.clone(), |tree| tree.branch.clone());
            (lane, branch)
        })
        .collect();

    let mut other_trees: Vec<&super::launch::Tree> = trees
        .iter()
        .filter(|tree| !live_lanes.iter().any(|(lane, _)| lane.name == tree.name))
        .collect();
    other_trees.sort_by(|a, b| a.name.cmp(&b.name));

    let mut rows = Vec::new();
    let mut choices = Vec::new();
    let mut checked_index = None;
    let mut notice = None;
    let mut invalid_where_name = false;

    if filter.is_empty() {
        if ctx.setup.trees.is_some() {
            let idx = choices.len();
            let choice = PickerChoice::WhereNewUnnamed;
            let checked = is_checked_team_where(ctx, &live_lanes, &choice);
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(choice);
            rows.push(PickerDisplayRow::Where {
                selectable_idx: idx,
                checked,
                label: "+ new worktree".to_owned(),
                label_indices: Vec::new(),
                note: "name generated · from trunk".to_owned(),
                note_indices: Vec::new(),
            });
        }
        {
            let idx = choices.len();
            let choice = PickerChoice::WhereRoot;
            let checked = is_checked_team_where(ctx, &live_lanes, &choice);
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(choice);
            rows.push(PickerDisplayRow::Where {
                selectable_idx: idx,
                checked,
                label: root_name,
                label_indices: Vec::new(),
                note: root_note,
                note_indices: Vec::new(),
            });
        }
        if ctx.setup.trees.is_some()
            && let Some(OwnedPlace::Worktree { name, .. }) = &ctx.summary.place
            && !name.is_empty()
            && ctx.setup.tree_for(name).is_none()
            && find_live_lane(&live_lanes, name).is_none()
        {
            let idx = choices.len();
            let (choice, label, note) = match cached_worktree_class(ctx.worktree_classes, name) {
                Some(WorktreeClass::Unmanaged) => (
                    PickerChoice::WhereTree(name.clone()),
                    name.clone(),
                    "not managed".to_owned(),
                ),
                Some(WorktreeClass::Managed) => (
                    PickerChoice::WhereTree(name.clone()),
                    name.clone(),
                    String::new(),
                ),
                Some(WorktreeClass::New) | None => (
                    PickerChoice::WhereNewNamed(name.clone()),
                    format!("+ new worktree {name}"),
                    "from trunk".to_owned(),
                ),
            };
            let checked = is_checked_team_where(ctx, &live_lanes, &choice);
            if checked && checked_index.is_none() {
                checked_index = Some(idx);
            }
            choices.push(choice);
            rows.push(PickerDisplayRow::Where {
                selectable_idx: idx,
                checked,
                label,
                label_indices: Vec::new(),
                note,
                note_indices: Vec::new(),
            });
        }
        if !live_lanes.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: format!("{} RUNS HERE", team.name.to_ascii_uppercase()),
                count: None,
                right_brand: None,
            });
            for (lane, _) in &live_lanes {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(lane.name.clone());
                let checked = is_checked_team_where(ctx, &live_lanes, &choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                choices.push(choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: lane.name.clone(),
                    label_indices: Vec::new(),
                    note: lane.picker_note(
                        team.leader_role(),
                        ctx.summary.prompt.as_deref(),
                        ctx.summary.bg,
                    ),
                    note_indices: Vec::new(),
                });
            }
        }
        if !other_trees.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: "OTHER WORKTREES".to_owned(),
                count: None,
                right_brand: None,
            });
            for tree in other_trees {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(tree.name.clone());
                let checked = is_checked_team_where(ctx, &live_lanes, &choice);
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
        let parsed_new = rimz::worktree::parse_requested_name(filter);
        let canonical_filter = parsed_new
            .as_ref()
            .ok()
            .map(|req| req.name.as_str())
            .filter(|name| *name != filter);
        let is_exact_existing = root_name == filter
            || find_live_lane(&live_lanes, filter).is_some()
            || ctx.setup.tree_for(filter).is_some();

        struct TeamWhereItem {
            choice: PickerChoice,
            label: String,
            label_indices: Vec<usize>,
            note: String,
            note_indices: Vec<usize>,
        }
        let mut top_items: Vec<TeamWhereItem> = Vec::new();
        if !is_exact_existing && ctx.setup.trees.is_some() {
            let filter_class = cached_worktree_class(ctx.worktree_classes, filter);
            if filter_class == Some(WorktreeClass::Unmanaged) {
                let target = parsed_new
                    .as_ref()
                    .map_or(filter, |req| req.name.as_str())
                    .to_owned();
                top_items.push(TeamWhereItem {
                    choice: PickerChoice::WhereTree(target.clone()),
                    label: target,
                    label_indices: Vec::new(),
                    note: "not managed".to_owned(),
                    note_indices: Vec::new(),
                });
            } else if filter_class == Some(WorktreeClass::Managed) {
                let target = parsed_new
                    .as_ref()
                    .map_or(filter, |req| req.name.as_str())
                    .to_owned();
                top_items.push(TeamWhereItem {
                    choice: PickerChoice::WhereTree(target.clone()),
                    label: target,
                    label_indices: Vec::new(),
                    note: String::new(),
                    note_indices: Vec::new(),
                });
            } else {
                match &parsed_new {
                    Ok(req) => match rimz::worktree::admit_fresh_name(&req.name) {
                        Ok(()) => {
                            top_items.push(TeamWhereItem {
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
        }

        let score_place = |name: &str, branch: &str| {
            score_where(filter, name, branch)
                .or_else(|| canonical_filter.and_then(|canon| score_where(canon, name, branch)))
        };

        if let Some(m) = score_place(&root_name, "") {
            top_items.push(TeamWhereItem {
                choice: PickerChoice::WhereRoot,
                label: root_name,
                label_indices: m.matched.indices,
                note: root_note,
                note_indices: Vec::new(),
            });
        }

        let mut matched_live = Vec::new();
        for (lane, branch) in &live_lanes {
            if let Some(m) = score_place(&lane.name, branch) {
                let exact = lane.name == filter || canonical_filter == Some(lane.name.as_str());
                matched_live.push((Reverse((exact, m.rank())), lane, branch, m));
            }
        }
        matched_live.sort_by_key(|(rank, _, _, _)| *rank);

        let mut matched_other = Vec::new();
        for tree in other_trees {
            if let Some(m) = score_place(&tree.name, &tree.branch) {
                let exact = tree.name == filter || canonical_filter == Some(tree.name.as_str());
                matched_other.push((Reverse((exact, m.rank())), tree, m));
            }
        }
        matched_other.sort_by_key(|(rank, _, _)| *rank);

        for item in top_items {
            let idx = choices.len();
            let checked = is_checked_team_where(ctx, &live_lanes, &item.choice);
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
        if !matched_live.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: format!("{} RUNS HERE", team.name.to_ascii_uppercase()),
                count: None,
                right_brand: None,
            });
            for (_, lane, branch, m) in matched_live {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(lane.name.clone());
                let checked = is_checked_team_where(ctx, &live_lanes, &choice);
                if checked && checked_index.is_none() {
                    checked_index = Some(idx);
                }
                let (label_indices, note, note_indices) = match m.field {
                    WhereField::Name => (
                        m.matched.indices,
                        lane.picker_note(
                            team.leader_role(),
                            ctx.summary.prompt.as_deref(),
                            ctx.summary.bg,
                        ),
                        Vec::new(),
                    ),
                    WhereField::Branch => {
                        let (note, shift) = lane.branch_note(branch);
                        (
                            Vec::new(),
                            note,
                            m.matched.indices.iter().map(|&i| i + shift).collect(),
                        )
                    }
                };
                choices.push(choice);
                rows.push(PickerDisplayRow::Where {
                    selectable_idx: idx,
                    checked,
                    label: lane.name.clone(),
                    label_indices,
                    note,
                    note_indices,
                });
            }
        }
        if !matched_other.is_empty() {
            rows.push(PickerDisplayRow::Header {
                label: "OTHER WORKTREES".to_owned(),
                count: None,
                right_brand: None,
            });
            for (_, tree, m) in matched_other {
                let idx = choices.len();
                let choice = PickerChoice::WhereTree(tree.name.clone());
                let checked = is_checked_team_where(ctx, &live_lanes, &choice);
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

    let selected = resolve_picker_selected(&choices, selected_in);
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

fn build_open_picker(
    ctx: &PickerContext<'_>,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    let is_team = matches!(ctx.selected_row, SelectedNewRow::Team(_));
    let tab_label = if is_team {
        team_open_label
    } else {
        open_tab_label
    };
    let mut items = vec![
        (
            PickerChoice::Open {
                pane: false,
                bg: false,
            },
            tab_label(false).to_owned(),
            "default",
        ),
        (
            PickerChoice::Open {
                pane: false,
                bg: true,
            },
            tab_label(true).to_owned(),
            "--bg",
        ),
    ];
    if !is_team && let Some(opener) = ctx.opener_split {
        items.extend([
            (
                PickerChoice::Open {
                    pane: true,
                    bg: false,
                },
                open_pane_label(false, Some(opener)),
                "--new-pane",
            ),
            (
                PickerChoice::Open {
                    pane: true,
                    bg: true,
                },
                open_pane_label(true, Some(opener)),
                "--new-pane --bg",
            ),
        ]);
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
        } else if let Some(m) = score_option(filter, &label, right) {
            match m.field {
                OptionField::Label => (m.matched.indices, Vec::new()),
                OptionField::Detail => (Vec::new(), m.matched.indices),
            }
        } else {
            continue;
        };
        let idx = choices.len();
        let checked = matches!(&choice, PickerChoice::Open { pane, bg } if *pane == current_is_pane && *bg == current_bg);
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
            right: right.to_owned(),
            right_indices,
        });
    }

    let unavailable_pane = !is_team
        && ctx.opener_split.is_none()
        && (filter.is_empty() || score_option(filter, "new pane", NO_PANE_TO_SPLIT).is_some());
    if unavailable_pane {
        rows.push(PickerDisplayRow::Unavailable {
            label: "new pane",
            reason: NO_PANE_TO_SPLIT,
        });
    }
    let has_info_row = is_team
        && (filter.is_empty()
            || fuzzy_match(filter, "tab").is_some()
            || fuzzy_match(filter, "pane").is_some());
    if has_info_row {
        rows.push(PickerDisplayRow::Info(
            "a team opens in its own tab".to_owned(),
        ));
    }

    let selected = resolve_picker_selected(&choices, selected_in);
    let empty_message =
        (choices.is_empty() && !has_info_row && !unavailable_pane).then_some("no matching option");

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

fn build_mode_picker(
    ctx: &PickerContext<'_>,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    let show_default = ctx
        .selected_row
        .row_key()
        .and_then(|key| key.mode())
        .is_none();
    let mut items = Vec::with_capacity(4);
    if show_default {
        items.push((None, "profile default", "", false));
    }
    for (mode, detail) in [
        (PermissionMode::Ask, "asks before tool use"),
        (
            PermissionMode::AutoApprove,
            "approves on eligible providers",
        ),
        (PermissionMode::Yolo, "skips permission prompts"),
    ] {
        if let Some(meta) = mode_display(mode) {
            items.push((Some(mode), meta.label, detail, meta.warn));
        }
    }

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

    let selected = resolve_picker_selected(&choices, selected_in);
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

fn build_fast_picker(
    ctx: &PickerContext<'_>,
    filter: &str,
    selected_in: Option<&PickerChoice>,
) -> PickerView {
    let show_default = ctx.summary.query_slots.overrides_model
        || ctx
            .selected_row
            .row_key()
            .and_then(|key| key.fast())
            .is_none();
    let items = [
        (None, "profile default", ""),
        (Some(true), "on", fast_flag(true)),
        (Some(false), "off", fast_flag(false)),
    ];

    let mut rows = vec![PickerDisplayRow::Header {
        label: "FAST".to_owned(),
        count: None,
        right_brand: None,
    }];
    let mut choices = Vec::new();
    let mut checked_index = None;

    for (fast, label, flag) in items {
        if fast.is_none() && !show_default {
            continue;
        }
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

    let selected = resolve_picker_selected(&choices, selected_in);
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

pub(super) fn apply_choice_to_query(
    raw_query: &str,
    ctx: &PickerContext<'_>,
    choice: &PickerChoice,
) -> (String, Option<Notice>) {
    if matches!(ctx.selected_row, SelectedNewRow::Team(_)) {
        return apply_team_choice_to_query(raw_query, ctx, choice);
    }
    let catalog = &ctx.setup.catalog;
    let Some(profile) = ctx.selected_row.profile() else {
        return (raw_query.to_owned(), None);
    };
    let row_key = ctx.selected_row.row_key();
    let mut raw = raw_query.to_owned();
    let mut notices: Vec<String> = Vec::new();

    match choice {
        PickerChoice::ModelEntry(name) | PickerChoice::ModelUnknown(name) => {
            let folded = fold_model_name(catalog, name);
            let row_has_tier = row_key.is_some_and(|k| k.tier().is_some());
            let row_baseline = row_key
                .and_then(|k| k.model())
                .map(|m| fold_model_name(catalog, m))
                .or_else(|| {
                    (!row_has_tier && !profile.model.is_empty())
                        .then(|| fold_model_name(catalog, &profile.model))
                });
            let model_written =
                row_has_tier || row_baseline != Some(folded) || ctx.summary.harness.is_some();
            if model_written {
                raw = set_flag(&raw, Slot::Model, Some(name));
            } else {
                raw = set_flag(&raw, Slot::Model, None);
            }
            if let Some(tier) = ctx.summary.query_slots.tier {
                raw = set_flag(&raw, Slot::Tier, None);
                notices.push(format!("--tier {tier} replaced by --model {name}"));
            }
            apply_model_pick_removals(&mut raw, &mut notices, ctx, profile, name, model_written);
        }
        PickerChoice::ModelReset => {
            raw = set_flag(&raw, Slot::Model, None);
            let tier_written = match profile.tier {
                Some(tier)
                    if ctx.summary.harness.is_some()
                        || row_key.is_some_and(|k| {
                            k.model().is_some() || k.tier().is_some_and(|t| t != tier)
                        }) =>
                {
                    let tier_str = tier.to_string();
                    raw = set_flag(&raw, Slot::Tier, Some(&tier_str));
                    true
                }
                _ => {
                    raw = set_flag(&raw, Slot::Tier, None);
                    false
                }
            };
            let resolved = resolve_provider_and_fast(
                profile,
                catalog,
                None,
                profile.tier,
                ctx.summary.harness.as_deref(),
            );
            let fallback_label = profile
                .tier
                .map(|tier| format!("tier {tier}"))
                .unwrap_or_else(|| resolved.provider.clone());
            let target_label = resolved
                .described
                .as_ref()
                .map_or(fallback_label.as_str(), |d| d.name.as_str());
            apply_resolved_pick_removals(
                &mut raw,
                &mut notices,
                ctx,
                &resolved,
                target_label,
                tier_written,
            );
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
            apply_where_choice(
                &mut raw,
                &mut notices,
                ctx,
                flag.as_deref(),
                false,
                ctx.opener_place.place == Place::Root,
            );
        }
        PickerChoice::WhereTree(name) => {
            let flag = if matches!(&ctx.opener_place.place, Place::Tree(open) if open == name) {
                None
            } else {
                place_flag_text(&Place::Tree(name.clone()))
            };
            apply_where_choice(&mut raw, &mut notices, ctx, flag.as_deref(), true, true);
        }
        PickerChoice::WhereCwd(path) => {
            let same = matches!(&ctx.opener_place.place, Place::Cwd(open) if same_path(open, path));
            let flag = (!same)
                .then(|| place_flag_text(&Place::Cwd(path.clone())))
                .flatten();
            apply_where_choice(&mut raw, &mut notices, ctx, flag.as_deref(), false, false);
        }
        PickerChoice::WhereNewUnnamed => {
            let flag = "-w --from-trunk";
            apply_where_choice(&mut raw, &mut notices, ctx, Some(flag), true, true);
        }
        PickerChoice::WhereNewNamed(name) => {
            let base = worktree_flag_text(name);
            let flag = format!("{base} --from-trunk");
            apply_where_choice(&mut raw, &mut notices, ctx, Some(&flag), true, true);
        }
        PickerChoice::Open { pane, bg } => {
            raw = set_flag(&raw, Slot::Placement, pane.then_some("--new-pane"));
            raw = set_flag(&raw, Slot::Background, bg.then_some("--bg"));
        }
        PickerChoice::Mode(mode) => {
            let row_mode = row_key.and_then(|k| k.mode());
            let flag = mode
                .filter(|m| row_mode != Some(*m))
                .and_then(mode_display)
                .map(|meta| meta.flag);
            raw = set_flag(&raw, Slot::Mode, flag);
        }
        PickerChoice::Fast(fast) => {
            let row_fast = (!ctx.summary.query_slots.overrides_model)
                .then(|| row_key.and_then(|k| k.fast()))
                .flatten();
            let flag = match fast {
                Some(v) if row_fast != Some(*v) => Some(fast_flag(*v)),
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

fn apply_where_choice(
    raw: &mut String,
    notices: &mut Vec<String>,
    ctx: &PickerContext<'_>,
    flag: Option<&str>,
    conflicts_with_channel: bool,
    notify_cwd: bool,
) {
    let strip_channel = ctx.summary.has_channel_extra
        && (conflicts_with_channel
            || ctx.summary.default_place == DefaultPlace::Channel
            || flag.is_none());
    let channel_removed = if strip_channel {
        let (stripped, removed) = strip_long_flag_value(raw, "--channel");
        if removed {
            *raw = stripped;
        }
        removed
    } else {
        false
    };
    *raw = set_flag(raw, Slot::Existing, None);
    *raw = set_flag(raw, Slot::Place, flag);
    if notify_cwd && ctx.summary.query_slots.place_is_cwd {
        match flag {
            Some(f) => notices.push(format!("--cwd replaced by {f}")),
            None => notices.push("--cwd removed".to_owned()),
        }
    }
    if channel_removed {
        if ctx.summary.default_place == DefaultPlace::Channel {
            match flag {
                Some(f) => notices.push(format!("--channel replaced by {f}")),
                None => notices.push("--channel removed".to_owned()),
            }
        } else {
            notices.push("--channel removed".to_owned());
        }
    }
}

fn apply_model_pick_removals(
    raw: &mut String,
    notices: &mut Vec<String>,
    ctx: &PickerContext<'_>,
    profile: &Profile,
    model_name: &str,
    model_written: bool,
) {
    let resolved = resolve_provider_and_fast(
        profile,
        &ctx.setup.catalog,
        Some(model_name),
        None,
        ctx.summary.harness.as_deref(),
    );
    apply_resolved_pick_removals(raw, notices, ctx, &resolved, model_name, model_written);
}

fn apply_resolved_pick_removals(
    raw: &mut String,
    notices: &mut Vec<String>,
    ctx: &PickerContext<'_>,
    resolved: &super::launch::ProviderResolution,
    model_name: &str,
    model_written: bool,
) {
    let row_key = ctx.selected_row.row_key();
    let row_effort = row_key.and_then(|key| key.effort());
    let effort_in_draft = ctx.summary.effort.is_some();
    if let Some(effort) = ctx.summary.effort.as_deref().or(row_effort) {
        let effort_noticeable = effort_in_draft
            && (model_written
                || (ctx.summary.query_slots.effort.is_some() && row_effort != Some(effort)));
        let mut removed = false;
        if let Some(described) = resolved.described.as_ref() {
            match described.effort.status {
                EffortAuthority::None => {
                    if effort_in_draft {
                        *raw = set_flag(raw, Slot::Effort, None);
                    }
                    if effort_noticeable {
                        notices.push(format!(
                            "{model_name} takes no effort; --effort {effort} removed"
                        ));
                    }
                    removed = true;
                }
                EffortAuthority::Authoritative => {
                    let accepted = described.effort.levels.iter().any(|l| l == effort)
                        || (effort == "max" && described.effort.max_runs_as.is_some());
                    if !accepted {
                        if effort_in_draft {
                            *raw = set_flag(raw, Slot::Effort, None);
                        }
                        if effort_noticeable {
                            match described.effort.default.as_deref() {
                                Some(def) => notices.push(format!(
                                    "{model_name} does not take {effort}; effort is its default, {def}"
                                )),
                                None => notices.push(format!(
                                    "{model_name} does not take {effort}; --effort {effort} removed"
                                )),
                            }
                        }
                        removed = true;
                    }
                }
                EffortAuthority::Unchecked => {}
            }
        }
        if !removed {
            if model_written && ctx.summary.query_slots.effort.is_none() {
                *raw = set_flag(raw, Slot::Effort, Some(effort));
            } else if !model_written
                && row_effort.is_some()
                && ctx.summary.query_slots.effort.as_deref() == row_effort
            {
                *raw = set_flag(raw, Slot::Effort, None);
            }
        }
    }

    let row_fast = row_key.and_then(|key| key.fast());
    let fast_in_draft = ctx.summary.fast.is_some();
    if let Some(fast_on) = ctx.summary.fast.or(row_fast) {
        if !resolved.supports_fast {
            if fast_in_draft {
                *raw = set_flag(raw, Slot::Fast, None);
            }
            let fast_noticeable = fast_in_draft
                && (model_written
                    || (ctx.summary.query_slots.fast.is_some() && row_fast != Some(fast_on)));
            if fast_noticeable {
                let flag = fast_flag(fast_on);
                let prov = if resolved.provider.is_empty() {
                    "this provider"
                } else {
                    resolved.provider.as_str()
                };
                notices.push(format!("{prov} has no fast mode; {flag} removed"));
            }
        } else if model_written && ctx.summary.query_slots.fast.is_none() {
            *raw = set_flag(raw, Slot::Fast, Some(fast_flag(fast_on)));
        } else if !model_written && row_fast.is_some() && ctx.summary.query_slots.fast == row_fast {
            *raw = set_flag(raw, Slot::Fast, None);
        }
    }
}

fn apply_team_choice_to_query(
    raw_query: &str,
    ctx: &PickerContext<'_>,
    choice: &PickerChoice,
) -> (String, Option<Notice>) {
    let mut raw = raw_query.to_owned();
    let mut notices: Vec<String> = Vec::new();
    match choice {
        PickerChoice::WhereRoot => {
            apply_team_where_choice(&mut raw, &mut notices, ctx, None);
        }
        PickerChoice::WhereTree(name) | PickerChoice::WhereNewNamed(name) => {
            let flag = worktree_flag_text(name);
            apply_team_where_choice(&mut raw, &mut notices, ctx, Some(&flag));
        }
        PickerChoice::WhereNewUnnamed => {
            apply_team_where_choice(&mut raw, &mut notices, ctx, Some("-w"));
        }
        PickerChoice::Open { bg, .. } => {
            raw = set_team_flag(&raw, TeamSlot::Background, bg.then_some("--bg"));
        }
        _ => {}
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

fn apply_team_where_choice(
    raw: &mut String,
    notices: &mut Vec<String>,
    ctx: &PickerContext<'_>,
    flag: Option<&str>,
) {
    let channel_removed = if ctx.summary.has_channel_extra {
        let (stripped, removed) = strip_long_flag_value(raw, "--channel");
        if removed {
            *raw = stripped;
        }
        removed
    } else {
        false
    };
    *raw = set_team_flag(raw, TeamSlot::Existing, None);
    *raw = set_team_flag(raw, TeamSlot::Place, flag);
    if channel_removed {
        match flag {
            Some(f) if ctx.summary.default_place == DefaultPlace::Channel => {
                notices.push(format!("--channel replaced by {f}"));
            }
            _ => notices.push("--channel removed".to_owned()),
        }
    }
}

pub(super) fn apply_text_field_to_query(
    raw_query: &str,
    kind: FormField,
    text: &str,
    selected: &SelectedNewRow<'_>,
) -> String {
    if let SelectedNewRow::Team(team) = selected {
        if kind != FormField::Prompt {
            return raw_query.to_owned();
        }
        let value = (!text.is_empty()).then_some(text);
        let stripped = strip_launch_prefix(raw_query);
        let prefix = &raw_query[..raw_query.len() - stripped.len()];
        let mut prefix_words = prefix.split_ascii_whitespace();
        let agents_prefix = matches!(
            (prefix_words.next(), prefix_words.next()),
            (Some("rimz"), Some("agents"))
        );
        let (base, prefix) = if agents_prefix {
            (stripped, "")
        } else {
            (raw_query, prefix)
        };
        let mut updated = if value.is_some() && split_new_query(base).0.is_empty() {
            let mut seeded = String::from(prefix);
            if !seeded.is_empty() && !seeded.ends_with(char::is_whitespace) {
                seeded.push(' ');
            }
            seeded.push_str(&quote_word(&team.name));
            if !stripped.is_empty() {
                seeded.push(' ');
                seeded.push_str(stripped);
            }
            set_team_flag(&seeded, TeamSlot::Prompt, value)
        } else {
            set_team_flag(base, TeamSlot::Prompt, value)
        };
        if updated.trim().is_empty() {
            updated.clear();
        }
        return updated;
    }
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
