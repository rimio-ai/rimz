use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rimz::agents::definition::{FastSwitch, PermissionMode};
use rimz::agents::{EffortAuthority, ModelCatalog, ModelEntry, find_definition, find_runtime};
use rimz::config::tiers::ModelTier;
use rimz::config::{CombinationFields, CombinationKey, MachineConfig, PaletteConfig};
use rimz::ids::PaneId;
use rimz::launch_history::{CombinationStats, LaunchHistoryView};
use rimz::launcher::answer_channel::{
    AnswerHost, ChildMessage, LaunchAsk, LaunchReceipt, LaunchRefusal, RecvStatus,
};
use rimz::launcher::placement::Placement;
use rimz::mux::MuxBackend;
use rimz::prompt_history::PromptEntry;
use rimz::utils::path::normalize_path_lexical;
use rimz::workspace::ResolvedWorkspace;

use super::model::{
    ClosedRow, LaunchChildOutcome, SplitHostFailure, command_line, extract_failure_notice,
};
use super::new_draft::LaunchingSummary;
use super::{child_command, create_capture_file, read_captured_text};
use crate::cli::agents_cmd::draft::{DraftParse, LaunchDraft, quote_word};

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

    pub(super) fn display_model<'a>(&'a self, catalog: &'a ModelCatalog) -> Cow<'a, str> {
        if !self.model.is_empty() {
            Cow::Borrowed(fold_model_name(catalog, &self.model))
        } else if let Some(tier) = self.tier {
            Cow::Owned(format!("tier {tier}"))
        } else {
            Cow::Borrowed("")
        }
    }

    pub(super) fn model_aliases<'a>(&'a self, catalog: &'a ModelCatalog) -> Vec<&'a str> {
        if self.model.is_empty() {
            return Vec::new();
        }
        let displayed = fold_model_name(catalog, &self.model);
        let mut out = Vec::new();
        push_catalog_aliases(&mut out, displayed, &self.model, catalog);
        out
    }
}

fn push_unique<'a>(out: &mut Vec<&'a str>, exclude: &str, spelling: &'a str) {
    if !spelling.is_empty() && spelling != exclude && !out.contains(&spelling) {
        out.push(spelling);
    }
}

pub(super) fn push_catalog_aliases<'a>(
    out: &mut Vec<&'a str>,
    exclude: &str,
    spelling: &'a str,
    catalog: &'a ModelCatalog,
) {
    push_unique(out, exclude, spelling);
    if let Some(entry) = catalog.entry_for(spelling)
        && let Some(id) = entry.id.as_deref()
    {
        push_unique(out, exclude, id);
    }
}

/// A RimZ-managed worktree `-w NAME` enters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tree {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) branch: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RecentRow {
    pub(super) key: CombinationKey,
    pub(super) member_keys: Vec<CombinationKey>,
    pub(super) pinned: bool,
    pub(super) stats: Option<CombinationStats>,
}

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

fn fold_key_for_profiles(
    key: &CombinationKey,
    profiles: &[Profile],
    catalog: &ModelCatalog,
) -> CombinationKey {
    match profiles
        .iter()
        .find(|profile| profile.name == key.profile())
    {
        Some(profile) => canonicalize_pin_key(key, profile, catalog),
        None => fold_combination_key(key, catalog),
    }
}

impl FoldedHistory {
    pub(super) fn from_view(
        view: LaunchHistoryView,
        profiles: &[Profile],
        catalog: &ModelCatalog,
    ) -> Self {
        let config_path = machine_config_display_path();
        let mut pins: Vec<RecentRow> = Vec::new();
        for pin in view.pins {
            let folded = fold_key_for_profiles(&pin.key, profiles, catalog);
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
            let folded = fold_key_for_profiles(&recent.key, profiles, catalog);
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

    pub(super) fn from_unreadable_history(
        palette: &PaletteConfig,
        profiles: &[Profile],
        catalog: &ModelCatalog,
    ) -> Self {
        let config_path = machine_config_display_path();
        let mut pins: Vec<RecentRow> = Vec::new();
        for (_, key) in palette.indexed_pins() {
            let Some(profile) = profiles
                .iter()
                .find(|profile| profile.name == key.profile())
            else {
                continue;
            };
            let folded = canonicalize_pin_key(key, profile, catalog);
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

pub(super) fn machine_config_display_path() -> String {
    let path = rimz::disk::paths::rimz_home().join("config.toml");
    rimz::theme::fmt::home_relative_path(&path)
}

pub(super) fn fold_model_name<'a>(catalog: &'a ModelCatalog, spelling: &'a str) -> &'a str {
    let mut matched: Option<&'a str> = None;
    for entry in catalog.entries() {
        let hits = entry.name == spelling || entry.id.as_deref() == Some(spelling);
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

pub(super) fn strip_launch_prefix(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    let Some(after_rimz) = strip_leading_word(trimmed, "rimz") else {
        return trimmed;
    };
    if let Some(after_agents) = strip_leading_word(after_rimz, "agents") {
        return strip_leading_word(after_agents, "launch").unwrap_or(after_agents);
    }
    if let Some(after_teams) = strip_leading_word(after_rimz, "teams") {
        return strip_leading_word(after_teams, "launch").unwrap_or(after_teams);
    }
    trimmed
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentExtra {
    pub(super) text: String,
    pub(super) warn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentDisplay {
    pub(super) model: String,
    pub(super) effort: String,
    pub(super) extras: Vec<RecentExtra>,
    pub(super) provider: String,
    pub(super) brand_key: Option<String>,
}

impl RecentDisplay {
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

pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    normalize_path_lexical(left) == normalize_path_lexical(right)
}

pub(super) fn resolve_cwd_path(path: &Path, root: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if path.is_absolute() {
        normalize_path_lexical(path)
    } else {
        normalize_path_lexical(&root.join(path))
    }
}

pub(super) fn root_checkout_name(root: &Path) -> String {
    root.file_name().map_or_else(
        || root.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

pub(super) fn fast_flag(fast: bool) -> &'static str {
    if fast { "--fast" } else { "--no-fast" }
}

pub(super) fn open_tab_label(bg: bool) -> &'static str {
    if bg { "new tab, stay here" } else { "new tab" }
}

pub(super) fn open_pane_label(bg: bool, beside: Option<&str>) -> String {
    match (bg, beside) {
        (true, _) => "new pane, stay here".to_owned(),
        (false, Some(target)) => format!("new pane beside {target}"),
        (false, None) => "new pane".to_owned(),
    }
}

pub(super) fn team_open_label(bg: bool) -> &'static str {
    if bg { "stay here" } else { "new tab" }
}

pub(super) struct ModeDisplay {
    pub(super) flag: &'static str,
    pub(super) label: &'static str,
    pub(super) warn: bool,
}

pub(super) fn mode_display(mode: PermissionMode) -> Option<ModeDisplay> {
    match mode {
        PermissionMode::Ask => Some(ModeDisplay {
            flag: "--ask",
            label: "ask",
            warn: false,
        }),
        PermissionMode::AutoApprove => Some(ModeDisplay {
            flag: "--auto-approve",
            label: "auto-approve",
            warn: false,
        }),
        PermissionMode::Yolo => Some(ModeDisplay {
            flag: "--yolo",
            label: "yolo",
            warn: true,
        }),
        PermissionMode::Auto | PermissionMode::Plan => None,
    }
}

pub(super) fn provider_brand_key(provider: &str) -> Option<String> {
    (!provider.is_empty() && provider != "command").then(|| provider.to_owned())
}

pub(super) fn switched_provider(
    profile: &Profile,
    catalog: &ModelCatalog,
    model: &str,
) -> Option<&'static str> {
    let runtime = profile.brand_key().and_then(find_runtime)?;
    catalog.switches_provider(runtime, model)
}

pub(super) fn provider_supports_fast(provider: &str) -> bool {
    find_definition(provider).is_some_and(|def| {
        matches!(
            def.spec().launch.presets.fast,
            FastSwitch::Args { .. } | FastSwitch::ExtensionEnv
        )
    })
}

pub(super) struct ProviderResolution {
    pub(super) provider: String,
    pub(super) brand_key: Option<String>,
    pub(super) switches: bool,
    pub(super) described: Option<ModelEntry>,
    pub(super) supports_fast: bool,
}

pub(super) fn resolve_provider_and_fast(
    profile: &Profile,
    catalog: &ModelCatalog,
    model: Option<&str>,
    tier: Option<ModelTier>,
    harness: Option<&str>,
) -> ProviderResolution {
    let profile_kind = profile.brand_key().unwrap_or(&profile.kind);
    let effective_model =
        model.or_else(|| (tier.is_none() && !profile.model.is_empty()).then_some(&profile.model));
    let described = effective_model.map(|spelling| catalog.describe(spelling));

    let (provider, switches) = if let Some(harness) = harness {
        let kind = find_runtime(harness).map_or(harness, |rt| rt.kind());
        (
            kind.to_owned(),
            !profile_kind.is_empty() && kind != profile_kind,
        )
    } else if tier.is_some() {
        (profile_kind.to_owned(), false)
    } else if let Some(explicit) = model {
        if let Some(switched) = switched_provider(profile, catalog, explicit) {
            (switched.to_owned(), true)
        } else if !profile_kind.is_empty() {
            (profile_kind.to_owned(), false)
        } else {
            (
                described
                    .as_ref()
                    .and_then(|d| d.provider.clone())
                    .unwrap_or_default(),
                false,
            )
        }
    } else {
        (profile_kind.to_owned(), false)
    };

    let brand_key = provider_brand_key(&provider);
    let supports_fast = if let Some(entry) = described.as_ref()
        && entry.provider.is_some()
        && harness.is_none()
        && (switches || profile_kind.is_empty())
    {
        entry.fast
    } else if !provider.is_empty() {
        provider_supports_fast(&provider)
    } else {
        false
    };

    ProviderResolution {
        provider,
        brand_key,
        switches,
        described,
        supports_fast,
    }
}

pub(super) fn model_label_and_differs(
    profile: &Profile,
    catalog: &ModelCatalog,
    model: Option<&str>,
    tier: Option<ModelTier>,
) -> (String, bool) {
    let profile_model = profile.display_model(catalog);
    if let Some(explicit) = model {
        let folded = fold_model_name(catalog, explicit);
        (folded.to_owned(), folded != profile_model.as_ref())
    } else if let Some(tier) = tier {
        let label = format!("tier {tier}");
        (label.clone(), label != profile_model.as_ref())
    } else {
        (profile_model.into_owned(), false)
    }
}

pub(super) fn recent_display(
    key: &CombinationKey,
    profile: &Profile,
    catalog: &ModelCatalog,
    resolved_effort: Option<&str>,
) -> RecentDisplay {
    let (model, model_differs) = model_label_and_differs(profile, catalog, key.model(), key.tier());

    let effort = if let Some(explicit) = key.effort() {
        explicit.to_owned()
    } else if let Some(resolved) = resolved_effort {
        resolved.to_owned()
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
    if let Some(meta) = key.mode().and_then(mode_display) {
        extras.push(RecentExtra {
            text: meta.label.to_owned(),
            warn: meta.warn,
        });
    }
    if let Some(harness) = key.harness() {
        extras.push(RecentExtra {
            text: format!("via {harness}"),
            warn: false,
        });
    }

    let resolved =
        resolve_provider_and_fast(profile, catalog, key.model(), key.tier(), key.harness());

    RecentDisplay {
        model,
        effort,
        extras,
        provider: resolved.provider,
        brand_key: resolved.brand_key,
    }
}

pub(super) fn recent_model_aliases<'a>(
    row: &'a RecentRow,
    profile: &'a Profile,
    display_model: &str,
    catalog: &'a ModelCatalog,
) -> Vec<&'a str> {
    let mut out = Vec::new();
    for member in &row.member_keys {
        if let Some(model) = member.model() {
            push_unique(&mut out, display_model, model);
        }
    }
    let lookup = row
        .key
        .model()
        .or((row.key.tier().is_none() && !profile.model.is_empty()).then_some(&profile.model));
    if let Some(spelling) = lookup {
        push_catalog_aliases(&mut out, display_model, spelling, catalog);
    }
    out
}

pub(super) fn recent_entry_id(key: &CombinationKey) -> String {
    format!(
        "recent:{:?}",
        (
            key.profile(),
            key.model(),
            key.tier().map(|tier| tier.to_string()),
            key.harness(),
            key.effort(),
            key.fast(),
            key.mode(),
        )
    )
}

pub(super) fn resolve_recent_efforts(
    history: &FoldedHistory,
    machine: &MachineConfig,
    effective: Option<&rimz::config::effective::LaunchAgents>,
    room: Option<(&rimz::RuntimePaths, &rimz::StatePaths)>,
    now: Timestamp,
) -> HashMap<CombinationKey, String> {
    let keys: Vec<&CombinationKey> = history
        .pins
        .iter()
        .chain(&history.recents)
        .map(|row| &row.key)
        .filter(|key| {
            key.effort().is_none()
                && (key.model().is_some() || key.tier().is_some() || key.harness().is_some())
        })
        .collect();
    if keys.is_empty() {
        return HashMap::new();
    }
    let Some(effective) = effective else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for key in keys {
        let harness = key.harness().and_then(find_runtime);
        if key.harness().is_some() && harness.is_none() {
            continue;
        }
        let overrides = rimz::harness::seat::LaunchOverrides {
            tier: key.tier(),
            harness,
            preset: rimz::agents::LaunchPreset {
                model: key.model().map(str::to_owned),
                ..rimz::agents::LaunchPreset::default()
            },
            ..rimz::harness::seat::LaunchOverrides::default()
        };
        if let Ok(finalized) = rimz::launcher::resolve::resolve_finalized_layout(
            None,
            machine,
            effective,
            rimz::config::effective::ProfileScope::Agents,
            Some(key.profile()),
            None,
            &overrides,
            None,
            None,
            None,
            false,
            room,
            rimz::harness::plan::EmbeddedAdmission::None,
            now,
        ) {
            let mut cells = finalized.resolved.layout.agent_cells();
            if let (Some(cell), None) = (cells.next(), cells.next()) {
                out.insert(key.clone(), cell.launch.effort.clone().unwrap_or_default());
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SeatMatch {
    Role,
    Plain(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TeamSeatSpec {
    pub(super) role: String,
    pub(super) is_leader: bool,
    pub(super) kind: String,
    pub(super) model: String,
    pub(super) tier: Option<ModelTier>,
    pub(super) effort: String,
    pub(super) matcher: SeatMatch,
}

impl TeamSeatSpec {
    pub(super) fn is_role(&self) -> bool {
        matches!(self.matcher, SeatMatch::Role)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Team {
    pub(super) name: String,
    pub(super) layout: String,
    pub(super) leader: Option<String>,
    pub(super) seats: Vec<TeamSeatSpec>,
    pub(super) source: Option<String>,
}

impl Team {
    pub(super) fn leader_role(&self) -> Option<&str> {
        self.leader.as_deref().or_else(|| {
            self.seats
                .iter()
                .find(|seat| seat.is_leader)
                .map(|seat| seat.role.as_str())
        })
    }
}

pub(super) fn load_teams(
    machine: &MachineConfig,
    sources: &rimz::config::AgentSpecSources,
    effective: Option<&rimz::config::effective::LaunchAgents>,
    now: Timestamp,
) -> Vec<Team> {
    let Some(effective) = effective else {
        return Vec::new();
    };
    let teams_cfg = &effective.teams;
    let profiles_cfg = &effective.profiles;
    let mut ordered_names: Vec<String> = Vec::with_capacity(teams_cfg.0.len());
    if let Ok(recents) =
        rimz::launch_history::view_teams(now, |name| teams_cfg.0.contains_key(name))
    {
        for recent in recents {
            if !ordered_names.iter().any(|name| name == &recent.team) {
                ordered_names.push(recent.team);
            }
        }
    }
    for name in teams_cfg.0.keys() {
        if !ordered_names.iter().any(|existing| existing == name) {
            ordered_names.push(name.clone());
        }
    }
    ordered_names
        .into_iter()
        .filter_map(|name| {
            let team = teams_cfg.0.get(&name)?;
            Some(build_team_entry(
                &name,
                team,
                teams_cfg,
                profiles_cfg,
                &machine.agents.commands,
                effective.team_source(&name),
                sources,
            ))
        })
        .collect()
}

pub(super) fn layout_seat_label(cell: &rimz::harness::spec::AgentCell) -> String {
    cell.launch
        .role
        .as_deref()
        .or_else(|| {
            cell.launch
                .profile
                .as_deref()
                .map(rimz::config::public_profile_name)
        })
        .unwrap_or(cell.kind.as_str())
        .to_owned()
}

pub(super) fn resolve_team_seat_specs(
    name: &str,
    team: &rimz::config::Team,
    teams_cfg: &rimz::config::TeamsConfig,
    profiles_cfg: &rimz::config::ProfilesConfig,
    commands: &rimz::config::CommandsConfig,
) -> Result<Vec<TeamSeatSpec>, String> {
    let layout = match rimz::harness::spec::resolve_team(name, teams_cfg, profiles_cfg, commands) {
        Ok(layout) => layout,
        Err(error) => {
            if team.roles.is_empty() {
                return Err(error.to_string());
            }
            return Ok(team
                .roles
                .iter()
                .enumerate()
                .map(|(idx, binding)| {
                    let profile = rimz::harness::spec::resolve_role(binding, profiles_cfg).ok();
                    let tier = binding
                        .model
                        .is_none()
                        .then(|| {
                            profiles_cfg
                                .0
                                .get(&binding.profile)
                                .and_then(|p| p.model_tier.as_ref())
                                .map(|t| t.tier)
                        })
                        .flatten();
                    TeamSeatSpec {
                        is_leader: team.leader.as_deref() == Some(binding.role.as_str())
                            || (team.leader.is_none() && idx == 0),
                        role: binding.role.clone(),
                        kind: profile
                            .as_ref()
                            .map(|p| p.kind.to_string())
                            .unwrap_or_default(),
                        model: profile
                            .as_ref()
                            .and_then(|p| p.launch.model.clone())
                            .or_else(|| binding.model.clone())
                            .unwrap_or_default(),
                        tier,
                        effort: profile
                            .as_ref()
                            .and_then(|p| p.launch.effort.clone())
                            .or_else(|| binding.effort.clone())
                            .unwrap_or_default(),
                        matcher: SeatMatch::Role,
                    }
                })
                .collect());
        }
    };
    let leader_idx = rimz::harness::spec::prompt_leader(&layout).ok();
    let cells: Vec<&rimz::harness::spec::AgentCell> = layout.agent_cells().collect();
    let mut seats = Vec::with_capacity(cells.len());
    for binding in &team.roles {
        let Some((cell_idx, cell)) = cells
            .iter()
            .copied()
            .enumerate()
            .find(|(_, cell)| cell.launch.role.as_deref() == Some(binding.role.as_str()))
        else {
            continue;
        };
        let tier = binding
            .model
            .is_none()
            .then(|| {
                profiles_cfg
                    .0
                    .get(&binding.profile)
                    .and_then(|p| p.model_tier.as_ref())
                    .map(|t| t.tier)
            })
            .flatten();
        seats.push(TeamSeatSpec {
            is_leader: team.leader.as_deref() == Some(binding.role.as_str())
                || (team.leader.is_none() && leader_idx == Some(cell_idx)),
            role: binding.role.clone(),
            kind: cell.kind.to_string(),
            model: cell
                .launch
                .model
                .clone()
                .or_else(|| binding.model.clone())
                .unwrap_or_default(),
            tier,
            effort: cell
                .launch
                .effort
                .clone()
                .or_else(|| binding.effort.clone())
                .unwrap_or_default(),
            matcher: SeatMatch::Role,
        });
    }
    for (cell_idx, cell) in cells.into_iter().enumerate() {
        if cell.launch.role.is_some() {
            continue;
        }
        let role = layout_seat_label(cell);
        let tier = cell
            .launch
            .profile
            .as_deref()
            .and_then(|key| profiles_cfg.0.get(key))
            .and_then(|profile| profile.model_tier.as_ref())
            .map(|tier| tier.tier);
        seats.push(TeamSeatSpec {
            is_leader: (team.roles.is_empty() && team.leader.as_deref() == Some(role.as_str()))
                || (team.leader.is_none() && leader_idx == Some(cell_idx)),
            role,
            kind: cell.kind.to_string(),
            model: cell.launch.model.clone().unwrap_or_default(),
            tier,
            effort: cell.launch.effort.clone().unwrap_or_default(),
            matcher: SeatMatch::Plain(cell_idx as u32),
        });
    }
    Ok(seats)
}

fn build_team_entry(
    name: &str,
    team: &rimz::config::Team,
    teams_cfg: &rimz::config::TeamsConfig,
    profiles_cfg: &rimz::config::ProfilesConfig,
    commands: &rimz::config::CommandsConfig,
    repo_source: Option<&Path>,
    sources: &rimz::config::AgentSpecSources,
) -> Team {
    let seats =
        resolve_team_seat_specs(name, team, teams_cfg, profiles_cfg, commands).unwrap_or_default();
    let layout = team.layout.clone().unwrap_or_else(|| {
        team.roles
            .iter()
            .map(|role| role.role.as_str())
            .collect::<Vec<_>>()
            .join(",")
    });
    let source = repo_source
        .or_else(|| sources.team(name))
        .map(rimz::theme::fmt::home_relative_path)
        .or_else(|| (name == "peer").then(|| "built-in".to_owned()));
    let leader = team.leader.clone().or_else(|| {
        seats
            .iter()
            .find(|seat| seat.is_leader)
            .map(|seat| seat.role.clone())
    });
    Team {
        name: name.to_owned(),
        layout,
        leader,
        seats,
        source,
    }
}

/// What the `+` mode reads once when launch inputs are ready.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LaunchSetup {
    pub(super) profiles: Vec<Profile>,
    pub(super) teams: Vec<Team>,
    pub(super) teams_load_notice: Option<String>,
    pub(super) root: PathBuf,
    /// `None` when the room cannot hold worktrees, so no `-w` entry is offered.
    pub(super) trees: Option<Vec<Tree>>,
    pub(super) catalog: ModelCatalog,
    pub(super) history: FoldedHistory,
    pub(super) resolved_efforts: HashMap<CombinationKey, String>,
    pub(super) prompt_history_enabled: bool,
    pub(super) prompt_history: Vec<PromptEntry>,
    pub(super) prompt_history_notice: Option<super::model::Notice>,
    pub(super) editor_name: String,
    pub(super) now: Option<Timestamp>,
}

impl LaunchSetup {
    pub(super) fn now(&self) -> Timestamp {
        self.now.unwrap_or_else(Timestamp::now)
    }

    pub(super) fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.name == name)
    }

    #[cfg(test)]
    pub(super) fn team(&self, name: &str) -> Option<&Team> {
        self.teams.iter().find(|team| team.name == name)
    }

    pub(super) fn recent_display(&self, key: &CombinationKey, profile: &Profile) -> RecentDisplay {
        recent_display(
            key,
            profile,
            &self.catalog,
            self.resolved_efforts.get(key).map(String::as_str),
        )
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlaceOption {
    pub(super) place: Place,
    pub(super) label: String,
    pub(super) branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Root,
    Tree(String),
    Cwd(PathBuf),
}

pub(super) fn opener_place(setup: &LaunchSetup, current: Option<&Path>) -> PlaceOption {
    let trees = setup.trees.as_deref().unwrap_or_default();
    match current.filter(|path| !same_path(path, &setup.root)) {
        None => PlaceOption {
            place: Place::Root,
            label: root_checkout_name(&setup.root),
            branch: String::new(),
        },
        Some(path) => match trees.iter().find(|tree| same_path(&tree.path, path)) {
            Some(tree) => PlaceOption {
                place: Place::Tree(tree.name.clone()),
                label: tree.name.clone(),
                branch: tree.branch.clone(),
            },
            None => PlaceOption {
                place: Place::Cwd(path.to_owned()),
                label: path.display().to_string(),
                branch: String::new(),
            },
        },
    }
}

fn push_flag_value(args: &mut Vec<String>, flag: &str, value: &str) {
    if value.starts_with('-') {
        args.push(format!("{flag}={value}"));
    } else {
        args.push(flag.to_owned());
        args.push(value.to_owned());
    }
}

pub(super) fn place_args(place: &Place) -> Vec<String> {
    let mut args = Vec::new();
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
    }
    args
}

pub(super) fn worktree_flag_text(name: &str) -> String {
    if name.starts_with('-') {
        quote_word(&format!("--worktree={name}"))
    } else {
        format!("-w {}", quote_word(name))
    }
}

pub(super) fn place_flag_text(place: &Place) -> Option<String> {
    if let Place::Tree(name) = place {
        return Some(worktree_flag_text(name));
    }
    let args = place_args(place);
    (!args.is_empty()).then(|| {
        args.iter()
            .map(|arg| quote_word(arg))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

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
    if let Some(fast) = key.fast() {
        args.push(fast_flag(fast).to_owned());
    }
    if let Some(meta) = key.mode().and_then(mode_display) {
        args.push(meta.flag.to_owned());
    }
    args.extend(place_args(place));
    args
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TeamSeatKey {
    pub(super) team: String,
    pub(super) role: String,
    pub(super) lane: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContinueFocusTarget {
    TeamSeat {
        seat: TeamSeatKey,
        receipt_id: Option<String>,
    },
    Session {
        id: String,
        handle: String,
        label: String,
        seat: Option<Box<TeamSeatKey>>,
        receipt_id: Option<String>,
    },
}

impl ContinueFocusTarget {
    pub(super) fn team_seat(team: &str, role: &str, lane: &str) -> Self {
        Self::TeamSeat {
            seat: TeamSeatKey {
                team: team.to_owned(),
                role: role.to_owned(),
                lane: lane.to_owned(),
            },
            receipt_id: None,
        }
    }

    pub(super) fn seat(&self) -> Option<&TeamSeatKey> {
        match self {
            Self::TeamSeat { seat, .. } => Some(seat),
            Self::Session { seat, .. } => seat.as_deref(),
        }
    }

    pub(super) fn receipt_id(&self) -> Option<&str> {
        match self {
            Self::TeamSeat { receipt_id, .. } | Self::Session { receipt_id, .. } => {
                receipt_id.as_deref().filter(|id| !id.is_empty())
            }
        }
    }

    pub(super) fn with_receipt_id(mut self, id: Option<String>) -> Self {
        let id = id.filter(|id| !id.is_empty());
        match &mut self {
            Self::TeamSeat { receipt_id, .. } | Self::Session { receipt_id, .. } => {
                *receipt_id = id;
            }
        }
        self
    }

    pub(super) fn display_handle(&self) -> String {
        match self {
            Self::TeamSeat { seat, .. } => format!("@{}", seat.role),
            Self::Session { label, .. } => {
                if label.starts_with('@') {
                    label.clone()
                } else {
                    format!("@{label}")
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContinueRunKind {
    Continue,
    Reopen {
        handle: String,
        kind: String,
        is_child: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueSeatStep {
    pub(super) seat: String,
    pub(super) focus_target: ContinueFocusTarget,
    pub(super) resume_args: Vec<String>,
    pub(super) fresh_args: Option<Vec<String>>,
}

impl ContinueSeatStep {
    pub(super) fn new(team: &str, role: &str, lane: &str) -> Self {
        let seat = format!("{team}.{role}");
        Self {
            focus_target: ContinueFocusTarget::team_seat(team, role, lane),
            resume_args: vec![
                "agents".to_owned(),
                seat.clone(),
                "--continue".to_owned(),
                "-w".to_owned(),
                lane.to_owned(),
                "--bg".to_owned(),
            ],
            fresh_args: Some(vec![
                "agents".to_owned(),
                seat.clone(),
                "-w".to_owned(),
                lane.to_owned(),
                "--existing".to_owned(),
                "--bg".to_owned(),
            ]),
            seat,
        }
    }

    pub(super) fn for_reopen(row: &ClosedRow, label: &str) -> Self {
        let seat_info = match &row.agent.reopen {
            rimz::address::closed::Reopen::TeamSeat {
                team,
                role,
                worktree,
            } => Some(TeamSeatKey {
                team: team.clone(),
                role: role.clone(),
                lane: worktree.clone(),
            }),
            rimz::address::closed::Reopen::Session { .. } => row
                .agent
                .team
                .as_ref()
                .zip(row.agent.role.as_ref())
                .and_then(|(team, role)| {
                    row.agent.worktree.as_ref().map(|lane| TeamSeatKey {
                        team: team.clone(),
                        role: role.clone(),
                        lane: lane.clone(),
                    })
                }),
        };
        Self {
            seat: label.to_owned(),
            focus_target: ContinueFocusTarget::Session {
                id: row.agent.session.as_str().to_owned(),
                handle: row.agent.handle.clone(),
                label: label.to_owned(),
                seat: seat_info.map(Box::new),
                receipt_id: None,
            },
            resume_args: row.reopen_args(),
            fresh_args: None,
        }
    }

    #[cfg(test)]
    pub(super) fn without_fallback(mut self) -> Self {
        self.fresh_args = None;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinuePlan {
    pub(super) kind: ContinueRunKind,
    pub(super) team: String,
    pub(super) lane: String,
    pub(super) opener_label: String,
    pub(super) steps: Vec<ContinueSeatStep>,
    pub(super) live_roles: Vec<String>,
    pub(super) prior_outcomes: Vec<ContinueSeatOutcome>,
    pub(super) first_step_fresh_reason: Option<ContinueReason>,
}

impl ContinuePlan {
    pub(super) fn new(
        team: String,
        lane: String,
        opener_label: String,
        steps: Vec<ContinueSeatStep>,
        live_roles: Vec<String>,
    ) -> Self {
        Self {
            kind: ContinueRunKind::Continue,
            team,
            lane,
            opener_label,
            steps,
            live_roles,
            prior_outcomes: Vec::new(),
            first_step_fresh_reason: None,
        }
    }

    pub(super) fn for_reopen(row: &ClosedRow, label: String) -> Self {
        let step = ContinueSeatStep::for_reopen(row, &label);
        let (team, lane) = match step.focus_target.seat() {
            Some(seat) => (seat.team.clone(), seat.lane.clone()),
            None => (
                row.agent.team.clone().unwrap_or_default(),
                row.agent.worktree.clone().unwrap_or_default(),
            ),
        };
        Self {
            kind: ContinueRunKind::Reopen {
                handle: label.clone(),
                kind: row.agent.kind.to_string(),
                is_child: row.is_child(),
            },
            team,
            lane,
            opener_label: label,
            steps: vec![step],
            live_roles: Vec::new(),
            prior_outcomes: Vec::new(),
            first_step_fresh_reason: None,
        }
    }

    pub(super) fn is_reopen(&self) -> bool {
        matches!(self.kind, ContinueRunKind::Reopen { .. })
    }

    pub(super) fn is_reopen_child(&self) -> bool {
        matches!(self.kind, ContinueRunKind::Reopen { is_child: true, .. })
    }

    #[cfg(test)]
    pub(super) fn from_steps(steps: Vec<ContinueSeatStep>) -> Self {
        let (team, lane) = steps
            .first()
            .and_then(|step| step.focus_target.seat())
            .map(|seat| (seat.team.clone(), seat.lane.clone()))
            .unwrap_or_default();
        Self {
            kind: ContinueRunKind::Continue,
            team,
            lane,
            opener_label: "@coder".to_owned(),
            steps,
            live_roles: Vec::new(),
            prior_outcomes: Vec::new(),
            first_step_fresh_reason: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueReason {
    pub(super) short: String,
    pub(super) detail: String,
}

impl ContinueReason {
    pub(super) fn from_fresh_receipt() -> Self {
        Self {
            short: "saved session missing".to_owned(),
            detail: "its saved session is missing".to_owned(),
        }
    }

    pub(super) fn declined() -> Self {
        Self {
            short: "you answered no".to_owned(),
            detail: "You answered no to the launch question before this seat opened.".to_owned(),
        }
    }

    pub(super) fn refused() -> Self {
        Self {
            short: "launch refused".to_owned(),
            detail: "The launch refused because this worktree has work in progress.".to_owned(),
        }
    }

    pub(super) fn fresh_after_refusal() -> Self {
        Self {
            short: "launched fresh after refusal".to_owned(),
            detail: "You chose to launch this seat fresh after work in progress refused it."
                .to_owned(),
        }
    }

    pub(super) fn not_run() -> Self {
        Self {
            short: "not attempted".to_owned(),
            detail: "Not attempted because an earlier seat stopped the run.".to_owned(),
        }
    }
}

fn contains_command_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rimz ") || lower.contains("--continue") || lower.contains("--resume")
}

fn clean_clause(clause: &str, fallback: &str) -> String {
    if clause.is_empty() || contains_command_text(clause) {
        fallback.to_owned()
    } else {
        clause.to_owned()
    }
}

const CONTINUE_REASONS_MIDDLE: &[(&[&str], &str)] = &[
    (&["worktree gone"], "worktree gone"),
    (&["working directory no longer exists"], "worktree gone"),
    (&["saved working directory is gone"], "worktree gone"),
    (&["no resumable session"], "no saved session"),
    (&["session missing"], "no saved session"),
    (&["no ", "session", "found"], "no saved session"),
    (
        &["no saved working directory"],
        "no saved working directory",
    ),
    (&["parent", "is gone"], "parent session is gone"),
    (&["parent", "has ended"], "parent has ended"),
    (&["has no live pane"], "parent has no live pane"),
    (&["has no bound pane"], "parent has no live pane"),
    (&["process is still running"], "process is still running"),
];

const CONTINUE_REASONS_TAIL: &[(&[&str], &str)] = &[
    (&["is still live"], "still live"),
    (&["is already live"], "still live"),
    (&["private pid namespace"], "cannot verify seat state"),
    (&["provider-native subagent"], "provider-native subagent"),
    (&["reopened pane did not bind"], "pane did not bind"),
    (&["held by"], "held by a workflow"),
];

fn simple_continue_reason(first_clause: &str, short: &str) -> ContinueReason {
    ContinueReason {
        short: short.to_owned(),
        detail: clean_clause(first_clause, short),
    }
}

fn match_simple_reason(
    lower: &str,
    first_clause: &str,
    rules: &[(&[&str], &str)],
) -> Option<ContinueReason> {
    rules.iter().find_map(|(needles, short)| {
        needles
            .iter()
            .all(|needle| lower.contains(needle))
            .then(|| simple_continue_reason(first_clause, short))
    })
}

pub(super) fn classify_continue_reason(raw: &str) -> ContinueReason {
    let trimmed = raw.trim();
    let cleaned = trimmed.strip_prefix("error:").map_or(trimmed, str::trim);
    let first_clause = cleaned
        .split_once(';')
        .map_or(cleaned, |(head, _)| head)
        .trim();
    let second_clause = cleaned
        .split_once(';')
        .map(|(_, rest)| rest.split_once(';').map_or(rest, |(mid, _)| mid).trim());
    let lower = cleaned.to_ascii_lowercase();

    if lower.contains("nothing to resume") {
        return simple_continue_reason(first_clause, "no saved session");
    }
    if lower.contains("has no resumable session") {
        let detail = match second_clause {
            Some(second)
                if first_clause
                    .to_ascii_lowercase()
                    .starts_with("cannot continue")
                    && second
                        .to_ascii_lowercase()
                        .contains("has no resumable session")
                    && !contains_command_text(first_clause)
                    && !contains_command_text(second) =>
            {
                format!("{first_clause}: {second}")
            }
            _ => clean_clause(first_clause, "its last session cannot be resumed"),
        };
        return ContinueReason {
            short: "its last session cannot be resumed".to_owned(),
            detail,
        };
    }
    if let Some(reason) = match_simple_reason(&lower, first_clause, CONTINUE_REASONS_MIDDLE) {
        return reason;
    }
    if lower.contains("cannot resume") && lower.contains("still live:") {
        let detail = match second_clause {
            Some(second)
                if second.to_ascii_lowercase().starts_with("still live:")
                    && !contains_command_text(first_clause)
                    && !contains_command_text(second) =>
            {
                format!("{first_clause}: {second}")
            }
            _ => clean_clause(first_clause, "seat is still live"),
        };
        return ContinueReason {
            short: "seat is still live".to_owned(),
            detail,
        };
    }
    if let Some(reason) = match_simple_reason(&lower, first_clause, CONTINUE_REASONS_TAIL) {
        return reason;
    }
    let fallback = clean_clause(first_clause, "could not resume");
    ContinueReason {
        short: fallback.clone(),
        detail: fallback,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SeatOutcomeKind {
    StartedFresh { reason: ContinueReason },
    Resumed,
    NotReopened { reason: ContinueReason },
    WasLive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueSeatId {
    pub(super) seat: String,
    pub(super) focus_target: ContinueFocusTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueSeatOutcome {
    pub(super) seat: String,
    pub(super) focus_target: ContinueFocusTarget,
    pub(super) kind: SeatOutcomeKind,
}

impl ContinueSeatOutcome {
    pub(super) fn id(&self) -> ContinueSeatId {
        ContinueSeatId {
            seat: self.seat.clone(),
            focus_target: self.focus_target.clone(),
        }
    }

    pub(super) fn from_step(step: &ContinueSeatStep, kind: SeatOutcomeKind) -> Self {
        Self {
            seat: step.seat.clone(),
            focus_target: step.focus_target.clone(),
            kind,
        }
    }

    pub(super) fn was_live(team: &str, role: &str, lane: &str) -> Self {
        Self {
            seat: format!("{team}.{role}"),
            focus_target: ContinueFocusTarget::team_seat(team, role, lane),
            kind: SeatOutcomeKind::WasLive,
        }
    }

    pub(super) fn with_receipt_id(mut self, receipt_id: Option<String>) -> Self {
        self.focus_target = self.focus_target.with_receipt_id(receipt_id);
        self
    }

    pub(super) fn role(&self) -> Option<&str> {
        self.focus_target
            .seat()
            .map(|seat| seat.role.as_str())
            .filter(|role| !role.is_empty())
    }

    pub(super) fn team_and_role(&self) -> Option<(&str, &str)> {
        let seat = self.focus_target.seat()?;
        (!seat.team.is_empty() && !seat.role.is_empty())
            .then_some((seat.team.as_str(), seat.role.as_str()))
    }

    pub(super) fn display_handle(&self) -> String {
        self.focus_target.display_handle()
    }

    pub(super) fn is_focusable(&self) -> bool {
        !matches!(self.kind, SeatOutcomeKind::NotReopened { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContinueStopKind {
    Completed,
    Declined {
        seat: String,
    },
    Refused {
        seat: String,
    },
    Failed {
        seat: String,
        exit_code: Option<i32>,
        stderr: String,
        unattempted: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContinueReport {
    pub(super) kind: ContinueRunKind,
    pub(super) team: String,
    pub(super) lane: String,
    pub(super) opener_label: String,
    pub(super) seats: Vec<ContinueSeatOutcome>,
    pub(super) stop: ContinueStopKind,
}

impl ContinueReport {
    pub(super) fn is_reopen(&self) -> bool {
        matches!(self.kind, ContinueRunKind::Reopen { .. })
    }

    pub(super) fn reopen_kind(&self) -> Option<&str> {
        match &self.kind {
            ContinueRunKind::Reopen { kind, .. } if !kind.is_empty() => Some(kind.as_str()),
            _ => None,
        }
    }

    pub(super) fn is_reopen_child(&self) -> bool {
        matches!(self.kind, ContinueRunKind::Reopen { is_child: true, .. })
    }

    pub(super) fn instance_label(&self) -> String {
        match &self.kind {
            ContinueRunKind::Continue => format!("{}#{}", self.team, self.lane),
            ContinueRunKind::Reopen { handle, .. } => handle.clone(),
        }
    }

    pub(super) fn fresh_seats(&self) -> Vec<&ContinueSeatOutcome> {
        self.seats
            .iter()
            .filter(|seat| matches!(seat.kind, SeatOutcomeKind::StartedFresh { .. }))
            .collect()
    }

    pub(super) fn resumed_seats(&self) -> Vec<&ContinueSeatOutcome> {
        self.seats
            .iter()
            .filter(|seat| matches!(seat.kind, SeatOutcomeKind::Resumed))
            .collect()
    }

    pub(super) fn has_fresh(&self) -> bool {
        self.seats
            .iter()
            .any(|seat| matches!(seat.kind, SeatOutcomeKind::StartedFresh { .. }))
    }

    pub(super) fn has_started_or_resumed(&self) -> bool {
        self.seats.iter().any(|seat| {
            matches!(
                seat.kind,
                SeatOutcomeKind::StartedFresh { .. } | SeatOutcomeKind::Resumed
            )
        })
    }

    pub(super) fn started_seats(&self) -> Vec<String> {
        self.seats
            .iter()
            .filter(|seat| {
                matches!(
                    seat.kind,
                    SeatOutcomeKind::StartedFresh { .. } | SeatOutcomeKind::Resumed
                )
            })
            .map(|seat| seat.seat.clone())
            .collect()
    }

    pub(super) fn is_clean(&self) -> bool {
        matches!(self.stop, ContinueStopKind::Completed)
            && self.seats.iter().all(|seat| {
                matches!(
                    seat.kind,
                    SeatOutcomeKind::Resumed | SeatOutcomeKind::WasLive
                )
            })
    }

    pub(super) fn first_reopened_seat(&self) -> Option<&ContinueSeatOutcome> {
        self.seats
            .iter()
            .find(|seat| matches!(seat.kind, SeatOutcomeKind::Resumed))
            .or_else(|| {
                self.seats
                    .iter()
                    .find(|seat| matches!(seat.kind, SeatOutcomeKind::StartedFresh { .. }))
            })
            .or_else(|| {
                self.seats
                    .iter()
                    .find(|seat| matches!(seat.kind, SeatOutcomeKind::WasLive))
            })
    }

    pub(super) fn initial_selected(&self) -> usize {
        self.seats
            .iter()
            .position(|seat| matches!(seat.kind, SeatOutcomeKind::StartedFresh { .. }))
            .unwrap_or(0)
    }

    pub(super) fn prior_outcome_summary(&self) -> Option<String> {
        self.prior_outcome_summary_with_reason(true)
    }

    pub(super) fn prior_outcome_summary_brief(&self) -> Option<String> {
        self.prior_outcome_summary_with_reason(false)
    }

    fn prior_outcome_summary_with_reason(&self, include_reason: bool) -> Option<String> {
        let fresh = self.fresh_seats();
        let resumed = self.resumed_seats();
        match (fresh.as_slice(), resumed.as_slice()) {
            ([], []) => None,
            ([single], []) => {
                let SeatOutcomeKind::StartedFresh { reason } = &single.kind else {
                    return None;
                };
                if include_reason {
                    Some(format!("{} started fresh: {}", single.seat, reason.short))
                } else {
                    Some(format!("{} started fresh", single.seat))
                }
            }
            (many, []) => Some(format!("{} seats started fresh", many.len())),
            ([], [single]) => Some(format!("{} resumed", single.seat)),
            ([], many) => Some(format!("{} seats resumed", many.len())),
            (many_fresh, many_resumed) => {
                let fresh_part = if many_fresh.len() == 1 {
                    format!("{} started fresh", many_fresh[0].seat)
                } else {
                    format!("{} seats started fresh", many_fresh.len())
                };
                let resumed_part = if many_resumed.len() == 1 {
                    format!("{} resumed", many_resumed[0].seat)
                } else {
                    format!("{} seats resumed", many_resumed.len())
                };
                Some(format!("{fresh_part}, {resumed_part}"))
            }
        }
    }

    pub(super) fn heading(&self) -> (&'static str, ContinueHeadingTone) {
        match (&self.kind, &self.stop) {
            (ContinueRunKind::Reopen { .. }, ContinueStopKind::Declined { .. }) => {
                ("REOPEN STOPPED", ContinueHeadingTone::Warn)
            }
            (ContinueRunKind::Continue, ContinueStopKind::Declined { .. }) => {
                ("CONTINUE STOPPED", ContinueHeadingTone::Warn)
            }
            _ if self.has_fresh() => ("STARTED FRESH", ContinueHeadingTone::Warn),
            (ContinueRunKind::Reopen { .. }, ContinueStopKind::Failed { .. }) => {
                ("REOPEN FAILED", ContinueHeadingTone::Alarm)
            }
            (ContinueRunKind::Reopen { .. }, ContinueStopKind::Refused { .. }) => {
                ("REOPEN ABORTED", ContinueHeadingTone::Warn)
            }
            (ContinueRunKind::Reopen { .. }, ContinueStopKind::Completed) => {
                ("REOPEN", ContinueHeadingTone::Muted)
            }
            (ContinueRunKind::Continue, ContinueStopKind::Failed { .. }) => {
                ("CONTINUE FAILED", ContinueHeadingTone::Alarm)
            }
            (ContinueRunKind::Continue, ContinueStopKind::Refused { .. }) => {
                ("CONTINUE ABORTED", ContinueHeadingTone::Warn)
            }
            (ContinueRunKind::Continue, ContinueStopKind::Completed) => {
                ("CONTINUE", ContinueHeadingTone::Muted)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContinueHeadingTone {
    Warn,
    Alarm,
    Muted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LaunchPlan {
    Single(Vec<String>),
    ContinueSeats(Box<ContinuePlan>),
}

impl LaunchPlan {
    pub(super) fn continue_seats(plan: ContinuePlan) -> Self {
        Self::ContinueSeats(Box::new(plan))
    }

    pub(super) fn spawn_error_outcome(self, error: String) -> LaunchChildOutcome {
        let message = if error.trim().is_empty() {
            "could not start launch child".to_owned()
        } else {
            error.trim().to_owned()
        };
        match self {
            Self::Single(_) => LaunchChildOutcome::SpawnError(message),
            Self::ContinueSeats(plan) => {
                let plan = *plan;
                match plan.steps.first() {
                    Some(first) => {
                        let seat_name = first.seat.clone();
                        let unattempted = plan.steps.len().saturating_sub(1);
                        let mut seats = plan.prior_outcomes.clone();
                        seats.push(ContinueSeatOutcome::from_step(
                            first,
                            SeatOutcomeKind::NotReopened {
                                reason: classify_continue_reason(&message),
                            },
                        ));
                        for rest in plan.steps.iter().skip(1) {
                            seats.push(ContinueSeatOutcome::from_step(
                                rest,
                                SeatOutcomeKind::NotReopened {
                                    reason: ContinueReason::not_run(),
                                },
                            ));
                        }
                        append_live_roles(&mut seats, &plan);
                        LaunchChildOutcome::ContinueOutcome(Box::new(ContinueReport {
                            kind: plan.kind,
                            team: plan.team,
                            lane: plan.lane,
                            opener_label: plan.opener_label,
                            seats,
                            stop: ContinueStopKind::Failed {
                                seat: seat_name,
                                exit_code: None,
                                stderr: message,
                                unattempted,
                            },
                        }))
                    }
                    None => LaunchChildOutcome::SpawnError(message),
                }
            }
        }
    }
}

fn append_live_roles(seats: &mut Vec<ContinueSeatOutcome>, plan: &ContinuePlan) {
    for role in &plan.live_roles {
        if !seats
            .iter()
            .any(|existing| existing.role() == Some(role.as_str()))
        {
            seats.push(ContinueSeatOutcome::was_live(&plan.team, role, &plan.lane));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingLaunch {
    pub(super) plan: LaunchPlan,
    pub(super) summary: LaunchingSummary,
}

impl PendingLaunch {
    pub(super) fn single(args: Vec<String>, summary: LaunchingSummary) -> Self {
        Self {
            plan: LaunchPlan::Single(args),
            summary,
        }
    }

    pub(super) fn continue_seats(plan: ContinuePlan, summary: LaunchingSummary) -> Self {
        Self {
            plan: LaunchPlan::continue_seats(plan),
            summary,
        }
    }

    pub(super) fn single_args(&self) -> Option<&[String]> {
        match &self.plan {
            LaunchPlan::Single(args) => Some(args.as_slice()),
            LaunchPlan::ContinueSeats(_) => None,
        }
    }

    pub(super) fn continue_plan(&self) -> Option<&ContinuePlan> {
        match &self.plan {
            LaunchPlan::ContinueSeats(plan) => Some(plan),
            LaunchPlan::Single(_) => None,
        }
    }

    #[cfg(test)]
    pub(super) fn continue_steps(&self) -> Option<&[ContinueSeatStep]> {
        match &self.plan {
            LaunchPlan::ContinueSeats(plan) => Some(plan.steps.as_slice()),
            LaunchPlan::Single(_) => None,
        }
    }
}

pub(super) enum LaunchPollEvent {
    Ask(LaunchAsk),
    Exited(LaunchChildOutcome),
}

#[cfg(test)]
type LaunchCommandBuilder = Box<dyn FnMut(&[String]) -> Command>;

enum LaunchSpawner {
    Workspace {
        program: PathBuf,
        workspace: ResolvedWorkspace,
        mux: rimz::ids::MuxName,
        opener: Option<PaneId>,
    },
    #[cfg(test)]
    NoRespawn,
    #[cfg(test)]
    Custom(LaunchCommandBuilder),
}

impl LaunchSpawner {
    fn build(&mut self, args: &[String]) -> std::result::Result<Command, String> {
        match self {
            Self::Workspace {
                program,
                workspace,
                mux,
                opener,
            } => Ok(launch_command(
                program,
                workspace,
                *mux,
                opener.as_ref(),
                args,
            )),
            #[cfg(test)]
            Self::NoRespawn => Err("single command cannot respawn".to_owned()),
            #[cfg(test)]
            Self::Custom(builder) => Ok(builder(args)),
        }
    }
}

pub(super) trait SplitHost {
    fn clear_way(&self, pane: &PaneId) -> rimz::mux::Result<()>;
    fn reveal_palette(&self);
}

struct MuxSplitHost {
    backend: Box<dyn MuxBackend>,
    session: String,
    own_pane: Option<PaneId>,
}

impl SplitHost for MuxSplitHost {
    fn clear_way(&self, pane: &PaneId) -> rimz::mux::Result<()> {
        self.backend.clear_way_for_split(&self.session, pane)
    }

    fn reveal_palette(&self) {
        let Some(pane) = self.own_pane.as_ref() else {
            return;
        };
        if let Err(error) = self.backend.reveal_pane(&self.session, pane) {
            tracing::warn!(%error, "cannot reveal the palette after a failed split");
        }
    }
}

struct ActiveChild {
    child: std::process::Child,
    stderr: std::fs::File,
    answer_host: Option<AnswerHost>,
    pending_refusal: Option<LaunchRefusal>,
    pending_receipt: Option<LaunchReceipt>,
    split: Option<rimz::mux::Result<()>>,
}

impl ActiveChild {
    fn spawn(mut command: Command) -> std::result::Result<Self, String> {
        let stderr = create_capture_file("launch.stderr").map_err(|err| err.to_string())?;
        let stderr_stdio = stderr.try_clone().map_err(|err| err.to_string())?;
        let pending_host = match AnswerHost::attach(&mut command) {
            Ok(host) => Some(host),
            Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
            Err(err) => return Err(err.to_string()),
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_stdio));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = command.spawn().map_err(|err| err.to_string())?;
        let answer_host =
            pending_host.map(rimz::launcher::answer_channel::PendingAnswerHost::after_spawn);
        Ok(Self {
            child,
            stderr,
            answer_host,
            pending_refusal: None,
            pending_receipt: None,
            split: None,
        })
    }

    fn drain_channel(&mut self, declining: bool, split_host: &dyn SplitHost) -> Option<LaunchAsk> {
        let host = self.answer_host.as_mut()?;
        loop {
            match host.try_recv() {
                RecvStatus::Message(ChildMessage::Ask(ask)) => {
                    if !declining {
                        return Some(ask);
                    }
                }
                RecvStatus::Message(ChildMessage::Refused(refusal)) => {
                    self.pending_refusal = Some(refusal);
                }
                RecvStatus::Message(ChildMessage::Receipt(receipt)) => {
                    self.pending_receipt = Some(receipt);
                }
                RecvStatus::Message(ChildMessage::Placing { pane }) => {
                    if declining {
                        let _ = host.send_answer(false);
                        continue;
                    }
                    let cleared = split_host.clear_way(&pane);
                    let _ = host.send_answer(cleared.is_ok());
                    self.split = Some(cleared);
                }
                RecvStatus::Pending | RecvStatus::Closed => return None,
            }
        }
    }
}

enum ContinuePhase {
    Resume,
    Fresh { continue_reason: ContinueReason },
}

struct ContinueRun {
    plan: ContinuePlan,
    index: usize,
    phase: ContinuePhase,
    completed: Vec<ContinueSeatOutcome>,
}

impl ContinueRun {
    fn current_step(&self) -> &ContinueSeatStep {
        &self.plan.steps[self.index]
    }

    fn current_seat(&self) -> &str {
        &self.current_step().seat
    }

    fn unattempted_after_current(&self) -> usize {
        self.plan.steps.len().saturating_sub(self.index + 1)
    }

    fn started_seats(&self) -> Vec<String> {
        self.completed
            .iter()
            .filter(|seat| {
                matches!(
                    seat.kind,
                    SeatOutcomeKind::StartedFresh { .. } | SeatOutcomeKind::Resumed
                )
            })
            .map(|seat| seat.seat.clone())
            .collect()
    }

    fn build_report(
        &self,
        mut seats: Vec<ContinueSeatOutcome>,
        stop: ContinueStopKind,
        current_outcome: Option<ContinueSeatOutcome>,
    ) -> ContinueReport {
        if let Some(current) = current_outcome {
            seats.push(current);
            for rest in self.plan.steps.iter().skip(self.index + 1) {
                seats.push(ContinueSeatOutcome::from_step(
                    rest,
                    SeatOutcomeKind::NotReopened {
                        reason: ContinueReason::not_run(),
                    },
                ));
            }
        }
        append_live_roles(&mut seats, &self.plan);
        ContinueReport {
            kind: self.plan.kind.clone(),
            team: self.plan.team.clone(),
            lane: self.plan.lane.clone(),
            opener_label: self.plan.opener_label.clone(),
            seats,
            stop,
        }
    }

    fn snapshot_report(
        &self,
        stop: ContinueStopKind,
        current_outcome: Option<ContinueSeatOutcome>,
    ) -> ContinueReport {
        self.build_report(self.completed.clone(), stop, current_outcome)
    }

    fn finish_report(
        &mut self,
        stop: ContinueStopKind,
        current_outcome: Option<ContinueSeatOutcome>,
    ) -> ContinueReport {
        let seats = std::mem::take(&mut self.completed);
        self.build_report(seats, stop, current_outcome)
    }

    fn seat_failed(&mut self, exit_code: Option<i32>, stderr: String) -> LaunchChildOutcome {
        let summary = extract_failure_notice(exit_code, &stderr);
        let reason = classify_continue_reason(&summary);
        let current = ContinueSeatOutcome::from_step(
            self.current_step(),
            SeatOutcomeKind::NotReopened { reason },
        );
        let stop = ContinueStopKind::Failed {
            seat: self.current_seat().to_owned(),
            exit_code,
            stderr,
            unattempted: self.unattempted_after_current(),
        };
        LaunchChildOutcome::ContinueOutcome(Box::new(self.finish_report(stop, Some(current))))
    }

    fn spawn_error(&mut self, err: String) -> LaunchChildOutcome {
        let message = if err.trim().is_empty() {
            "could not start launch child".to_owned()
        } else {
            err.trim().to_owned()
        };
        self.seat_failed(None, message)
    }
}

pub(super) struct RunningLaunch {
    spawner: LaunchSpawner,
    split_host: Box<dyn SplitHost>,
    active: Option<ActiveChild>,
    active_args: Vec<String>,
    continue_run: Option<ContinueRun>,
    record_last_launch: bool,
    declining: bool,
    started: Instant,
}

impl RunningLaunch {
    pub(super) fn spawn_plan(
        program: &Path,
        workspace: &ResolvedWorkspace,
        mux: rimz::ids::MuxName,
        opener: Option<&PaneId>,
        plan: LaunchPlan,
        record_last_launch: bool,
    ) -> std::result::Result<Self, LaunchChildOutcome> {
        let spawner = LaunchSpawner::Workspace {
            program: program.to_path_buf(),
            workspace: workspace.clone(),
            mux,
            opener: opener.cloned(),
        };
        let split_host = MuxSplitHost {
            backend: rimz::mux::backend_for(mux),
            session: workspace.session_name.clone(),
            own_pane: rimz::mux::own_pane_id(mux),
        };
        Self::start_plan(spawner, Box::new(split_host), plan, record_last_launch)
    }

    #[cfg(test)]
    pub(super) fn spawn_plan_with_builder<F>(
        plan: LaunchPlan,
        record_last_launch: bool,
        builder: F,
    ) -> std::result::Result<Self, LaunchChildOutcome>
    where
        F: FnMut(&[String]) -> Command + 'static,
    {
        Self::start_plan(
            LaunchSpawner::Custom(Box::new(builder)),
            Box::new(test_split_host()),
            plan,
            record_last_launch,
        )
    }

    fn start_plan(
        mut spawner: LaunchSpawner,
        split_host: Box<dyn SplitHost>,
        plan: LaunchPlan,
        record_last_launch: bool,
    ) -> std::result::Result<Self, LaunchChildOutcome> {
        match plan {
            LaunchPlan::Single(args) => {
                let command = spawner
                    .build(&args)
                    .map_err(LaunchChildOutcome::SpawnError)?;
                let active = ActiveChild::spawn(command).map_err(LaunchChildOutcome::SpawnError)?;
                Ok(Self {
                    spawner,
                    split_host,
                    active: Some(active),
                    active_args: args,
                    continue_run: None,
                    record_last_launch,
                    declining: false,
                    started: Instant::now(),
                })
            }
            LaunchPlan::ContinueSeats(plan) => {
                let Some(first) = plan.steps.first() else {
                    return Err(LaunchChildOutcome::SpawnError(
                        "no closed seats to continue".to_owned(),
                    ));
                };
                let first_args = first.resume_args.clone();
                let command = match spawner.build(&first_args) {
                    Ok(command) => command,
                    Err(err) => {
                        return Err(LaunchPlan::ContinueSeats(plan).spawn_error_outcome(err));
                    }
                };
                let active = match ActiveChild::spawn(command) {
                    Ok(active) => active,
                    Err(err) => {
                        return Err(LaunchPlan::ContinueSeats(plan).spawn_error_outcome(err));
                    }
                };
                let phase = match plan.first_step_fresh_reason.clone() {
                    Some(continue_reason) => ContinuePhase::Fresh { continue_reason },
                    None => ContinuePhase::Resume,
                };
                let completed = plan.prior_outcomes.clone();
                Ok(Self {
                    spawner,
                    split_host,
                    active: Some(active),
                    active_args: first_args,
                    continue_run: Some(ContinueRun {
                        plan: *plan,
                        index: 0,
                        phase,
                        completed,
                    }),
                    record_last_launch: false,
                    declining: false,
                    started: Instant::now(),
                })
            }
        }
    }

    #[cfg(test)]
    pub(super) fn spawn_command(
        command: Command,
        args: Vec<String>,
    ) -> std::result::Result<Self, String> {
        Self::spawn_command_with_record(command, args, true)
    }

    #[cfg(test)]
    pub(super) fn spawn_command_with_record(
        command: Command,
        args: Vec<String>,
        record_last_launch: bool,
    ) -> std::result::Result<Self, String> {
        let active = ActiveChild::spawn(command)?;
        Ok(Self {
            spawner: LaunchSpawner::NoRespawn,
            split_host: Box::new(test_split_host()),
            active: Some(active),
            active_args: args,
            continue_run: None,
            record_last_launch,
            declining: false,
            started: Instant::now(),
        })
    }

    #[cfg(test)]
    pub(super) fn with_split_host(mut self, split_host: impl SplitHost + 'static) -> Self {
        self.split_host = Box::new(split_host);
        self
    }

    pub(super) fn active_args(&self) -> &[String] {
        &self.active_args
    }

    pub(super) fn continue_ask_context(&self) -> Option<(String, Vec<String>)> {
        let run = self.continue_run.as_ref()?;
        Some((run.current_seat().to_owned(), run.started_seats()))
    }

    pub(super) fn should_record_last_launch(&self) -> bool {
        self.record_last_launch && !self.declining && self.continue_run.is_none()
    }

    pub(super) fn is_declining(&self) -> bool {
        self.declining
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub(super) fn send_answer(&mut self, answer: bool) -> io::Result<()> {
        match self
            .active
            .as_mut()
            .and_then(|active| active.answer_host.as_mut())
        {
            Some(host) => host.send_answer(answer),
            None => Ok(()),
        }
    }

    pub(super) fn mark_declining(&mut self) {
        self.declining = true;
    }

    fn spawn_next_child(&mut self, args: Vec<String>) -> std::result::Result<(), String> {
        self.active = None;
        self.active_args = args;
        let command = self.spawner.build(&self.active_args)?;
        self.active = Some(ActiveChild::spawn(command)?);
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Option<LaunchPollEvent> {
        let active = self.active.as_mut()?;
        if let Some(ask) = active.drain_channel(self.declining, self.split_host.as_ref()) {
            return Some(LaunchPollEvent::Ask(ask));
        }
        let status = match active.child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => return None,
            Err(error) => {
                self.active = None;
                let outcome = match self.continue_run.as_mut() {
                    Some(run) => run.spawn_error(error.to_string()),
                    None => LaunchChildOutcome::SpawnError(error.to_string()),
                };
                return Some(LaunchPollEvent::Exited(outcome));
            }
        };
        let mut active = self.active.take()?;
        let _ = active.drain_channel(self.declining, self.split_host.as_ref());
        let exit_stderr = if status.success() {
            String::new()
        } else {
            read_captured_text(&mut active.stderr)
        };
        let active_receipt = active.pending_receipt.take();
        let child_outcome = LaunchChildOutcome::from_exit_with_refusal(
            status.code(),
            exit_stderr,
            active.pending_refusal.take(),
        );
        let split = active.split.take();
        drop(active);
        let Some(mut run) = self.continue_run.take() else {
            return Some(LaunchPollEvent::Exited(
                self.settle_split(child_outcome, split),
            ));
        };
        if self.declining || matches!(child_outcome, LaunchChildOutcome::Declined) {
            let declined = ContinueSeatOutcome::from_step(
                run.current_step(),
                SeatOutcomeKind::NotReopened {
                    reason: ContinueReason::declined(),
                },
            );
            let stop = ContinueStopKind::Declined {
                seat: run.current_seat().to_owned(),
            };
            let report = run.finish_report(stop, Some(declined));
            return Some(LaunchPollEvent::Exited(
                LaunchChildOutcome::ContinueOutcome(Box::new(report)),
            ));
        }
        match child_outcome {
            LaunchChildOutcome::Refused { refusal } => {
                let refused = ContinueSeatOutcome::from_step(
                    run.current_step(),
                    SeatOutcomeKind::NotReopened {
                        reason: ContinueReason::refused(),
                    },
                );
                let stop = ContinueStopKind::Refused {
                    seat: run.current_seat().to_owned(),
                };
                let report = run.snapshot_report(stop, Some(refused));
                let resume_plan = ContinuePlan {
                    kind: run.plan.kind,
                    team: run.plan.team,
                    lane: run.plan.lane,
                    opener_label: run.plan.opener_label,
                    steps: run.plan.steps.split_off(run.index),
                    live_roles: run.plan.live_roles,
                    prior_outcomes: run.completed,
                    first_step_fresh_reason: None,
                };
                Some(LaunchPollEvent::Exited(
                    LaunchChildOutcome::ContinueRefused {
                        refusal,
                        report: Box::new(report),
                        resume_plan: Box::new(resume_plan),
                    },
                ))
            }
            LaunchChildOutcome::Success => {
                let phase = std::mem::replace(&mut run.phase, ContinuePhase::Resume);
                let Some(receipt) = active_receipt else {
                    return Some(LaunchPollEvent::Exited(
                        run.seat_failed(None, "launch exited without a receipt".to_owned()),
                    ));
                };
                let (seat_outcome, receipt_id) = match (phase, receipt) {
                    (_, LaunchReceipt::AlreadyLive { agent_id }) => {
                        (SeatOutcomeKind::WasLive, agent_id)
                    }
                    (
                        ContinuePhase::Fresh { continue_reason },
                        LaunchReceipt::StartedFresh { agent_id }
                        | LaunchReceipt::Resumed { agent_id }
                        | LaunchReceipt::Reopened { agent_id },
                    ) => (
                        SeatOutcomeKind::StartedFresh {
                            reason: continue_reason,
                        },
                        agent_id,
                    ),
                    (ContinuePhase::Resume, LaunchReceipt::StartedFresh { agent_id }) => (
                        SeatOutcomeKind::StartedFresh {
                            reason: ContinueReason::from_fresh_receipt(),
                        },
                        agent_id,
                    ),
                    (
                        ContinuePhase::Resume,
                        LaunchReceipt::Resumed { agent_id } | LaunchReceipt::Reopened { agent_id },
                    ) => (SeatOutcomeKind::Resumed, agent_id),
                };
                let outcome = ContinueSeatOutcome::from_step(run.current_step(), seat_outcome)
                    .with_receipt_id(receipt_id);
                run.completed.push(outcome);
                run.index += 1;
                if run.index < run.plan.steps.len() {
                    run.phase = ContinuePhase::Resume;
                    let next_args = run.plan.steps[run.index].resume_args.clone();
                    match self.spawn_next_child(next_args) {
                        Ok(()) => {
                            self.continue_run = Some(run);
                            None
                        }
                        Err(err) => Some(LaunchPollEvent::Exited(run.spawn_error(err))),
                    }
                } else {
                    let report = run.finish_report(ContinueStopKind::Completed, None);
                    if report.is_clean() {
                        Some(LaunchPollEvent::Exited(LaunchChildOutcome::ContinueClean(
                            Box::new(report),
                        )))
                    } else {
                        Some(LaunchPollEvent::Exited(
                            LaunchChildOutcome::ContinueOutcome(Box::new(report)),
                        ))
                    }
                }
            }
            LaunchChildOutcome::Failed { exit_code, stderr } => match run.phase {
                ContinuePhase::Resume => {
                    let budget_exceeded =
                        exit_code == Some(rimz::store::run::RunStatus::BudgetExceeded.exit_code());
                    if !budget_exceeded
                        && let Some(fresh_args) = run.current_step().fresh_args.clone()
                    {
                        let continue_reason =
                            classify_continue_reason(&extract_failure_notice(exit_code, &stderr));
                        run.phase = ContinuePhase::Fresh { continue_reason };
                        match self.spawn_next_child(fresh_args) {
                            Ok(()) => {
                                self.continue_run = Some(run);
                                None
                            }
                            Err(err) => Some(LaunchPollEvent::Exited(run.spawn_error(err))),
                        }
                    } else {
                        Some(LaunchPollEvent::Exited(run.seat_failed(exit_code, stderr)))
                    }
                }
                ContinuePhase::Fresh { .. } => {
                    Some(LaunchPollEvent::Exited(run.seat_failed(exit_code, stderr)))
                }
            },
            LaunchChildOutcome::SpawnError(err) => {
                Some(LaunchPollEvent::Exited(run.spawn_error(err)))
            }
            LaunchChildOutcome::Declined
            | LaunchChildOutcome::SplitFailed { .. }
            | LaunchChildOutcome::ContinueClean(_)
            | LaunchChildOutcome::ContinueOutcome(_)
            | LaunchChildOutcome::ContinueRefused { .. } => {
                Some(LaunchPollEvent::Exited(child_outcome))
            }
        }
    }

    fn settle_split(
        &self,
        outcome: LaunchChildOutcome,
        split: Option<rimz::mux::Result<()>>,
    ) -> LaunchChildOutcome {
        let (LaunchChildOutcome::Failed { exit_code, stderr }, Some(split)) = (&outcome, split)
        else {
            return outcome;
        };
        self.split_host.reveal_palette();
        LaunchChildOutcome::SplitFailed {
            exit_code: *exit_code,
            stderr: stderr.clone(),
            host_failure: split.err().map(|error| SplitHostFailure {
                cause: error
                    .reason()
                    .and_then(|reason| reason.lines().next())
                    .map_or_else(|| error.to_string(), str::to_owned),
                error: error.to_string(),
            }),
        }
    }
}

#[cfg(test)]
fn test_split_host() -> MuxSplitHost {
    MuxSplitHost {
        backend: rimz::mux::backend_for(rimz::ids::MuxName::Tmux),
        session: String::new(),
        own_pane: None,
    }
}

pub(super) fn splits_pane(args: &[String]) -> bool {
    matches!(
        LaunchDraft::parse(&command_line(args)),
        DraftParse::Ready(draft) if draft.slots().placement == Some(Placement::NewPane)
    )
}

pub(super) fn launch_command(
    program: &Path,
    workspace: &ResolvedWorkspace,
    mux: rimz::ids::MuxName,
    opener: Option<&PaneId>,
    args: &[String],
) -> Command {
    let mut command = child_command(program, workspace, mux, args);
    for key in rimz::mux::PANE_ENV_KEYS {
        command.env_remove(key);
    }
    if splits_pane(args)
        && let Some((key, value)) = opener.and_then(rimz::mux::pane_env_pair)
    {
        command.env(key, value);
    }
    command.env(rimz::launch_history::PALETTE_LAUNCH_ENV, "1");
    command
}
