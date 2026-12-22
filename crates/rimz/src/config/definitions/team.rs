use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::agents;
use crate::config::engine;
use crate::config::{FlipCompact, Profile, PromptSource, RoleBinding, Team, TeamSignalBinding};
use crate::harness::team_prompt::BUILT_IN_CONSENSUS;
use crate::store::message::AutoCompact;

use super::frontmatter::{RoleFrontmatter, SignalFrontmatter, TeamFrontmatter};
use super::{
    Definition, DefinitionCause, DefinitionErr, LoadScope, LoadedDefinitions, Namespace,
    ProfilesConfig, TextRead, agent, catalog, frontmatter, traits,
};

struct SeatLoader<'a> {
    scope: LoadScope<'a>,
    machine_traits: Option<&'a BTreeMap<String, crate::packs::ClaimResolution>>,
    read_trait: Option<&'a dyn Fn(&Path) -> TextRead>,
    agents: &'a Namespace,
    subagents: &'a Namespace,
    is_repo: bool,
}

struct SeatTeam<'a> {
    name: &'a str,
    team: &'a Team,
    traits: &'a [String],
    reflects: bool,
}

pub(super) struct RepoTeamsInput<'a> {
    pub scope: LoadScope<'a>,
    pub machine_traits: &'a BTreeMap<String, crate::packs::ClaimResolution>,
    pub agents: &'a Namespace,
    pub subagents: &'a Namespace,
    pub resolved_profiles: &'a ProfilesConfig,
    pub resolved_subagents: &'a ProfilesConfig,
    pub commands: &'a super::CommandsConfig,
    pub files: &'a [(String, PathBuf)],
    pub pre_failed: BTreeMap<String, DefinitionErr>,
    pub read_text: &'a dyn Fn(&Path) -> TextRead,
}

pub(super) struct RepoTeamsOutput {
    pub teams: BTreeMap<String, Team>,
    pub team_sources: BTreeMap<String, PathBuf>,
    pub seat_profiles: BTreeMap<String, Profile>,
    pub seat_sources: BTreeMap<String, PathBuf>,
    pub failed_teams: BTreeMap<String, DefinitionErr>,
    pub failed_seats: BTreeMap<String, DefinitionErr>,
    pub errors: Vec<DefinitionErr>,
}

enum TeamFileOutcome {
    Loaded {
        name: String,
        team: Team,
        profiles: Vec<(RoleBinding, Profile)>,
        role_names: Vec<String>,
    },
    Duplicate {
        name: String,
        previous: PathBuf,
        role_names: Vec<String>,
        error: DefinitionErr,
    },
    SeatErrors {
        name: String,
        role_names: Vec<String>,
        errors: Vec<DefinitionErr>,
    },
    Failed {
        name: String,
        role_names: Vec<String>,
        error: DefinitionErr,
    },
}

fn load_team_file(
    seats: &SeatLoader<'_>,
    stem: String,
    path: &Path,
    resolved_profiles: &ProfilesConfig,
    read_text: &(impl Fn(&Path) -> TextRead + ?Sized),
    pre_check_name: impl FnOnce(&str, &Path) -> Result<(), DefinitionErr>,
    names: &mut BTreeMap<String, PathBuf>,
) -> TeamFileOutcome {
    let mut name = stem;
    let mut role_names = Vec::new();
    let parse_and_seats = (|| -> Result<TeamFileOutcome, DefinitionErr> {
        let text = read_text(path).map_err(|error| DefinitionErr::new(path, error.to_string()))?;
        let (yaml, body) = frontmatter::split(path, &text)?;
        let fm: TeamFrontmatter = frontmatter::parse(path, yaml)?;
        name = fm.name.clone().unwrap_or_else(|| name.clone());
        if !super::is_safe_name(&name) {
            return Err(DefinitionErr::new(
                path,
                format!("unsafe team name {name:?}"),
            ));
        }
        let built_roster = roster(
            seats.scope,
            path,
            &name,
            &fm,
            body,
            seats.is_repo,
            read_text,
        );
        if let Ok((team, _)) = &built_roster {
            role_names.extend(team.roles.iter().map(|binding| binding.profile.clone()));
        }
        if let Some(previous) = names.insert(name.clone(), path.to_owned()) {
            let error = DefinitionErr::new(path, format!("team '{name}' is declared twice"));
            return Ok(TeamFileOutcome::Duplicate {
                name: name.clone(),
                previous,
                role_names: std::mem::take(&mut role_names),
                error,
            });
        }
        pre_check_name(&name, path)?;
        let (team, reflects) = built_roster?;
        let seat_team = SeatTeam {
            name: &name,
            team: &team,
            traits: fm.traits.as_deref().unwrap_or(&[]),
            reflects,
        };
        let mut profiles = Vec::new();
        let mut seat_errs = Vec::new();
        for (role, binding) in fm.roles.iter().zip(&team.roles) {
            match seats.load(path, role, binding, &seat_team, resolved_profiles) {
                Ok(profile) => profiles.push((binding.clone(), profile)),
                Err(error) => seat_errs.push(error),
            }
        }
        if !seat_errs.is_empty() {
            return Ok(TeamFileOutcome::SeatErrors {
                name: name.clone(),
                role_names: std::mem::take(&mut role_names),
                errors: seat_errs,
            });
        }
        Ok(TeamFileOutcome::Loaded {
            name: name.clone(),
            team,
            profiles,
            role_names: std::mem::take(&mut role_names),
        })
    })();
    match parse_and_seats {
        Ok(outcome) => outcome,
        Err(error) => TeamFileOutcome::Failed {
            name,
            role_names,
            error,
        },
    }
}

fn roster_failure_err(
    name: &str,
    path: &Path,
    error: crate::harness::spec::LayoutErr,
    failed_teams: &BTreeMap<String, DefinitionErr>,
) -> DefinitionErr {
    match error {
        crate::harness::spec::LayoutErr::FailedProfile(failed) => {
            let display = crate::config::public_profile_name(&failed);
            DefinitionErr::new(
                path,
                format!("team '{name}' layout names failed definition '{display}'"),
            )
            .with_cause(DefinitionCause::DependsOnFailed {
                name: failed,
                subagent: false,
            })
        }
        crate::harness::spec::LayoutErr::UnknownRoleInLayout { ref role, .. } => {
            let bare = crate::config::public_profile_name(role);
            let cell = bare.split_once(':').map_or(bare, |(head, _)| head);
            let base = cell.strip_suffix("-fast").unwrap_or(cell);
            let mut err = DefinitionErr::new(path, error.to_string());
            if let Some((ref_team, _)) = base.split_once('.')
                && failed_teams.contains_key(ref_team)
            {
                err = err.with_cause(DefinitionCause::DependsOnFailed {
                    name: ref_team.to_owned(),
                    subagent: false,
                });
            }
            err
        }
        error => DefinitionErr::new(path, error.to_string()),
    }
}

fn check_teams_fixpoint<S>(
    state: &mut S,
    commands: &super::CommandsConfig,
    mut find_failures: impl FnMut(
        &S,
        &super::CommandsConfig,
    ) -> Vec<(String, crate::harness::spec::LayoutErr)>,
    mut on_fail: impl FnMut(&mut S, String, crate::harness::spec::LayoutErr),
) {
    loop {
        let failures = find_failures(state, commands);
        if failures.is_empty() {
            return;
        }
        for (name, error) in failures {
            on_fail(state, name, error);
        }
    }
}

fn validate_team_map<'a>(
    teams: impl Iterator<Item = (&'a String, &'a Team)>,
    table: &ProfilesConfig,
    commands: &super::CommandsConfig,
    repo_claims_team: impl Fn(&str) -> bool,
) -> Vec<(String, crate::harness::spec::LayoutErr)> {
    teams
        .filter_map(|(name, team)| {
            let error = crate::harness::spec::validate_team_roster(
                name,
                team,
                table,
                commands,
                &repo_claims_team,
            )
            .err()?;
            Some((name.clone(), error))
        })
        .collect()
}

pub(super) fn load(
    scope: LoadScope<'_>,
    [agents, subagents]: [&Namespace; 2],
    sources: &catalog::Catalog,
    commands: &super::CommandsConfig,
    loaded: &mut LoadedDefinitions,
) {
    let seats = SeatLoader {
        scope,
        machine_traits: None,
        read_trait: None,
        agents,
        subagents,
        is_repo: false,
    };
    let read_text = |path: &Path| scope.context.shared.skills.read_text(path);
    let mut names = BTreeMap::new();
    for item in sources
        .items
        .iter()
        .filter(|item| item.kind == crate::packs::ItemType::Teams && item.selected())
    {
        let path = &item.path;
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let outcome = load_team_file(
            &seats,
            stem,
            path,
            &loaded.agent_profiles,
            &read_text,
            |_, _| Ok(()),
            &mut names,
        );
        let mark_failed = |loaded: &mut LoadedDefinitions, name: &str, role_names: &[String]| {
            if check_team_name(
                name,
                &loaded.agent_profiles,
                &loaded.subagent_profiles,
                commands,
            )
            .is_ok()
            {
                loaded.failed_teams.insert(name.to_owned());
            }
            for failed in std::iter::once(name).chain(role_names.iter().map(String::as_str)) {
                loaded
                    .failed
                    .entry(failed.to_owned())
                    .or_default()
                    .insert(path.clone());
            }
        };
        match outcome {
            TeamFileOutcome::Loaded {
                name,
                team,
                profiles,
                role_names,
            } => {
                if item.pack.is_some()
                    && let Err(error) = check_team_name(
                        &name,
                        &loaded.agent_profiles,
                        &loaded.subagent_profiles,
                        commands,
                    )
                {
                    loaded
                        .errors
                        .push(item.own_error(DefinitionErr::new(path, error.to_string())));
                    mark_failed(loaded, &name, &role_names);
                    continue;
                }
                let origin = super::DefinitionOrigin::new(item.pack.as_ref(), None);
                for (binding, profile) in profiles {
                    loaded.insert("agents", &binding.profile, path, &origin, profile);
                    if let Some(row) = loaded.rows.last_mut() {
                        row.keep_warm = team.keep_warm(Some(&binding.role));
                        row.namespace = "team".to_owned();
                        row.team = Some(name.clone());
                        row.role = Some(binding.role.clone());
                        row.owns = binding.owns.clone();
                        row.signals = binding.signals.clone();
                    }
                }
                loaded.sources.teams.insert(name.clone(), path.clone());
                loaded.teams.0.insert(name, team);
            }
            TeamFileOutcome::Duplicate {
                name,
                previous,
                role_names,
                error,
            } => {
                loaded
                    .failed
                    .entry(name.clone())
                    .or_default()
                    .insert(previous);
                loaded.teams.0.remove(&name);
                loaded.sources.teams.remove(&name);
                loaded.rows.retain(|row| {
                    if row.team.as_deref() != Some(&name) {
                        return true;
                    }
                    loaded.agent_profiles.0.remove(&row.name);
                    loaded.sources.agent_profiles.remove(&row.name);
                    loaded
                        .failed
                        .entry(row.name.clone())
                        .or_default()
                        .extend([row.source.clone(), path.clone()]);
                    false
                });
                loaded.errors.push(item.own_error(error));
                mark_failed(loaded, &name, &role_names);
            }
            TeamFileOutcome::SeatErrors {
                name,
                role_names,
                errors,
            } => {
                loaded.errors.extend(errors.into_iter().map(|error| {
                    if matches!(error.cause, DefinitionCause::DependsOnFailed { .. }) {
                        error
                    } else {
                        item.own_error(error)
                    }
                }));
                mark_failed(loaded, &name, &role_names);
            }
            TeamFileOutcome::Failed {
                name,
                role_names,
                error,
            } => {
                loaded.errors.push(item.own_error(error));
                mark_failed(loaded, &name, &role_names);
            }
        }
    }
    check_teams_fixpoint(
        loaded,
        commands,
        |loaded, commands| {
            let mut table = loaded.agent_profiles.clone();
            table.set_failed_rows(
                loaded
                    .failed
                    .keys()
                    .filter(|name| {
                        !loaded.agent_profiles.0.contains_key(*name)
                            && crate::agents::find_runtime(name).is_none()
                            && (agents.definitions.contains_key(*name)
                                || agents.failed.contains(*name)
                                || name.contains('.'))
                    })
                    .map(|name| (name.clone(), name.clone()))
                    .collect(),
            );
            validate_team_map(
                loaded.teams.0.iter().filter(|(name, _)| {
                    check_team_name(
                        name,
                        &loaded.agent_profiles,
                        &loaded.subagent_profiles,
                        commands,
                    )
                    .is_ok()
                }),
                &table,
                commands,
                |_| false,
            )
        },
        |loaded, name, error| {
            let (Some(team), Some(path)) = (
                loaded.teams.0.remove(&name),
                loaded.sources.teams.remove(&name),
            ) else {
                return;
            };
            let empty = BTreeMap::new();
            let error = roster_failure_err(&name, &path, error, &empty);
            loaded.errors.push(
                match sources
                    .items
                    .iter()
                    .find(|item| item.pack.is_some() && item.path == path)
                {
                    Some(item) => item.own_error(error),
                    None => error,
                },
            );
            loaded.rows.retain(|row| {
                if row.team.as_deref() != Some(&name) {
                    return true;
                }
                loaded.agent_profiles.0.remove(&row.name);
                loaded.sources.agent_profiles.remove(&row.name);
                false
            });
            loaded.failed_teams.insert(name.clone());
            let seats = team.roles.iter().map(|binding| &binding.profile);
            for failed in std::iter::once(&name).chain(seats) {
                loaded
                    .failed
                    .entry(failed.clone())
                    .or_default()
                    .insert(path.clone());
            }
        },
    );
}

pub(super) fn load_repo(input: RepoTeamsInput<'_>) -> RepoTeamsOutput {
    let seats = SeatLoader {
        scope: input.scope,
        machine_traits: Some(input.machine_traits),
        read_trait: Some(input.read_text),
        agents: input.agents,
        subagents: input.subagents,
        is_repo: true,
    };
    let mut names = BTreeMap::new();
    let mut output = RepoTeamsOutput {
        teams: BTreeMap::new(),
        team_sources: BTreeMap::new(),
        seat_profiles: BTreeMap::new(),
        seat_sources: BTreeMap::new(),
        failed_teams: input.pre_failed,
        failed_seats: BTreeMap::new(),
        errors: Vec::new(),
    };
    let check_name = |name: &str, path: &Path| {
        crate::harness::spec::validate_repo_team_name(
            name,
            input.resolved_profiles,
            input.resolved_subagents,
            input.commands,
        )
        .map_err(|err| DefinitionErr::new(path, err.to_string()))
    };
    for (stem, path) in input.files {
        let outcome = load_team_file(
            &seats,
            stem.clone(),
            path,
            input.resolved_profiles,
            input.read_text,
            check_name,
            &mut names,
        );
        let record_repo_err = |output: &mut RepoTeamsOutput,
                               name: String,
                               role_names: Vec<String>,
                               error: DefinitionErr| {
            output.errors.push(error.clone());
            if super::is_safe_name(&name) && check_name(&name, path).is_ok() {
                output.failed_teams.insert(name, error.clone());
                for seat_key in role_names {
                    output.failed_seats.insert(seat_key, error.clone());
                }
            }
        };
        match outcome {
            TeamFileOutcome::Loaded {
                name,
                team,
                profiles,
                ..
            } => {
                for (binding, profile) in profiles {
                    output
                        .seat_profiles
                        .insert(binding.profile.clone(), profile);
                    output.seat_sources.insert(binding.profile, path.clone());
                }
                output.team_sources.insert(name.clone(), path.clone());
                output.teams.insert(name, team);
            }
            TeamFileOutcome::Duplicate {
                name,
                role_names,
                error,
                ..
            } => {
                if let Some(old_team) = output.teams.remove(&name) {
                    output.team_sources.remove(&name);
                    for binding in &old_team.roles {
                        output.seat_profiles.remove(&binding.profile);
                        output.seat_sources.remove(&binding.profile);
                        output
                            .failed_seats
                            .insert(binding.profile.clone(), error.clone());
                    }
                }
                record_repo_err(&mut output, name, role_names, error);
            }
            TeamFileOutcome::SeatErrors {
                name,
                role_names,
                errors,
            } => {
                let first = errors
                    .iter()
                    .find(|err| {
                        matches!(
                            err.cause,
                            DefinitionCause::HeldItem(_) | DefinitionCause::DependsOnFailed { .. }
                        )
                    })
                    .unwrap_or(&errors[0])
                    .clone();
                output.errors.extend(errors);
                output
                    .failed_teams
                    .entry(name)
                    .or_insert_with(|| first.clone());
                for seat_key in role_names {
                    output
                        .failed_seats
                        .entry(seat_key)
                        .or_insert_with(|| first.clone());
                }
            }
            TeamFileOutcome::Failed {
                name,
                role_names,
                error,
            } => record_repo_err(&mut output, name, role_names, error),
        }
    }
    check_teams_fixpoint(
        &mut output,
        input.commands,
        |output, commands| {
            let mut table = input.resolved_profiles.clone();
            table.0.extend(output.seat_profiles.clone());
            let mut failed_rows = BTreeMap::new();
            for key in input.agents.failed.iter().chain(
                input
                    .agents
                    .definitions
                    .keys()
                    .filter(|key| !key.contains(':') && !table.0.contains_key(*key)),
            ) {
                if crate::agents::find_runtime(key).is_none() {
                    failed_rows.insert(key.clone(), key.clone());
                }
            }
            for key in input.resolved_profiles.failed_rows().keys() {
                failed_rows.insert(key.clone(), key.clone());
            }
            for key in output.failed_seats.keys() {
                failed_rows.insert(key.clone(), key.clone());
            }
            table.set_failed_rows(failed_rows);
            validate_team_map(output.teams.iter(), &table, commands, |team| {
                output.teams.contains_key(team) || output.failed_teams.contains_key(team)
            })
        },
        |output, name, error| {
            let (Some(team), Some(path)) = (
                output.teams.remove(&name),
                output.team_sources.remove(&name),
            ) else {
                return;
            };
            let error = roster_failure_err(&name, &path, error, &output.failed_teams);
            output.errors.push(error.clone());
            output.failed_teams.insert(name, error.clone());
            for binding in &team.roles {
                output.seat_profiles.remove(&binding.profile);
                output.seat_sources.remove(&binding.profile);
                output
                    .failed_seats
                    .insert(binding.profile.clone(), error.clone());
            }
        },
    );
    output
}

pub(super) fn check_team_name(
    name: &str,
    agent_profiles: &ProfilesConfig,
    subagent_profiles: &ProfilesConfig,
    commands: &super::CommandsConfig,
) -> Result<(), crate::harness::spec::LayoutErr> {
    for profiles in [agent_profiles, subagent_profiles] {
        crate::harness::spec::validate_team_name(name, profiles, commands)?;
    }
    Ok(())
}

fn roster(
    scope: LoadScope<'_>,
    path: &Path,
    name: &str,
    fm: &TeamFrontmatter,
    body: &str,
    is_repo: bool,
    read_text: &(impl Fn(&Path) -> TextRead + ?Sized),
) -> Result<(Team, bool), DefinitionErr> {
    let fail = |message: String| DefinitionErr::new(path, format!("team '{name}' {message}"));
    if body.trim().is_empty() {
        return Err(fail("has no body; its pipeline is the body".to_owned()));
    }
    if fm.roles.is_empty() {
        return Err(fail("lists no roles".to_owned()));
    }
    let stages = fm.stages.clone().unwrap_or_default();
    if stages.is_empty() {
        return Err(fail("declares no `stages:`; rimz gives an unstaged team neither the consensus nor its pipeline".to_owned()));
    }
    let mut handles = BTreeSet::new();
    let mut owners = BTreeMap::new();
    let mut roles = Vec::new();
    for role in &fm.roles {
        super::refuse_embedded_reference(path, &role.profile)?;
        if let Some(subagents) = role.subagents.as_deref() {
            for entry in subagents {
                super::refuse_embedded_reference(path, frontmatter::added(entry))?;
            }
        }
        let handle = role.role.as_deref().unwrap_or(&role.profile);
        if crate::harness::spec::invalid_role_name(handle) {
            return Err(DefinitionErr::new(
                path,
                crate::harness::spec::LayoutErr::InvalidRoleName {
                    team: name.to_owned(),
                    name: handle.to_owned(),
                }
                .to_string(),
            ));
        }
        if !handles.insert(handle) {
            return Err(fail(format!("declares role handle '{handle}' twice")));
        }
        let owns = role.owns.clone().unwrap_or_default();
        for stage in &owns {
            if !stages.contains(stage) {
                return Err(fail(format!(
                    "role '{handle}' owns unknown stage '{stage}'"
                )));
            }
            if let Some(previous) = owners.insert(stage.clone(), handle) {
                return Err(fail(format!(
                    "stage '{stage}' owned by both '{previous}' and '{handle}'"
                )));
            }
        }
        let seat_profile = if is_repo {
            let seat = crate::config::repo_profile_key(&format!("{name}.{handle}"));
            if crate::config::split_repo_profile(&seat).is_none() {
                return Err(fail(format!(
                    "role handle '{handle}' cannot be a repository seat key; use ASCII letters, digits, `_`, or `-`"
                )));
            }
            seat
        } else {
            format!("{name}.{handle}")
        };
        roles.push(RoleBinding {
            role: handle.to_owned(),
            profile: seat_profile,
            flip_compact: role
                .flip_compact
                .as_deref()
                .map(|value| flip_compact(path, value))
                .transpose()?,
            idle_compact: None,
            smart_compact: None,
            keep_warm: role.keep_warm.clone(),
            signals: signals(path, role.signals.as_deref())?,
            owns,
            mode: None,
            model: None,
            effort: None,
            fast: role.fast,
            budget: None,
            auto_compact: None,
        });
    }
    let leader = match fm.leader.as_deref() {
        Some(leader) => {
            if !handles.contains(leader) {
                return Err(fail(format!(
                    "names leader '{leader}', not a declared role"
                )));
            }
            leader.to_owned()
        }
        None => {
            let (first_role, rest_roles) = roles
                .split_first()
                .expect("fm.roles was checked non-empty above");
            crate::harness::spec::default_role_leader(first_role, rest_roles, fm.layout.as_deref())
                .to_owned()
        }
    };
    for stage in &stages {
        if !owners.contains_key(stage) {
            return Err(fail(format!("stage '{stage}' has no owner")));
        }
    }
    if let Some(owner) = owners.get("Implement")
        && owners.get("Review") == Some(owner)
    {
        return Err(fail(format!(
            "seats Implement and Review on '{owner}'; the producer of a stage never referees it"
        )));
    }
    if let Some(layout) = fm.layout.as_deref() {
        for cell in layout.split([',', '+', '/']) {
            for token in cell.split([':', '#']) {
                super::refuse_embedded_reference(path, token)?;
            }
        }
    }
    let consensus = fm.consensus.clone().unwrap_or_default();
    let pieces = traits::consensus(
        &traits::ConsensusInput {
            home: &scope.context.shared.home,
            claims: scope.traits,
            held_repo: scope.held_traits,
            source: path,
            name,
            names: &consensus,
            stages: &stages,
        },
        read_text,
    )?;
    let texts = pieces.sources.iter().filter_map(|source| match source {
        PromptSource::Text { text, .. } => Some(text.as_str()),
        PromptSource::File(_) => None,
    });
    for text in std::iter::once(BUILT_IN_CONSENSUS)
        .chain(texts)
        .chain([body])
    {
        if let Some(handle) = undeclared_handle(text, &handles) {
            return Err(fail(format!("references undeclared handle '@{handle}'")));
        }
    }
    let mut files = pieces.sources;
    files.push(PromptSource::Text {
        origin: path.to_owned(),
        text: body.trim().to_owned(),
    });
    let team = Team {
        keep_warm: fm.keep_warm.clone(),
        roles,
        leader: Some(leader),
        layout: fm.layout.clone(),
        stages,
        consensus,
        append_system_prompt_files: files,
    };
    Ok((team, pieces.shipped_reflect))
}

fn undeclared_handle<'a>(text: &'a str, handles: &BTreeSet<&str>) -> Option<&'a str> {
    let mut fence = None;
    for line in text.lines() {
        if let Some((ch, len)) = fence {
            if is_closing_fence(line, ch, len) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = opening_fence(line) {
            fence = Some(opened);
            continue;
        }
        for (at, _) in line.match_indices('@') {
            if line[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '+'))
            {
                continue;
            }
            let tail = &line[at + 1..];
            if !tail.starts_with(|c: char| c.is_ascii_alphabetic()) {
                continue;
            }
            let end = tail
                .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                .unwrap_or(tail.len());
            if tail[end..].starts_with('/') {
                continue;
            }
            let handle = &tail[..end];
            if !handles.contains(handle)
                && !matches!(handle, "all" | "rimz" | "leader")
                && agents::find_definition(handle).is_none()
            {
                return Some(handle);
            }
        }
    }
    None
}

fn opening_fence(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let ch = *trimmed.as_bytes().first()?;
    if !matches!(ch, b'`' | b'~') {
        return None;
    }
    let len = trimmed.bytes().take_while(|&b| b == ch).count();
    if len < 3 {
        return None;
    }
    if ch == b'`' && trimmed[len..].contains('`') {
        return None;
    }
    Some((ch, len))
}

fn is_closing_fence(line: &str, ch: u8, open_len: usize) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let len = trimmed.bytes().take_while(|&b| b == ch).count();
    len >= open_len && trimmed[len..].bytes().all(|b| matches!(b, b' ' | b'\t'))
}

impl SeatLoader<'_> {
    fn load(
        &self,
        path: &Path,
        role: &RoleFrontmatter,
        binding: &RoleBinding,
        seat_team: &SeatTeam<'_>,
        resolved_profiles: &ProfilesConfig,
    ) -> Result<Profile, DefinitionErr> {
        let name = seat_team.name;
        let handle = binding.role.as_str();
        let resolved_key = if self.is_repo {
            crate::config::resolve_profile_name(
                crate::config::ProfileReferrer::Repo,
                &role.profile,
                false,
                |candidate| {
                    self.agents.definitions.contains_key(candidate)
                        || self.agents.failed.contains(candidate)
                        || self.agents.problems.contains_key(candidate)
                        || resolved_profiles.0.contains_key(candidate)
                        || resolved_profiles.failed(candidate).is_some()
                },
            )
            .into_owned()
        } else {
            role.profile.clone()
        };
        let display = crate::config::public_profile_name(&resolved_key);
        let failed_profile_err = || {
            DefinitionErr::new(
                path,
                format!("team '{name}' role '{handle}' selects failed profile '{display}'"),
            )
            .with_cause(DefinitionCause::DependsOnFailed {
                name: resolved_key.clone(),
                subagent: false,
            })
        };
        let Some(definition) = self.agents.lookup(&resolved_key, path)? else {
            if self.agents.failed.contains(&resolved_key)
                || resolved_profiles.failed(&resolved_key).is_some()
            {
                return Err(failed_profile_err());
            }
            return Err(DefinitionErr::new(
                path,
                format!(
                    "team '{name}' role '{handle}' selects unknown profile '{}'; team roles can select definitions from agents only",
                    role.profile
                ),
            ));
        };
        let Some(original) = resolved_profiles.0.get(&resolved_key) else {
            return Err(failed_profile_err());
        };
        if role
            .model
            .as_deref()
            .is_some_and(crate::config::is_inherit_model)
        {
            return Err(DefinitionErr::new(
                path,
                format!(
                    "team '{name}' role '{handle}' sets `model: inherit`, which is only \
                     supported in subagent profiles; set a model, a tier, or omit `model:`"
                ),
            ));
        }
        let mut fm = role.overlay();
        if self.is_repo
            && let Some(subagents) = self.scope.context.subagents.as_deref()
            && let Some(listed) = fm.subagents.as_mut()
        {
            for entry in listed.iter_mut() {
                let bare = frontmatter::added(entry);
                let resolved = crate::config::resolve_profile_name(
                    crate::config::ProfileReferrer::Repo,
                    bare,
                    false,
                    |candidate| {
                        subagents.defined.contains(candidate)
                            || subagents.failed.contains(candidate)
                            || subagents.problems.contains_key(candidate)
                            || self.agents.definitions.contains_key(candidate)
                            || self.agents.failed.contains(candidate)
                            || self.agents.problems.contains_key(candidate)
                    },
                );
                if resolved != bare {
                    *entry = if frontmatter::is_plus(entry) {
                        format!("+{resolved}")
                    } else {
                        resolved.into_owned()
                    };
                }
            }
        }
        let role_overlay = fm.clone();
        fm.check_plus().map_err(|message| {
            DefinitionErr::new(path, format!("team '{name}' role '{handle}' {message}"))
        })?;
        fm.inherit(
            original
                .definition
                .as_ref()
                .map_or(&definition.frontmatter, |source| source.frontmatter()),
        );
        let kind = engine::seat_kind(
            &original.agent,
            fm.model.as_deref(),
            role.model.is_some(),
            self.scope.context.shared.tiers.models(),
        );
        fm.harness = if role.tier.is_some() && !agents::runs_other_providers_models(kind) {
            None
        } else if role.model.is_some() {
            Some(kind.to_owned())
        } else if original.kind_base {
            Some(original.agent.clone())
        } else if let Some(source) = &original.definition {
            source
                .preference()
                .family
                .clone()
                .or_else(|| Some(kind.to_owned()))
        } else {
            Some(kind.to_owned())
        };
        if let Some(variant) = fm
            .harness
            .as_deref()
            .and_then(|harness| engine::variant(harness, &original.agent, original.variant))
        {
            fm.harness = Some(variant.name.to_owned());
        }
        fm.description = definition.frontmatter.description.clone();
        let team_scope = if self.is_repo {
            traits::TraitScope::Repo
        } else {
            traits::TraitScope::Machine
        };
        let mut seat_traits = Vec::new();
        for entry in definition.traits.iter().cloned().chain(
            role.traits
                .iter()
                .flatten()
                .chain(seat_team.traits)
                .map(|name| traits::ScopedTrait {
                    name: name.clone(),
                    scope: team_scope,
                }),
        ) {
            if !seat_traits.contains(&entry) {
                seat_traits.push(entry);
            }
        }
        let seat_info = agent::SeatInfo {
            edits: agent::SeatEdits::for_seat(seat_team.team, handle, seat_team.reflects),
            team: name.to_owned(),
            role: handle.to_owned(),
            agent: resolved_key.clone(),
            profile_name: binding.profile.clone(),
        };
        let ancestor_crafts: Vec<_> = original
            .append_system_prompt_files
            .iter()
            .filter(|source| source.origin() != definition.path)
            .cloned()
            .collect();
        let ancestor_chain = original
            .definition
            .as_ref()
            .map(|source| source.chain().to_vec())
            .unwrap_or_else(|| vec![resolved_key.clone()]);
        let mut seat_writers = original
            .definition
            .as_ref()
            .map(|source| source.writers().clone())
            .unwrap_or_default();
        seat_writers.overlay_from(&role_overlay, &seat_info.profile_name, path);
        let tree = Namespace {
            definitions: BTreeMap::from([(
                binding.profile.clone(),
                Definition {
                    path: path.to_owned(),
                    pack: None,
                    workflow: None,
                    body: definition.body.clone(),
                    traits: seat_traits,
                    frontmatter: fm,
                },
            )]),
            failed: BTreeSet::new(),
            ..Namespace::default()
        };
        let mut resolver = agent::Resolver::new(self.scope, "agents", [&tree, self.subagents])
            .with_seat(seat_info, ancestor_chain, ancestor_crafts, seat_writers);
        if let Some(machine_traits) = self.machine_traits {
            resolver = resolver.with_machine_traits(machine_traits);
        }
        if let Some(read_trait) = self.read_trait {
            resolver = resolver.with_trait_reader(read_trait);
        }
        let mut seat = LoadedDefinitions::default();
        agent::resolve_namespace(resolver, &mut seat);
        if let Some(error) = seat.errors.into_iter().next() {
            return Err(error);
        }
        seat.agent_profiles
            .0
            .remove(&binding.profile)
            .ok_or_else(|| {
                DefinitionErr::new(path, format!("seat '{}' failed to resolve", role.profile))
            })
    }
}

fn flip_compact(path: &Path, value: &str) -> Result<FlipCompact, DefinitionErr> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("off") {
        return Ok(FlipCompact::Off);
    }
    let digits = value.trim_end_matches(['k', 'K', 'm', 'M', '%']);
    if digits.is_empty()
        || value.len() - digits.len() > 1
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(DefinitionErr::new(
            path,
            format!(
                "sets `flip-compact: {value}`; rimz takes a token count such as '120k', a percentage such as '70%', or 'off'"
            ),
        ));
    }
    AutoCompact::parse(value)
        .map(FlipCompact::Threshold)
        .map_err(|error| DefinitionErr::new(path, error))
}

fn signals(
    path: &Path,
    entries: Option<&[SignalFrontmatter]>,
) -> Result<Vec<TeamSignalBinding>, DefinitionErr> {
    let Some(entries) = entries else {
        return Ok(Vec::new());
    };
    if entries.is_empty() {
        return Err(DefinitionErr::new(
            path,
            "sets `signals:` to something other than a non-empty list",
        ));
    }
    let mut bindings = Vec::new();
    for entry in entries {
        let (signal, matches, prompt) = match entry {
            SignalFrontmatter::Selector(signal) => (signal, BTreeMap::new(), None),
            SignalFrontmatter::Binding(binding) => (
                &binding.signal,
                binding.matches.clone().unwrap_or_default(),
                binding.prompt.as_deref(),
            ),
        };
        let valid = signal.split_once('.').is_some_and(|(family, event)| {
            let word = |text: &str| {
                !text.is_empty()
                    && text.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'-')
                    })
            };
            family.starts_with(|c: char| c.is_ascii_lowercase())
                && word(family)
                && (event == "*" || word(event))
        });
        if !valid {
            return Err(DefinitionErr::new(
                path,
                format!(
                    "signal '{signal}': rimz reads one event name or one family, spelled 'ci.failed' or 'ci.*'"
                ),
            ));
        }
        if matches.values().any(|value| value.trim().is_empty()) {
            return Err(DefinitionErr::new(
                path,
                "signal `match:` must be a map of payload fields to non-empty string values",
            ));
        }
        if signal.starts_with("agent.")
            && !["handle", "session"].iter().any(|key| {
                matches
                    .get(*key)
                    .is_some_and(|value| !crate::harness::signal::is_match_wildcard(value))
            })
        {
            return Err(DefinitionErr::new(
                path,
                format!("binds '{signal}' with no handle or session match"),
            ));
        }
        if prompt.is_some_and(|prompt| prompt.trim().is_empty()) {
            return Err(DefinitionErr::new(
                path,
                format!("sets an empty `prompt:` on signal '{signal}'"),
            ));
        }
        bindings.push(TeamSignalBinding {
            signal: signal.clone(),
            matches,
            prompt: prompt.map(|prompt| prompt.trim().to_owned()),
        });
    }
    Ok(bindings)
}
