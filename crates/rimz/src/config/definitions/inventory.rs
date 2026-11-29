//! Installed pack inventory and exclusion selection over the merged definition and skill chains.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::agents::skills::{SkillChain, SkillErr};
use crate::packs::{
    self, ExclusionTarget, Exclusions, ItemFate, ItemKey, ItemType, PackErr, PackItem, PackName,
    Problem,
};

use super::{CommandsConfig, SkillCheck};

pub struct PackInventory {
    pub packs: Vec<PackView>,
    pub problems: Vec<Problem>,
    pub warnings: Vec<Problem>,
}

#[derive(serde::Serialize)]
pub struct PackView {
    pub name: PackName,
    pub description: Option<String>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub linked: bool,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub pinned: bool,
    pub commit: Option<String>,
    pub entry: String,
    pub excluded: Exclusions,
    pub counts: BTreeMap<ItemType, usize>,
    pub problems: Vec<Problem>,
    pub items: Vec<PackItem>,
    pub unshipped_exclusions: Vec<ItemKey>,
}

#[derive(Debug, thiserror::Error)]
pub enum ItemMatchErr {
    #[error(
        "pack {pack} has no matching item {name:?}{}",
        kind.map_or(String::new(), |kind| format!(" of type {}", kind.as_str()))
    )]
    NoMatch {
        pack: PackName,
        name: String,
        kind: Option<ItemType>,
    },
    #[error("{pack}:{name} matches several types")]
    Ambiguous {
        pack: PackName,
        name: String,
        kinds: BTreeSet<ItemType>,
    },
}

impl PackInventory {
    pub fn load(
        home: &Path,
        check: SkillCheck<'_>,
        commands: &CommandsConfig,
        config_path: &Path,
        tiers: &crate::config::tiers::TierConfig,
        auto_compact_default: Option<crate::config::AutoCompactDefault>,
    ) -> Self {
        let resolved = packs::resolve(home);
        let loaded = super::load_resolved(
            home,
            check,
            commands,
            config_path,
            tiers,
            auto_compact_default,
            &resolved,
        );
        Self::from_loaded(home, &resolved, loaded)
    }

    pub(super) fn from_loaded(
        home: &Path,
        resolved: &packs::ResolvedPacks,
        loaded: super::LoadedDefinitions,
    ) -> Self {
        let chain = SkillChain::from_resolved(home, resolved);
        let mut problems = resolved.problems.clone();
        let mut pack_problems = resolved.pack_problems.clone();
        for (name, errors) in loaded.pack_problems {
            pack_problems.entry(name).or_default().extend(errors);
        }
        let mut items = BTreeMap::<PackName, Vec<PackItem>>::new();
        for item in loaded.pack_items {
            items.entry(item.pack.clone()).or_default().push(item);
        }
        match chain.inventory(|_| true) {
            Ok(inventory) => {
                for skill in inventory.pack_skills {
                    items.entry(skill.pack.clone()).or_default().push(skill);
                }
            }
            Err(error) => {
                let problem = Problem {
                    path: match &error {
                        SkillErr::Io { path, .. } => path.clone(),
                        _ => crate::disk::paths::packs_dir(home),
                    },
                    message: error.to_string(),
                };
                problems.push(problem);
            }
        }
        let mut workflow_embedded_failures = BTreeSet::new();
        match packs::InstalledWorkflows::from_packs(home, resolved) {
            Ok(installed) => {
                let (workflows, unread) = installed.into_pack_items(script_loads);
                for mut workflow in workflows {
                    if workflow.fate == ItemFate::Loads {
                        let embedded_errors: Vec<_> = loaded
                            .errors
                            .iter()
                            .filter(|error| error.path.starts_with(&workflow.path))
                            .collect();
                        if !embedded_errors.is_empty() {
                            let summary = embedded_errors
                                .iter()
                                .map(|error| {
                                    let rel = error
                                        .path
                                        .strip_prefix(&workflow.path)
                                        .unwrap_or(&error.path);
                                    format!("{}: {}", rel.display(), error.message)
                                })
                                .collect::<Vec<_>>()
                                .join("; ");
                            workflow.fate = ItemFate::Failed {
                                message: packs::one_line(&summary),
                            };
                            workflow_embedded_failures.insert(workflow.path.clone());
                            let entry = pack_problems.entry(workflow.pack.clone()).or_default();
                            for error in embedded_errors {
                                let problem = Problem {
                                    path: error.path.clone(),
                                    message: error.message.clone(),
                                };
                                if !entry.contains(&problem) {
                                    entry.push(problem);
                                }
                            }
                        }
                    }
                    items
                        .entry(workflow.pack.clone())
                        .or_default()
                        .push(workflow);
                }
                for (pack, problem) in unread {
                    pack_problems.entry(pack).or_default().push(problem);
                }
            }
            Err(error) => problems.push(Problem {
                path: crate::disk::paths::workflows_dir_under(home),
                message: error.to_string(),
            }),
        }
        let mut packs = Vec::new();
        for source in &resolved.record.sources {
            for installed in &source.packs {
                let resolved_pack = resolved
                    .packs
                    .iter()
                    .find(|pack| pack.name == installed.name);
                let mut items = items.remove(&installed.name).unwrap_or_default();
                items.sort_by(|a, b| (a.kind, &a.name, &a.path).cmp(&(b.kind, &b.name, &b.path)));
                let counts = [
                    ItemType::Agents,
                    ItemType::Subagents,
                    ItemType::Teams,
                    ItemType::Traits,
                    ItemType::Skills,
                    ItemType::Workflows,
                ]
                .into_iter()
                .map(|kind| {
                    (
                        kind,
                        items
                            .iter()
                            .filter(|item| item.kind == kind && item.fate == ItemFate::Loads)
                            .count(),
                    )
                })
                .collect();
                let mut pack_problems = pack_problems.remove(&installed.name).unwrap_or_default();
                let conflicts: BTreeSet<_> = items
                    .iter()
                    .filter_map(|item| match &item.fate {
                        ItemFate::Conflict { message, .. } => Some(message.as_str()),
                        _ => None,
                    })
                    .collect();
                for item in &items {
                    if (item.kind == ItemType::Skills
                        || (item.kind == ItemType::Workflows
                            && workflow_embedded_failures.contains(&item.path)))
                        && matches!(item.fate, ItemFate::Failed { .. })
                    {
                        continue;
                    }
                    let Some(message) = item.fate.problem() else {
                        continue;
                    };
                    if matches!(item.fate, ItemFate::Failed { .. }) && conflicts.contains(message) {
                        continue;
                    }
                    if matches!(item.fate, ItemFate::Conflict { .. })
                        && pack_problems
                            .iter()
                            .any(|problem| problem.message == message)
                    {
                        continue;
                    }
                    let problem = Problem {
                        path: match (item.kind, &item.fate) {
                            (ItemType::Skills, _) => item.path.join("SKILL.md"),
                            (ItemType::Workflows, ItemFate::Failed { .. }) => {
                                item.path.join("workflow.js")
                            }
                            _ => item.path.clone(),
                        },
                        message: message.to_owned(),
                    };
                    if !pack_problems.contains(&problem) {
                        pack_problems.push(problem);
                    }
                }
                for problem in &pack_problems {
                    let reported = problems.iter().any(|seen| {
                        seen == problem
                            || (seen.message == problem.message
                                && conflicts.contains(problem.message.as_str()))
                    });
                    if !reported {
                        problems.push(problem.clone());
                    }
                }
                let unshipped_exclusions = installed
                    .excluded
                    .items
                    .iter()
                    .filter(|key| {
                        !items
                            .iter()
                            .any(|item| item.kind == key.kind && item.name == key.name)
                    })
                    .cloned()
                    .collect();
                packs.push(PackView {
                    name: installed.name.clone(),
                    description: resolved_pack.map(|pack| pack.description.clone()),
                    source: source.source.clone(),
                    url: (!source.linked)
                        .then(|| source.url.clone().unwrap_or_else(|| source.source.clone())),
                    linked: source.linked,
                    reference: source.reference.clone(),
                    pinned: source.pinned,
                    commit: source.commit.clone(),
                    entry: source.entry.clone(),
                    excluded: installed.excluded.clone(),
                    counts,
                    problems: pack_problems,
                    items,
                    unshipped_exclusions,
                });
            }
        }
        Self {
            packs,
            problems,
            warnings: resolved.warnings.clone(),
        }
    }

    pub fn pack(&self, name: &PackName) -> packs::Result<&PackView> {
        self.packs
            .iter()
            .find(|pack| pack.name == *name)
            .ok_or_else(|| PackErr::UnknownPack {
                name: name.clone(),
                installed: self
                    .packs
                    .iter()
                    .map(|pack| pack.name.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            })
    }

    pub fn conflicts(&self) -> BTreeSet<String> {
        self.packs
            .iter()
            .flat_map(|pack| &pack.items)
            .filter_map(|item| match &item.fate {
                ItemFate::Conflict { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Whether the pack workflow at `dir` would run: it holds a script, and the script loads.
fn script_loads(dir: &Path) -> Result<(), String> {
    let script = packs::require_script(dir)?;
    let text = std::fs::read_to_string(&script)
        .map_err(|error| format!("reading {}: {error}", script.display()))?;
    crate::harness::workflow_script::loads("workflow.js", &text, Some(dir)).map(drop)
}

impl PackView {
    pub fn item(&self, name: &str, kind: Option<ItemType>) -> Result<&PackItem, ItemMatchErr> {
        // match_item returns only an item target, including when a single type was requested.
        let ExclusionTarget::Item(key) = self.match_item(name, kind, false)? else {
            unreachable!("match_item always resolves an item, never a type")
        };
        // match_item counted this shipped item while resolving its type.
        Ok(self
            .items
            .iter()
            .find(|item| item.name == key.name && item.kind == key.kind)
            .expect("matching shipped item"))
    }

    pub fn match_item(
        &self,
        name: &str,
        kind: Option<ItemType>,
        include: bool,
    ) -> Result<ExclusionTarget, ItemMatchErr> {
        let mut kinds: BTreeSet<_> = self
            .items
            .iter()
            .filter(|item| item.name == name)
            .map(|item| item.kind)
            .collect();
        if include {
            kinds.extend(
                self.excluded
                    .items
                    .iter()
                    .filter(|item| item.name == name)
                    .map(|item| item.kind),
            );
        }
        kinds.retain(|candidate| kind.is_none_or(|kind| kind == *candidate));
        match kinds.len() {
            0 => Err(ItemMatchErr::NoMatch {
                pack: self.name.clone(),
                name: name.to_owned(),
                kind,
            }),
            1 => Ok(ExclusionTarget::Item(ItemKey {
                // The one-element set was counted above.
                kind: *kinds.first().expect("one matching type"),
                name: name.to_owned(),
            })),
            _ => Err(ItemMatchErr::Ambiguous {
                pack: self.name.clone(),
                name: name.to_owned(),
                kinds,
            }),
        }
    }
}
