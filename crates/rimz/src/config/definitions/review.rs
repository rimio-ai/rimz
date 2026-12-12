use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::agents::PermissionMode;
use crate::agents::definition::LaunchPermissionArgs;
use crate::config::{Isolation, MachineConfig, PromptSource};
use crate::harness::spec::ResolvedProfile;
use crate::ids::AgentKind;
use crate::packs::ResolvedPacks;

use super::SkillCheck;
use super::inventory::PackInventory;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveGrants {
    pub kind: AgentKind,
    pub mode: PermissionMode,
    pub recorded_mode: PermissionMode,
    pub isolation: Isolation,
    pub tools: Option<BTreeMap<String, BTreeSet<String>>>,
    pub allowed_tools: BTreeSet<String>,
}

#[derive(Debug)]
pub struct ProfileChange {
    pub name: String,
    pub namespace: &'static str,
    pub grants: EffectiveGrants,
    pub widened: Vec<&'static str>,
}

pub struct PackPreview {
    pub inventory: PackInventory,
    pub profiles: Vec<ProfileChange>,
}

impl EffectiveGrants {
    fn unset(machine: Isolation, kind: &AgentKind) -> Self {
        Self {
            kind: kind.clone(),
            mode: PermissionMode::Ask,
            recorded_mode: PermissionMode::Ask,
            isolation: machine,
            tools: None,
            allowed_tools: BTreeSet::new(),
        }
    }

    pub(in crate::config) fn of(profile: &ResolvedProfile, machine: Isolation) -> Self {
        let permission = LaunchPermissionArgs::of_kind(&profile.kind);
        let resolved = permission.resolve_mode(profile.launch.mode);
        let mode = resolved
            .map(|mode| permission.transport_mode(mode))
            .unwrap_or(PermissionMode::Ask);
        let recorded_mode = resolved.unwrap_or(PermissionMode::Ask);
        Self {
            kind: profile.kind.clone(),
            mode,
            recorded_mode,
            isolation: profile.isolation_default.unwrap_or(machine),
            tools: profile.tools.as_ref().map(|tools| {
                let grant_skill_only = tools.rimz().is_some_and(|grant| !grant.is_empty())
                    && profile.skills.as_ref().is_some_and(Vec::is_empty);
                tools
                    .bases()
                    .iter()
                    .filter(|base| !(grant_skill_only && *base == "Skill"))
                    .map(|base| {
                        let types = if base == "Agent" {
                            tools.agent_types().iter().cloned().collect()
                        } else {
                            BTreeSet::new()
                        };
                        (base.clone(), types)
                    })
                    .collect()
            }),
            allowed_tools: profile
                .allowed_tools
                .iter()
                .flatten()
                .map(ToString::to_string)
                .collect(),
        }
    }

    fn widened_from(&self, previous: &Self) -> Vec<&'static str> {
        let tools = match (&self.tools, &previous.tools) {
            (None, Some(_)) => true,
            (Some(new), Some(old)) => new.iter().any(|(base, types)| match old.get(base) {
                None => true,
                Some(old) if base == "Agent" && !old.is_empty() => {
                    types.is_empty() || !types.is_subset(old)
                }
                _ => false,
            }),
            _ => false,
        };
        [
            (
                "mode",
                self.mode.rank() > previous.mode.rank()
                    || self.recorded_mode.rank() > previous.recorded_mode.rank(),
            ),
            ("isolation", self.isolation < previous.isolation),
            ("tools", tools),
            (
                "allowed-tools",
                !self.allowed_tools.is_subset(&previous.allowed_tools),
            ),
        ]
        .into_iter()
        .filter_map(|(field, widened)| widened.then_some(field))
        .collect()
    }

    pub(in crate::config) fn of_agent_cell(
        cell: &crate::harness::spec::AgentCell,
        machine: Isolation,
    ) -> Self {
        let permission = LaunchPermissionArgs::of_kind(&cell.kind);
        let resolved = permission.resolve_mode(cell.launch.mode);
        let mode = resolved
            .map(|mode| permission.transport_mode(mode))
            .unwrap_or(PermissionMode::Ask);
        let recorded_mode = resolved.unwrap_or(PermissionMode::Ask);
        Self {
            kind: cell.kind.clone(),
            mode,
            recorded_mode,
            isolation: cell
                .launch
                .isolation
                .or(cell.isolation_default)
                .unwrap_or(machine),
            tools: None,
            allowed_tools: cell
                .allowed_tools
                .iter()
                .flatten()
                .map(ToString::to_string)
                .collect(),
        }
    }

    pub(in crate::config) fn summary(
        by_kind: &BTreeMap<String, ResolvedProfile>,
        machine: Isolation,
    ) -> Self {
        let mut grants = by_kind.values().map(|profile| Self::of(profile, machine));
        let Some(first) = grants.next() else {
            return Self::unset(machine, &AgentKind::new_unchecked("inherit"));
        };
        let mut mode = first.mode;
        let mut recorded_mode = first.recorded_mode;
        let mut isolation = first.isolation;
        let mut tools = first.tools;
        let mut allowed_tools = first.allowed_tools;
        for next in grants {
            if next.mode.rank() > mode.rank() {
                mode = next.mode;
            }
            if next.recorded_mode.rank() > recorded_mode.rank() {
                recorded_mode = next.recorded_mode;
            }
            if next.isolation < isolation {
                isolation = next.isolation;
            }
            tools = match (tools, next.tools) {
                (Some(mut acc), Some(other)) => {
                    for (base, types) in other {
                        acc.entry(base)
                            .and_modify(|existing| {
                                if existing.is_empty() || types.is_empty() {
                                    existing.clear();
                                } else {
                                    existing.extend(types.iter().cloned());
                                }
                            })
                            .or_insert(types);
                    }
                    Some(acc)
                }
                _ => None,
            };
            allowed_tools.extend(next.allowed_tools);
        }
        Self {
            kind: AgentKind::new_unchecked("inherit"),
            mode,
            recorded_mode,
            isolation,
            tools,
            allowed_tools,
        }
    }
}

#[derive(PartialEq, Eq)]
enum ResolvedEntry {
    Single(Box<ResolvedProfile>),
    ByKind(BTreeMap<String, ResolvedProfile>),
}

impl ResolvedEntry {
    fn grants(&self, machine: Isolation) -> EffectiveGrants {
        match self {
            Self::Single(profile) => EffectiveGrants::of(profile, machine),
            Self::ByKind(by_kind) => EffectiveGrants::summary(by_kind, machine),
        }
    }

    fn grants_on(&self, kind: &AgentKind, machine: Isolation) -> EffectiveGrants {
        match self {
            Self::Single(profile) => EffectiveGrants::of(profile, machine),
            Self::ByKind(by_kind) => by_kind.get(kind.as_str()).map_or_else(
                || EffectiveGrants::unset(machine, kind),
                |profile| EffectiveGrants::of(profile, machine),
            ),
        }
    }

    fn widened_from(&self, previous: Option<&Self>, machine: Isolation) -> Vec<&'static str> {
        let mut widened = BTreeSet::new();
        let mut check = |after_profile: &ResolvedProfile| {
            let after = EffectiveGrants::of(after_profile, machine);
            let before = previous.map_or_else(
                || EffectiveGrants::unset(machine, &after.kind),
                |entry| entry.grants_on(&after.kind, machine),
            );
            widened.extend(after.widened_from(&before));
        };
        match self {
            Self::Single(profile) => check(profile),
            Self::ByKind(by_kind) => by_kind.values().for_each(check),
        }
        ["mode", "isolation", "tools", "allowed-tools"]
            .into_iter()
            .filter(|field| widened.contains(field))
            .collect()
    }
}

#[derive(PartialEq, Eq)]
enum ProfileSurfaces {
    Agents(ResolvedEntry),
    Subagents(ResolvedEntry),
    Both {
        agents: ResolvedEntry,
        subagents: ResolvedEntry,
    },
}

impl ProfileSurfaces {
    fn namespace(&self) -> &'static str {
        match self {
            Self::Agents(_) => "agents",
            Self::Subagents(_) => "subagents",
            Self::Both { .. } => "agents/subagents",
        }
    }

    fn grants(&self, machine: Isolation) -> EffectiveGrants {
        match self {
            Self::Agents(entry) | Self::Subagents(entry) | Self::Both { agents: entry, .. } => {
                entry.grants(machine)
            }
        }
    }

    fn agents_entry(&self) -> Option<&ResolvedEntry> {
        match self {
            Self::Agents(entry) | Self::Both { agents: entry, .. } => Some(entry),
            Self::Subagents(_) => None,
        }
    }

    fn subagents_entry(&self) -> Option<&ResolvedEntry> {
        match self {
            Self::Subagents(entry)
            | Self::Both {
                subagents: entry, ..
            } => Some(entry),
            Self::Agents(_) => None,
        }
    }

    fn widened_from(&self, previous: Option<&Self>, machine: Isolation) -> Vec<&'static str> {
        let mut widened = BTreeSet::new();
        if let Some(entry) = self.agents_entry() {
            widened.extend(entry.widened_from(previous.and_then(Self::agents_entry), machine));
        }
        if let Some(entry) = self.subagents_entry() {
            widened.extend(entry.widened_from(previous.and_then(Self::subagents_entry), machine));
        }
        ["mode", "isolation", "tools", "allowed-tools"]
            .into_iter()
            .filter(|field| widened.contains(field))
            .collect()
    }
}

pub fn compare(
    home: &Path,
    check: SkillCheck<'_>,
    machine: &MachineConfig,
    before: &ResolvedPacks,
    after: &ResolvedPacks,
) -> PackPreview {
    let load = |packs| {
        super::load_resolved(
            home,
            check,
            &machine.agents.commands,
            &MachineConfig::config_path(),
            &machine.tiers,
            machine.harness.auto_compact_default(),
            packs,
        )
    };
    let old = profiles(&load(before), before);
    let loaded = load(after);
    let new = profiles(&loaded, after);
    let profiles = new
        .into_iter()
        .filter_map(|(name, resolved)| {
            let previous = old.get(&name);
            if previous == Some(&resolved) {
                return None;
            }
            let grants = resolved.grants(machine.agents.isolation);
            let widened = resolved.widened_from(previous, machine.agents.isolation);
            Some(ProfileChange {
                name,
                namespace: resolved.namespace(),
                grants,
                widened,
            })
        })
        .collect();
    PackPreview {
        inventory: PackInventory::from_loaded(home, after, loaded),
        profiles,
    }
}

fn normalize_prompt_paths(resolved: &mut ResolvedProfile, packs: &ResolvedPacks) {
    for prompt in resolved
        .system_prompt_file
        .iter_mut()
        .chain(&mut resolved.append_system_prompt_files)
    {
        let path = match prompt {
            PromptSource::File(path) | PromptSource::Text { origin: path, .. } => path,
        };
        if let Some(normalized) = packs.packs.iter().find_map(|pack| {
            path.strip_prefix(&pack.root)
                .ok()
                .map(|relative| PathBuf::from(format!("pack:{}", pack.name)).join(relative))
        }) {
            *path = normalized;
        }
    }
}

fn resolve_entry(
    name: &str,
    raw: &crate::config::Profile,
    profiles: &super::ProfilesConfig,
    packs: &ResolvedPacks,
) -> Option<ResolvedEntry> {
    if raw.inherit_model && raw.agent.is_empty() {
        let mut by_kind = BTreeMap::new();
        for kind in crate::agents::known_kinds() {
            let Ok(mut resolved) =
                crate::harness::spec::resolve_profile_on_kind(name, kind, profiles)
            else {
                continue;
            };
            normalize_prompt_paths(&mut resolved, packs);
            by_kind.insert(kind.to_owned(), resolved);
        }
        (!by_kind.is_empty()).then_some(ResolvedEntry::ByKind(by_kind))
    } else {
        let mut resolved = crate::harness::spec::resolve_profile(name, profiles).ok()?;
        normalize_prompt_paths(&mut resolved, packs);
        Some(ResolvedEntry::Single(Box::new(resolved)))
    }
}

fn profiles(
    loaded: &super::LoadedDefinitions,
    packs: &ResolvedPacks,
) -> BTreeMap<String, ProfileSurfaces> {
    let mut result = BTreeMap::<String, ProfileSurfaces>::new();
    for (subagent, profiles) in [
        (false, &loaded.agent_profiles),
        (true, &loaded.subagent_profiles),
    ] {
        for (name, raw) in &profiles.0 {
            let Some(entry) = resolve_entry(name, raw, profiles, packs) else {
                continue;
            };
            let surface = if subagent {
                match result.remove(name) {
                    Some(ProfileSurfaces::Agents(agents)) => ProfileSurfaces::Both {
                        agents,
                        subagents: entry,
                    },
                    _ => ProfileSurfaces::Subagents(entry),
                }
            } else {
                ProfileSurfaces::Agents(entry)
            };
            result.insert(name.clone(), surface);
        }
    }
    result
}
