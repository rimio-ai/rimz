//! Converts trusted project TOML profile rows into definition sources resolved through the
//! shared Markdown definition loader.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::frontmatter::AgentFrontmatter;
use super::{
    BaseLoad, Definition, DefinitionCause, DefinitionErr, EmbeddedFolderTarget, EmbeddedLoadError,
    EmbeddedScope, LoadContext, LoadContexts, LoadScope, Namespace, Profile, ProfilesConfig,
    SharedLoadState, SkillCatalog, SkillCheck, SubagentCheck, TeamsConfig, TextRead, TomlExtras,
    agent, check_definition_name, frontmatter, load_embedded_workflow_folder,
};

/// File keys parsed beside a project TOML [`Profile`] row for the shared definition resolver.
#[derive(Default)]
pub(in crate::config) struct ProjectProfileMeta {
    pub harness: Option<String>,
    pub extends: Option<String>,
    pub retired_agent: Option<toml::Value>,
    pub unknown_keys: Vec<String>,
}

/// Project TOML rows and machine context handed from `config::effective::load_with_roots`.
pub(in crate::config) struct ProjectProfilesInput<'a> {
    pub config_path: &'a Path,
    pub contexts: Option<&'a LoadContexts>,
    pub agents_home: &'a Path,
    pub tiers: &'a super::super::tiers::TierConfig,
    pub auto_compact_default: Option<super::super::AutoCompactDefault>,
    pub machine_subagent_profiles: &'a ProfilesConfig,
    /// The machine agents table, whose rows a project row of the same name shadows.
    pub machine_agents: &'a ProfilesConfig,
    pub agents: BTreeMap<String, Profile>,
    pub agent_meta: BTreeMap<String, ProjectProfileMeta>,
    pub subagents: BTreeMap<String, Profile>,
    pub subagent_meta: BTreeMap<String, ProjectProfileMeta>,
}

/// Resolved project rows, per-name formatted failure details, and ordered diagnostics.
pub(in crate::config) struct ProjectProfilesOutput {
    pub agents: BTreeMap<String, Profile>,
    pub subagents: BTreeMap<String, Profile>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    /// Unshadowed machine agents rows whose `subagents:` list allows a subagent that failed to
    /// load in this project; their errors stay out of `errors`, which names the root cause.
    pub failed_machine_agents: BTreeMap<String, String>,
    /// The machine harness bases among `failed_machine_agents`, each with its detail as the error
    /// a launch moved onto its kind refuses with.
    pub failed_machine_bases: BTreeMap<String, DefinitionErr>,
    /// The other unshadowed machine agents rows as this project builds them, when a project
    /// subagent failed; see [`in_project`].
    pub machine_agents: BTreeMap<String, Profile>,
    /// Project TOML namespaces with failed rows moved from `definitions` to `failed`, so
    /// repository workflow embedded definitions may extend trusted project TOML rows.
    pub agents_tree: Namespace,
    pub subagents_tree: Namespace,
    pub errors: Vec<DefinitionErr>,
}

/// Convert one parsed project TOML [`Profile`] row and its file keys into written
/// [`AgentFrontmatter`] lines plus its three TOML-only [`TomlExtras`] values.
fn profile_to_definition(
    profile: Profile,
    harness: Option<String>,
    extends: Option<String>,
) -> (AgentFrontmatter, TomlExtras) {
    let mut fm = AgentFrontmatter::default();
    fm.harness = harness;
    fm.extends = extends;
    fm.isolation = profile.isolation;
    fm.empty_dir = profile.empty_dir;
    fm.description = profile.description;
    fm.model = profile.model;
    fm.mode = profile.mode;
    fm.effort = profile.effort;
    fm.fast = profile.fast;
    fm.code_mode = profile.code_mode;
    fm.auto_compact = profile.auto_compact;
    fm.budget = profile.budget;
    fm.keep_warm = profile.keep_warm;
    fm.headroom = profile.headroom;
    fm.idle_compact = profile.idle_compact;
    fm.smart_compact = profile.smart_compact;
    fm.model_reminder = profile.model_reminder;
    fm.subagents = profile.subagents;
    fm.skills = profile
        .skills
        .map(|list| list.into_iter().map(|s| s.to_string()).collect());
    fm.mcps = profile
        .mcps
        .map(|list| list.into_iter().map(|m| m.to_string()).collect());
    let extras = TomlExtras {
        system_prompt_file: profile.system_prompt_file,
        append_system_prompt_files: profile.append_system_prompt_files,
        args: profile.args,
    };
    (fm, extras)
}

fn retired_toml_agent_error(path: &Path, value: &toml::Value) -> DefinitionErr {
    let syntax = frontmatter::KeySyntax::Toml;
    let message = match value.as_str().map(str::trim).filter(|raw| !raw.is_empty()) {
        Some(raw) => {
            let key = frontmatter::retired_profile_agent_key(raw);
            format!(
                "`{}` was replaced; write `{}`",
                syntax.key("agent"),
                syntax.pair(key, raw)
            )
        }
        None => format!(
            "`{}` was replaced by `{}` (provider runtime) and `{}` (parent profile)",
            syntax.key("agent"),
            syntax.key("harness"),
            syntax.key("extends"),
        ),
    };
    DefinitionErr::new(path, message)
}

fn check_row_preconditions(
    path: &Path,
    name: &str,
    profile: &Profile,
    meta: &ProjectProfileMeta,
    both_tables: bool,
) -> Result<(), DefinitionErr> {
    if let Some(retired) = &meta.retired_agent {
        return Err(retired_toml_agent_error(path, retired));
    }
    if both_tables {
        return Err(DefinitionErr::new(
            path,
            format!(
                "definition '{name}' is declared in both [profiles.{name}] and \
                 [subagents.profiles.{name}]; keep one"
            ),
        ));
    }
    if !meta.unknown_keys.is_empty() {
        return Err(DefinitionErr::new(
            path,
            format!(
                "has unknown key(s): {}; remove or rename them",
                meta.unknown_keys
                    .iter()
                    .map(|key| format!("`{key}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    super::refuse_embedded_reference(path, name)?;
    check_definition_name(path, name, &TeamsConfig::default())?;
    if let Some(extends) = meta.extends.as_deref() {
        super::refuse_embedded_reference(path, extends)?;
    }
    if let Some(subagents) = profile.subagents.as_deref() {
        for entry in subagents {
            super::refuse_embedded_reference(path, frontmatter::added(entry))?;
        }
        if let Some(entry) = subagents
            .iter()
            .find(|entry| entry.trim_start().starts_with('+'))
        {
            return Err(DefinitionErr::new(
                path,
                format!(
                    "allows subagent `{entry}`: `+` entries add to an inherited list in Markdown \
                     definitions only; list the bare name"
                ),
            ));
        }
    }
    frontmatter::description(
        path,
        profile.description.as_deref(),
        frontmatter::KeySyntax::Toml,
    )?;
    Ok(())
}

fn build_namespace(
    path: &Path,
    rows: BTreeMap<String, Profile>,
    mut meta: BTreeMap<String, ProjectProfileMeta>,
    duplicates: &BTreeSet<String>,
) -> (Namespace, BTreeMap<String, DefinitionErr>) {
    let mut tree = Namespace::default();
    let mut pre_errors = BTreeMap::new();
    for (name, profile) in rows {
        let row_meta = meta.remove(&name).unwrap_or_default();
        if let Err(err) =
            check_row_preconditions(path, &name, &profile, &row_meta, duplicates.contains(&name))
        {
            tree.failed.insert(name.clone());
            pre_errors.insert(name, err);
            continue;
        }
        let (frontmatter, extras) =
            profile_to_definition(profile, row_meta.harness, row_meta.extends);
        tree.definitions.insert(
            name,
            Definition {
                path: path.to_owned(),
                pack: None,
                workflow: None,
                body: String::new(),
                frontmatter,
                extras,
            },
        );
    }
    (tree, pre_errors)
}

fn label_error(section: &str, name: &str, mut err: DefinitionErr) -> DefinitionErr {
    err.message = format!("[{section}.{name}]: {}", err.message);
    err
}

fn format_detail(
    start_name: &str,
    first: &DefinitionErr,
    agent_errors: &BTreeMap<String, DefinitionErr>,
    subagent_errors: &BTreeMap<String, DefinitionErr>,
    machine_failure: &impl Fn(&str) -> Option<String>,
) -> String {
    let mut detail = format!("{}: {}", first.path.display(), first.message);
    let mut seen = BTreeSet::from([start_name]);
    let mut cur = first;
    while let DefinitionCause::DependsOnFailed {
        name: dep,
        subagent,
    } = &cur.cause
    {
        let next = if *subagent {
            subagent_errors.get(dep.as_str())
        } else if crate::agents::find_definition(dep).is_none() {
            // A non-subagent kind dependency names a provider harness base (project rows cannot
            // take a kind's name), so resolve it from the machine harness base rather than a
            // rejected row.
            agent_errors
                .get(dep.as_str())
                .or_else(|| subagent_errors.get(dep.as_str()))
        } else {
            None
        };
        if let Some(next_err) = next {
            if !seen.insert(dep.as_str()) {
                break;
            }
            if !cur.message.contains(&next_err.message) {
                detail.push_str("\ncaused by: ");
                detail.push_str(&format!(
                    "{}: {}",
                    next_err.path.display(),
                    next_err.message
                ));
            }
            cur = next_err;
            continue;
        }
        if let Some(machine_detail) = machine_failure(dep)
            && !detail.contains(&machine_detail)
        {
            detail.push_str("\ncaused by: ");
            detail.push_str(&machine_detail);
        }
        break;
    }
    detail
}

/// The error a machine agents `row` meets when `subagents` checks its `subagents:` list: a
/// definition through its own list check, a harness base through the check its written list met at
/// load.
fn machine_subagents_error(
    row: &Profile,
    bases: &BTreeMap<String, AgentFrontmatter>,
    subagents: &SubagentCheck,
) -> Option<DefinitionErr> {
    if let Some(definition) = &row.definition {
        return definition.check_subagents(row, subagents).err();
    }
    let listed = bases
        .get(&row.agent)
        .filter(|_| row.kind_base)?
        .subagents
        .as_deref()?;
    // A harness base's system prompt is its own rendered body, so its origin is the base's file.
    let path = row.system_prompt_file.as_ref()?.origin();
    agent::base_subagents(path, listed, subagents).err()
}

/// A machine agents `row` as a project builds it: its definition's on-demand builds, a tier
/// walk's candidates included, check their `subagents:` lists against `context` and name the
/// detail in `failed_subagents` of a subagent they depend on that failed.
fn in_project(
    row: &Profile,
    context: &Arc<LoadContext>,
    failed_subagents: &Arc<BTreeMap<String, String>>,
) -> Profile {
    let mut row = row.clone();
    row.definition = row
        .definition
        .map(|definition| definition.in_project(context, failed_subagents));
    row
}

fn fallback_contexts(
    agents_home: &Path,
    tiers: &super::super::tiers::TierConfig,
    auto_compact_default: Option<super::super::AutoCompactDefault>,
    machine_subagent_profiles: &ProfilesConfig,
) -> LoadContexts {
    let packs = crate::packs::ResolvedPacks::default();
    let catalog = Arc::new(SkillCatalog::new(SkillCheck::Skip, agents_home, &packs));
    let mut bases = BTreeMap::new();
    let mut failed_bases = BTreeMap::new();
    let built_in = BaseLoad {
        home: agents_home,
        skills: &catalog,
        tiers,
        auto_compact_default,
        traits: &BTreeMap::new(),
    }
    .built_ins(&mut bases, &mut failed_bases, None);
    let shared = Arc::new(SharedLoadState {
        home: agents_home.to_owned(),
        bases,
        base_paths: BTreeMap::new(),
        built_in,
        failed_bases,
        skills: catalog,
        tiers: tiers.clone(),
        auto_compact_default,
    });
    let allowed: BTreeSet<String> = machine_subagent_profiles.0.keys().cloned().collect();
    let subagents = Arc::new(LoadContext {
        shared: Arc::clone(&shared),
        subagents: None,
    });
    let agents = Arc::new(LoadContext {
        shared,
        subagents: Some(Arc::new(SubagentCheck {
            defined: BTreeSet::new(),
            failed: BTreeSet::new(),
            problems: BTreeMap::new(),
            packs: BTreeSet::new(),
            allowed,
            machine_dir: agents_home.join("subagents"),
            project_config: None,
        })),
    });
    LoadContexts {
        agents,
        subagents,
        machine_profiles: Arc::new(BTreeSet::new()),
        traits: Arc::new(BTreeMap::new()),
    }
}

/// Convert and resolve every project `[profiles.*]` and `[subagents.profiles.*]` row through the
/// shared Markdown definition loader without rereading disk.
pub(in crate::config) fn resolve_project_profiles(
    input: ProjectProfilesInput<'_>,
    machine_failure: impl Fn(&str) -> Option<String>,
) -> ProjectProfilesOutput {
    let fallback;
    let contexts = match input.contexts {
        Some(contexts) => contexts,
        None => {
            fallback = fallback_contexts(
                input.agents_home,
                input.tiers,
                input.auto_compact_default,
                input.machine_subagent_profiles,
            );
            &fallback
        }
    };
    let duplicates: BTreeSet<String> = input
        .agents
        .keys()
        .filter(|name| input.subagents.contains_key(*name))
        .cloned()
        .collect();
    let (mut agents_tree, agent_pre_errors) = build_namespace(
        input.config_path,
        input.agents,
        input.agent_meta,
        &duplicates,
    );
    let (mut subagents_tree, subagent_pre_errors) = build_namespace(
        input.config_path,
        input.subagents,
        input.subagent_meta,
        &duplicates,
    );
    let traits = BTreeMap::new();

    // Resolve subagents first so direct project rows validate `subagents = [...]` against them.
    let subagents_scope = LoadScope {
        context: &contexts.subagents,
        traits: &traits,
    };
    let (resolved_subagents, subagent_resolve_errors, foreign_agent_errors) =
        agent::resolve_project_namespace(
            agent::Resolver::new(
                subagents_scope,
                "subagents",
                [&subagents_tree, &agents_tree],
            )
            .with_project(),
        );

    let mut subagent_errors: BTreeMap<String, DefinitionErr> = subagent_pre_errors
        .into_iter()
        .chain(subagent_resolve_errors)
        .map(|(name, err)| {
            let labeled = label_error("subagents.profiles", &name, err);
            (name, labeled)
        })
        .collect();

    // Extend machine SubagentCheck with project subagents (project wins on name collisions).
    let mut subagent_check = contexts
        .agents
        .subagents
        .as_deref()
        .cloned()
        .unwrap_or_default();
    subagent_check.project_config = Some(input.config_path.to_owned());
    for name in resolved_subagents.keys() {
        subagent_check.defined.insert(name.clone());
        subagent_check.allowed.insert(name.clone());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in subagent_errors.keys() {
        subagent_check.failed.insert(name.clone());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }
    let project_check = Arc::new(subagent_check);
    let agents_ctx = Arc::new(LoadContext {
        shared: Arc::clone(&contexts.agents.shared),
        subagents: Some(Arc::clone(&project_check)),
    });
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: &traits,
    };
    let (resolved_agents, mut agent_resolve_errors, _) = agent::resolve_project_namespace(
        agent::Resolver::new(agents_scope, "agents", [&agents_tree, &subagents_tree])
            .with_project(),
    );
    // Preserve an agent row's own error found while resolving a subagent child (where `subagents:`
    // is skipped), so mutual `subagents`/`extends` edges end at the line to fix instead of cycling.
    for (name, err) in foreign_agent_errors {
        agent_resolve_errors.insert(name, err);
    }

    let agent_errors: BTreeMap<String, DefinitionErr> = agent_pre_errors
        .into_iter()
        .chain(agent_resolve_errors)
        .map(|(name, err)| {
            let labeled = label_error("profiles", &name, err);
            (name, labeled)
        })
        .collect();

    let failed_agents: BTreeMap<String, String> = agent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &machine_failure),
            )
        })
        .collect();
    let failed_subagents: BTreeMap<String, String> = subagent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &machine_failure),
            )
        })
        .collect();
    let mut failed_machine_agents = BTreeMap::new();
    let mut failed_machine_bases = BTreeMap::new();
    let mut machine_agents = BTreeMap::new();
    // Only a project subagent that failed can change a machine row's verdict.
    if !subagent_errors.is_empty() {
        let bases = &contexts.agents.shared.bases;
        let failed_children = Arc::new(failed_subagents.clone());
        let refusal = |name: &str, row: &Profile| {
            let error = machine_subagents_error(row, bases, &project_check)?;
            let detail = format_detail(
                name,
                &error,
                &agent_errors,
                &subagent_errors,
                &machine_failure,
            );
            Some((error, detail))
        };
        for (name, row) in input.machine_agents.0.iter().filter(|(name, _)| {
            !resolved_agents.contains_key(*name) && !agent_errors.contains_key(*name)
        }) {
            if let Some((error, detail)) = refusal(name, row) {
                if row.kind_base {
                    let message = detail
                        .strip_prefix(&format!("{}: ", error.path.display()))
                        .unwrap_or(&detail)
                        .to_owned();
                    failed_machine_bases.insert(name.clone(), DefinitionErr { message, ..error });
                }
                failed_machine_agents.insert(name.clone(), detail);
                continue;
            }
            let row = in_project(row, &agents_ctx, &failed_children);
            machine_agents.insert(name.clone(), row);
        }
    }

    for name in agent_errors.keys() {
        agents_tree.definitions.remove(name);
        agents_tree.failed.insert(name.clone());
    }
    for name in subagent_errors.keys() {
        subagents_tree.definitions.remove(name);
        subagents_tree.failed.insert(name.clone());
    }

    let mut errors: Vec<DefinitionErr> = agent_errors.into_values().collect();
    errors.extend(std::mem::take(&mut subagent_errors).into_values());

    ProjectProfilesOutput {
        agents: resolved_agents,
        subagents: resolved_subagents,
        failed_agents,
        failed_subagents,
        failed_machine_agents,
        failed_machine_bases,
        machine_agents,
        agents_tree,
        subagents_tree,
        errors,
    }
}

/// Trusted repository workflow folders and machine/project context handed from
/// `config::effective::load_with_roots`.
pub(in crate::config) struct RepoWorkflowsInput<'a> {
    pub contexts: Option<&'a LoadContexts>,
    pub agents_home: &'a Path,
    pub tiers: &'a super::super::tiers::TierConfig,
    pub auto_compact_default: Option<super::super::AutoCompactDefault>,
    pub machine_agents: &'a ProfilesConfig,
    pub machine_subagent_profiles: &'a ProfilesConfig,
    pub project_agents: Namespace,
    pub project_subagents_tree: Namespace,
    pub project_subagents: &'a BTreeSet<String>,
    pub project_failed_subagents: &'a BTreeMap<String, String>,
    pub workflows: &'a BTreeMap<String, PathBuf>,
}

/// Resolved repository workflow embedded definitions, per-name formatted failure details,
/// per-workflow ordered failure lines, and ordered diagnostics.
pub(in crate::config) struct RepoWorkflowsOutput {
    pub agents: BTreeMap<String, agent::EmbeddedResolved>,
    pub subagents: BTreeMap<String, agent::EmbeddedResolved>,
    pub failed_agents: BTreeMap<String, String>,
    pub failed_subagents: BTreeMap<String, String>,
    pub workflow_failures: BTreeMap<String, Vec<String>>,
    pub errors: Vec<DefinitionErr>,
}

/// Load and resolve embedded `agents/` and `subagents/` definitions of trusted repository
/// workflow folders against same-workflow and repository TOML parents without caching repository
/// files in the machine memo.
pub(in crate::config) fn resolve_repo_workflows(
    input: RepoWorkflowsInput<'_>,
    failure_lookup: impl Fn(&str) -> Option<String>,
) -> RepoWorkflowsOutput {
    let fallback;
    let contexts = match input.contexts {
        Some(contexts) => contexts,
        None => {
            fallback = fallback_contexts(
                input.agents_home,
                input.tiers,
                input.auto_compact_default,
                input.machine_subagent_profiles,
            );
            &fallback
        }
    };

    let mut agents_ns = input.project_agents;
    let mut subagents_ns = input.project_subagents_tree;
    let mut names = BTreeMap::new();
    let validate_teams = super::super::AgentsConfig::default().teams;
    let mut errors = Vec::new();
    let mut agent_pre_errors = BTreeMap::new();
    let mut subagent_pre_errors = BTreeMap::new();
    let mut key_workflow: BTreeMap<String, String> = BTreeMap::new();
    let mut extra_workflow_errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Per-call file cache so `.rimz/workflows/` reads fresh on every effective load while each
    // file is still read once per call (name probe + full parse).
    let texts: RefCell<BTreeMap<PathBuf, TextRead>> = RefCell::new(BTreeMap::new());
    let read_text = |path: &Path| -> TextRead {
        texts
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                std::fs::read_to_string(path)
                    .map(Arc::from)
                    .map_err(Arc::new)
            })
            .clone()
    };

    {
        let mut target = EmbeddedFolderTarget {
            validate_teams: &validate_teams,
            agents: &mut agents_ns,
            subagents: &mut subagents_ns,
            names: &mut names,
        };
        for (workflow, dir) in input.workflows {
            load_embedded_workflow_folder(
                workflow,
                dir,
                EmbeddedScope::Repo,
                &DefinitionCause::WorkflowProblem,
                &mut target,
                &read_text,
                |err| match err {
                    EmbeddedLoadError::Tree(error) => {
                        extra_workflow_errors
                            .entry(workflow.clone())
                            .or_default()
                            .push(error.to_string());
                        errors.push(error);
                    }
                    EmbeddedLoadError::File {
                        namespace,
                        key,
                        error,
                        ..
                    } => {
                        errors.push(error.clone());
                        let pre = if namespace == "agents" {
                            &mut agent_pre_errors
                        } else {
                            &mut subagent_pre_errors
                        };
                        match pre.entry(key) {
                            std::collections::btree_map::Entry::Vacant(slot) => {
                                key_workflow.insert(slot.key().clone(), workflow.clone());
                                slot.insert(error);
                            }
                            std::collections::btree_map::Entry::Occupied(_) => {
                                extra_workflow_errors
                                    .entry(workflow.clone())
                                    .or_default()
                                    .push(error.to_string());
                            }
                        }
                    }
                },
            );
        }
    }

    // A workflow-embedded name declared in both `agents/` and `subagents/` fails in both trees.
    let embedded_agents: Vec<String> = agents_ns
        .definitions
        .keys()
        .filter(|name| name.contains('~'))
        .cloned()
        .collect();
    for name in embedded_agents {
        if subagents_ns.failed.contains(&name) || subagents_ns.definitions.contains_key(&name) {
            agents_ns.failed.insert(name.clone());
            subagents_ns.failed.insert(name.clone());
            if let Some(error) = subagent_pre_errors.get(&name).cloned() {
                agent_pre_errors.entry(name).or_insert(error);
            }
        }
    }

    // Repository workflow embedded definitions obey the closed-parent repository-profile rule:
    // `extends:` may name only a definition of the same workflow or a profile in
    // `.rimz/config.toml`, never a machine (home or pack) profile.
    let is_machine_profile = |name: &str| {
        contexts.machine_profiles.contains(name)
            || input
                .machine_agents
                .0
                .get(name)
                .is_some_and(|row| !row.kind_base)
            || input
                .machine_subagent_profiles
                .0
                .get(name)
                .is_some_and(|row| !row.kind_base)
    };
    let claimed = |ns: &Namespace, key: &str| {
        ns.definitions.contains_key(key) || ns.failed.contains(key) || ns.problems.contains_key(key)
    };
    let check_extends =
        |own: &Namespace, foreign: Option<&Namespace>| -> Vec<(String, String, DefinitionErr)> {
            let mut refused = Vec::new();
            for (key, def) in &own.definitions {
                if own.failed.contains(key) {
                    continue;
                }
                let Some((workflow, bare)) = super::super::split_embedded_profile(key) else {
                    continue;
                };
                let Some(raw) = def.frontmatter.extends.as_deref() else {
                    continue;
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() || crate::agents::find_runtime(trimmed).is_some() {
                    continue;
                }
                let escapes = if trimmed.contains(':') {
                    true
                } else {
                    let candidate = format!("{workflow}~{trimmed}");
                    let in_same_workflow = trimmed != bare
                        && (claimed(own, &candidate)
                            || foreign.is_some_and(|ns| claimed(ns, &candidate)));
                    let in_repo_toml =
                        claimed(own, trimmed) || foreign.is_some_and(|ns| claimed(ns, trimmed));
                    !in_same_workflow && !in_repo_toml && is_machine_profile(trimmed)
                };
                if escapes {
                    refused.push((
                        key.clone(),
                        workflow.to_owned(),
                        DefinitionErr::new(
                            &def.path,
                            format!(
                                "follows machine profile '{trimmed}', which a repository workflow \
                                 definition may not extend; extend a definition of the same \
                                 workflow or a profile in .rimz/config.toml"
                            ),
                        ),
                    ));
                }
            }
            refused
        };
    let refused_agents = check_extends(&agents_ns, None);
    let refused_subagents = check_extends(&subagents_ns, Some(&agents_ns));
    for (key, workflow, error) in refused_agents {
        agents_ns.definitions.remove(&key);
        agents_ns.failed.insert(key.clone());
        errors.push(error.clone());
        key_workflow.insert(key.clone(), workflow);
        agent_pre_errors.insert(key, error);
    }
    for (key, workflow, error) in refused_subagents {
        subagents_ns.definitions.remove(&key);
        subagents_ns.failed.insert(key.clone());
        errors.push(error.clone());
        key_workflow.insert(key.clone(), workflow);
        subagent_pre_errors.insert(key, error);
    }

    // Resolve embedded subagents first so embedded agents validate `subagents:` against them.
    let repo_workflow_names: BTreeSet<String> = input.workflows.keys().cloned().collect();
    let subagents_scope = LoadScope {
        context: &contexts.subagents,
        traits: &contexts.traits,
    };
    let (resolved_subagents, subagent_resolve_errors, foreign_agent_errors) =
        agent::resolve_embedded_namespace(
            agent::Resolver::new(subagents_scope, "subagents", [&subagents_ns, &agents_ns])
                .with_repo_workflows(repo_workflow_names.clone()),
        );
    errors.extend(subagent_resolve_errors.values().cloned());
    let subagent_errors: BTreeMap<String, DefinitionErr> = subagent_pre_errors
        .into_iter()
        .chain(subagent_resolve_errors)
        .collect();

    // Start from shared machine subagents only (drop every machine embedded row so an overridden
    // home or pack workflow's subagents never bleed into a repository workflow), then overlay
    // trusted project TOML subagents and this call's repository workflow subagents.
    let mut subagent_check = contexts
        .agents
        .subagents
        .as_deref()
        .cloned()
        .unwrap_or_default();
    subagent_check.project_config = None;
    subagent_check.defined.retain(|name| !name.contains('~'));
    subagent_check.failed.retain(|name| !name.contains('~'));
    subagent_check
        .problems
        .retain(|name, _| !name.contains('~'));
    subagent_check.allowed.retain(|name| !name.contains('~'));
    for name in input.project_subagents {
        subagent_check.defined.insert(name.clone());
        subagent_check.allowed.insert(name.clone());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in input.project_failed_subagents.keys() {
        subagent_check.failed.insert(name.clone());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in resolved_subagents.keys() {
        subagent_check.defined.insert(name.clone());
        subagent_check.allowed.insert(name.clone());
        subagent_check.failed.remove(name);
        subagent_check.problems.remove(name);
    }
    for name in subagent_errors.keys() {
        subagent_check.failed.insert(name.clone());
        subagent_check.allowed.remove(name);
        subagent_check.defined.remove(name);
        subagent_check.problems.remove(name);
    }

    let agents_ctx = Arc::new(LoadContext {
        shared: Arc::clone(&contexts.agents.shared),
        subagents: Some(Arc::new(subagent_check)),
    });
    let agents_scope = LoadScope {
        context: &agents_ctx,
        traits: &contexts.traits,
    };
    let (mut resolved_agents, mut agent_resolve_errors, _) = agent::resolve_embedded_namespace(
        agent::Resolver::new(agents_scope, "agents", [&agents_ns, &subagents_ns])
            .with_repo_workflows(repo_workflow_names),
    );
    // Preserve an agent's own non-subagent error found while resolving a subagent child so mutual
    // `subagents`/`extends` edges end at the line to fix instead of cycling.
    for (name, err) in foreign_agent_errors {
        agent_resolve_errors.insert(name, err);
    }
    errors.extend(agent_resolve_errors.values().cloned());
    let agent_errors: BTreeMap<String, DefinitionErr> = agent_pre_errors
        .into_iter()
        .chain(agent_resolve_errors)
        .collect();

    let failed_agents: BTreeMap<String, String> = agent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &failure_lookup),
            )
        })
        .collect();
    let failed_subagents: BTreeMap<String, String> = subagent_errors
        .iter()
        .map(|(name, err)| {
            (
                name.clone(),
                format_detail(name, err, &agent_errors, &subagent_errors, &failure_lookup),
            )
        })
        .collect();

    let mut workflow_failures: BTreeMap<String, Vec<String>> = input
        .workflows
        .keys()
        .map(|workflow| (workflow.clone(), Vec::new()))
        .collect();
    let mut push_failure = |workflow: &str, detail: &str| {
        if let Some(list) = workflow_failures.get_mut(workflow)
            && !list.iter().any(|existing| existing == detail)
        {
            list.push(detail.to_owned());
        }
    };
    for (key, detail) in &failed_agents {
        if let Some(workflow) = agents_ns
            .definitions
            .get(key)
            .and_then(|def| def.workflow.as_deref())
            .or_else(|| key_workflow.get(key).map(String::as_str))
        {
            push_failure(workflow, detail);
        }
    }
    for (key, detail) in &failed_subagents {
        if let Some(workflow) = subagents_ns
            .definitions
            .get(key)
            .and_then(|def| def.workflow.as_deref())
            .or_else(|| key_workflow.get(key).map(String::as_str))
        {
            push_failure(workflow, detail);
        }
    }
    for (workflow, extras) in extra_workflow_errors {
        for detail in extras {
            push_failure(&workflow, &detail);
        }
    }

    if !failed_subagents.is_empty() || !input.project_failed_subagents.is_empty() {
        let mut combined_failed_subagents = input.project_failed_subagents.clone();
        combined_failed_subagents.extend(failed_subagents.clone());
        let failed_children = Arc::new(combined_failed_subagents);
        for entry in resolved_agents.values_mut() {
            entry.profile = in_project(&entry.profile, &agents_ctx, &failed_children);
        }
    }

    RepoWorkflowsOutput {
        agents: resolved_agents,
        subagents: resolved_subagents,
        failed_agents,
        failed_subagents,
        workflow_failures,
        errors,
    }
}
