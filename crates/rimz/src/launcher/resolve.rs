//! Read-only layout resolution and typed launch overrides.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use crate::agents::LaunchPreset;
use crate::config::{
    MachineConfig,
    effective::{LaunchAgents, ProfileScope},
};
use crate::harness::budget::BudgetSpec;
use crate::harness::plan::{
    EmbeddedAdmission, LaunchFinalizeOptions, LaunchFinalizeWarning, PermissionModeChoice,
    ResolvedLaunch,
};
use crate::harness::spec::Cell;
use crate::harness::throttle::AccountAmendment;
use crate::ids::LaneName;
use crate::store::snapshot::SidebarSnapshot;
use anyhow::{Context, Result, bail};

use super::LaunchOverrides;
use super::start_gate;

#[derive(Debug)]
pub struct FinalizedLaunch {
    pub resolved: ResolvedLaunch,
    pub preset: LaunchPreset,
    pub warnings: Vec<LaunchFinalizeWarning>,
    pub inferred_lane: Option<LaneName>,
    pub qualified_spec: Option<String>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared launch inputs keep typed overrides and optional room context explicit"
)]
pub fn resolve_finalized_layout(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrides,
    budget: Option<BudgetSpec>,
    max_turns: Option<u32>,
    lane: Option<&LaneName>,
    enforce_name_cardinality: bool,
    room: Option<(&crate::RuntimePaths, &crate::StatePaths)>,
    embedded: EmbeddedAdmission<'_>,
) -> Result<FinalizedLaunch> {
    resolve_finalized_layout_with_amendments(
        snapshot,
        machine_config,
        effective,
        scope,
        spec,
        prompt,
        overrides,
        budget,
        max_turns,
        lane,
        enforce_name_cardinality,
        room,
        None,
        embedded,
        false,
        &[],
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared launch inputs match `resolve_finalized_layout` without availability routing"
)]
pub(super) fn forecast_layout(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrides,
    lane: Option<&LaneName>,
    enforce_name_cardinality: bool,
    embedded: EmbeddedAdmission<'_>,
    team_only: bool,
) -> Result<(ResolvedLaunch, Option<String>)> {
    let selection = selection_of(machine_config, overrides);
    let (resolved, _, qualified_spec) = qualify_and_resolve(
        snapshot,
        machine_config,
        effective,
        scope,
        spec,
        lane,
        &selection,
        embedded,
        team_only,
    )?;
    let spec = qualified_spec.as_deref().or(spec);
    validate_resolved_launch_inputs(
        spec,
        prompt,
        overrides,
        effective,
        scope,
        &machine_config.agents.commands,
        &resolved,
        enforce_name_cardinality,
    )?;
    Ok((resolved, qualified_spec))
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared launch inputs keep typed overrides, room context, and start-gate amendments explicit"
)]
pub(super) fn resolve_finalized_layout_with_amendments(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrides,
    budget: Option<BudgetSpec>,
    max_turns: Option<u32>,
    lane: Option<&LaneName>,
    enforce_name_cardinality: bool,
    room: Option<(&crate::RuntimePaths, &crate::StatePaths)>,
    project_root: Option<&Path>,
    embedded: EmbeddedAdmission<'_>,
    team_only: bool,
    amendments: &[AccountAmendment],
) -> Result<FinalizedLaunch> {
    if amendments.is_empty() {
        let selection = routed_selection(machine_config, overrides, room);
        return resolve_routed(
            snapshot,
            machine_config,
            effective,
            scope,
            spec,
            prompt,
            overrides,
            budget,
            max_turns,
            lane,
            enforce_name_cardinality,
            &selection,
            embedded,
            team_only,
            &[],
        );
    }
    let unrouted_selection = selection_of(machine_config, overrides);
    let (mut first_pick, inferred_lane, qualified_spec) = qualify_and_resolve(
        snapshot,
        machine_config,
        effective,
        scope,
        spec,
        lane,
        &unrouted_selection,
        embedded,
        team_only,
    )?;
    let effective_spec = qualified_spec.as_deref().or(spec);
    let preset = validate_resolved_launch_inputs(
        effective_spec,
        prompt,
        overrides,
        effective,
        scope,
        &machine_config.agents.commands,
        &first_pick,
        enforce_name_cardinality,
    )?;
    let matched: Vec<Option<&AccountAmendment>> =
        if let (Some((_, state)), Some(project_root)) = (room, project_root) {
            let seats = start_gate::forecast_layout_seats(
                &first_pick.layout,
                state,
                project_root,
                machine_config,
                overrides.login.as_ref(),
            )?;
            seats
                .iter()
                .map(|seat| {
                    amendments.iter().find(|amendment| {
                        amendment.kind == seat.kind && amendment.asked == seat.account
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
    if matched.iter().all(Option::is_none) {
        let selection = routed_selection(machine_config, overrides, room);
        return resolve_routed(
            snapshot,
            machine_config,
            effective,
            scope,
            spec,
            prompt,
            overrides,
            budget,
            max_turns,
            lane,
            enforce_name_cardinality,
            &selection,
            embedded,
            team_only,
            &[],
        );
    }
    if matched.iter().any(Option::is_none) && overrides.login.is_none() && room.is_some() {
        let selection = routed_selection(machine_config, overrides, room);
        let (routed, _, _) = qualify_and_resolve(
            snapshot,
            machine_config,
            effective,
            scope,
            spec,
            lane,
            &selection,
            embedded,
            team_only,
        )?;
        let mut agent_index = 0usize;
        for (first_row, routed_row) in first_pick
            .layout
            .columns
            .iter_mut()
            .flat_map(|column| &mut column.rows)
            .zip(
                routed
                    .layout
                    .columns
                    .into_iter()
                    .flat_map(|column| column.rows),
            )
        {
            if matches!(first_row, Cell::Agent(_)) {
                if matched.get(agent_index).copied().flatten().is_none() {
                    *first_row = routed_row;
                }
                agent_index += 1;
            }
        }
    }
    finalize_resolved_layout(
        first_pick,
        preset,
        inferred_lane,
        qualified_spec,
        machine_config,
        effective,
        scope,
        overrides,
        budget,
        max_turns,
        &matched,
    )
}

fn routed_selection(
    machine_config: &MachineConfig,
    overrides: &LaunchOverrides,
    room: Option<(&crate::RuntimePaths, &crate::StatePaths)>,
) -> crate::config::Selection {
    let mut selection = selection_of(machine_config, overrides);
    if let Some((runtime, state)) = room.filter(|_| overrides.login.is_none()) {
        let availability = crate::harness::plan::LaunchAvailability::read(
            runtime,
            state,
            machine_config,
            jiff::Timestamp::now(),
        );
        selection =
            selection.availability(move |kind, model| availability.unavailable(kind, model));
    }
    selection
}

/// The launch's `--harness`, `--model` and `--tier` over the machine's tier table.
fn selection_of(
    machine_config: &MachineConfig,
    overrides: &LaunchOverrides,
) -> crate::config::Selection {
    crate::config::Selection::new(&machine_config.tiers)
        .harness(overrides.harness)
        .model(overrides.preset.model.as_deref())
        .tier(overrides.tier)
}

/// Every agent kind a launch of `spec` can run on, each once, in layout order: the kinds its
/// first pick names, then each kind a tier route falls back to while every kind found so far
/// reads unavailable. A caller that must read one kind before any launch (a loop task's window
/// provider) refuses more than one.
#[expect(
    clippy::too_many_arguments,
    reason = "the same launch inputs `resolve_finalized_layout` takes, without a room"
)]
pub fn routable_kinds(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrides,
    budget: Option<BudgetSpec>,
    max_turns: Option<u32>,
    lane: Option<&LaneName>,
    enforce_name_cardinality: bool,
) -> Result<Vec<String>> {
    let mut kinds = Vec::<String>::new();
    loop {
        let seen = kinds.clone();
        let selection = selection_of(machine_config, overrides).availability(move |kind, _| {
            seen.iter()
                .any(|seen| seen == kind)
                .then_some(crate::agents::TierSkipReason::LoggedOut)
        });
        let finalized = resolve_routed(
            snapshot,
            machine_config,
            effective,
            scope,
            spec,
            prompt,
            overrides,
            budget,
            max_turns,
            lane,
            enforce_name_cardinality,
            &selection,
            EmbeddedAdmission::None,
            false,
            &[],
        )?;
        let found = kinds.len();
        for kind in finalized.resolved.layout.agent_kinds() {
            if !kinds.iter().any(|seen| seen == kind) {
                kinds.push(kind.to_owned());
            }
        }
        if kinds.len() == found {
            return Ok(kinds);
        }
    }
}

pub(super) fn lane_team_context<'a>(
    snapshot: Option<&'a SidebarSnapshot>,
    lane: Option<&'a LaneName>,
) -> Option<(&'a LaneName, &'a str, &'a [crate::agents::AgentState])> {
    let (snapshot, channel) = snapshot.zip(lane)?;
    let team = crate::address::channel_team(&snapshot.agents, channel)?;
    Some((channel, team, &snapshot.agents))
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared launch inputs keep channel qualification and routing selection explicit"
)]
fn qualify_and_resolve(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    lane: Option<&LaneName>,
    selection: &crate::config::Selection,
    embedded: EmbeddedAdmission<'_>,
    team_only: bool,
) -> Result<(ResolvedLaunch, Option<LaneName>, Option<String>)> {
    if team_only {
        let resolved = crate::harness::plan::resolve_team_launch(
            effective,
            &machine_config.agents.commands,
            spec,
            selection,
            embedded,
        )?;
        return Ok((resolved, None, None));
    }
    // A bare role in a team's lane names that team's role, not a global profile.
    let mut qualified_spec = None;
    let mut inferred_lane = None;
    let mut resolve_embedded = embedded;
    if let (Some(spec), Some(lane_ctx)) = (spec, lane_team_context(snapshot, lane)) {
        let (qualified, inferred, next_embedded) = crate::harness::plan::qualify_spec_in_lane(
            spec,
            lane_ctx,
            effective,
            scope,
            &machine_config.agents.commands,
            embedded,
        )?;
        if let Cow::Owned(qualified) = qualified {
            qualified_spec = Some(qualified);
            inferred_lane = inferred;
            resolve_embedded = next_embedded;
        }
    }
    let spec = qualified_spec.as_deref().or(spec);
    let resolved = crate::harness::plan::resolve_launch(
        effective,
        scope,
        &machine_config.agents.commands,
        spec,
        selection,
        resolve_embedded,
    )?;
    Ok((resolved, inferred_lane, qualified_spec))
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared launch inputs keep typed overrides and the routing's availability explicit"
)]
fn resolve_routed(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrides,
    budget: Option<BudgetSpec>,
    max_turns: Option<u32>,
    lane: Option<&LaneName>,
    enforce_name_cardinality: bool,
    selection: &crate::config::Selection,
    embedded: EmbeddedAdmission<'_>,
    team_only: bool,
    matched_amendments: &[Option<&AccountAmendment>],
) -> Result<FinalizedLaunch> {
    let (resolved, inferred_lane, qualified_spec) = qualify_and_resolve(
        snapshot,
        machine_config,
        effective,
        scope,
        spec,
        lane,
        selection,
        embedded,
        team_only,
    )?;
    let spec = qualified_spec.as_deref().or(spec);
    let preset = validate_resolved_launch_inputs(
        spec,
        prompt,
        overrides,
        effective,
        scope,
        &machine_config.agents.commands,
        &resolved,
        enforce_name_cardinality,
    )?;
    finalize_resolved_layout(
        resolved,
        preset,
        inferred_lane,
        qualified_spec,
        machine_config,
        effective,
        scope,
        overrides,
        budget,
        max_turns,
        matched_amendments,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "finalization applies overrides and matched start-gate amendments once per layout"
)]
fn finalize_resolved_layout(
    mut resolved: ResolvedLaunch,
    preset: LaunchPreset,
    inferred_lane: Option<LaneName>,
    qualified_spec: Option<String>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    overrides: &LaunchOverrides,
    budget: Option<BudgetSpec>,
    max_turns: Option<u32>,
    matched_amendments: &[Option<&AccountAmendment>],
) -> Result<FinalizedLaunch> {
    let warnings = crate::harness::plan::finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: Some(crate::harness::plan::LaunchCompactPolicy::new(
                effective,
                &machine_config.harness,
                scope,
                resolved.team_name.as_deref(),
            )),
            harness: overrides.harness,
            permission_mode: overrides.mode.map(PermissionModeChoice::Explicit),
            isolation: overrides.isolation,
            preset: &preset,
            passthrough: &overrides.passthrough,
            budget,
            max_turns,
            machine_config: Some(machine_config),
        },
    )?;
    let mut agent_index = 0usize;
    for cell in resolved
        .layout
        .columns
        .iter_mut()
        .flat_map(|column| &mut column.rows)
    {
        let Cell::Agent(cell) = cell else {
            continue;
        };
        if let Some(login) = &overrides.login {
            cell.launch.login = Some(login.clone());
        }
        if let Some(amendment) = matched_amendments.get(agent_index).copied().flatten() {
            start_gate::apply_amendment(cell, amendment);
        }
        agent_index += 1;
    }
    Ok(FinalizedLaunch {
        resolved,
        preset,
        warnings,
        inferred_lane,
        qualified_spec,
    })
}

/// Resolve the typed override preset. Prompt files are
/// resolved to absolute paths and required to exist here, at the entry point,
/// rather than downstream in the agent.
pub fn launch_override_preset(overrides: &LaunchOverrides) -> Result<LaunchPreset> {
    let mut preset = overrides.preset.clone();
    preset.system_prompt_file =
        resolve_launch_prompt_file(preset.system_prompt_file.as_deref(), "--system-prompt-file")?;
    preset.append_system_prompt_files =
        resolve_launch_prompt_files(&preset.append_system_prompt_files)?;
    Ok(preset)
}

pub fn resolve_launch_prompt_file(path: Option<&Path>, flag: &str) -> Result<Option<PathBuf>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let mapped = crate::sandbox::map_caller_path(path);
    let host = if mapped.is_absolute() {
        mapped
    } else {
        crate::utils::env::current_dir()
            .context("reading the caller cwd")?
            .join(mapped)
    };
    let resolved = host
        .canonicalize()
        .with_context(|| format!("reading {flag} `{}`", path.display()))?;
    if !resolved.is_file() {
        bail!("{flag} `{}` is not a regular file", path.display());
    }
    Ok(Some(resolved))
}

pub fn resolve_launch_prompt_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    paths
        .iter()
        .map(|path| {
            resolve_launch_prompt_file(Some(path), "--append-system-prompt-file")
                .map(|path| path.expect("a supplied path resolves to one path"))
        })
        .collect()
}

/// Apply layout launch validation in its user-visible precedence order.
#[expect(
    clippy::too_many_arguments,
    reason = "validation keeps the selected profile scope beside its effective configuration"
)]
fn validate_resolved_launch_inputs(
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrides,
    effective: &crate::config::effective::LaunchAgents,
    scope: ProfileScope,
    commands: &crate::config::CommandsConfig,
    resolved: &ResolvedLaunch,
    enforce_name_cardinality: bool,
) -> Result<crate::agents::LaunchPreset> {
    crate::harness::plan::reject_prompt_that_looks_like_spec(
        spec,
        prompt,
        effective.profiles_for(scope),
        commands,
        &resolved.teams,
    )?;
    if enforce_name_cardinality && resolved.layout.agent_kinds().count() != 1 {
        bail!("--name requires a layout with exactly one agent cell");
    }
    if overrides.login.is_some() {
        let kinds = resolved
            .layout
            .agent_kinds()
            .collect::<std::collections::BTreeSet<_>>();
        if kinds.len() > 1 {
            return Err(multi_provider_account_error(kinds));
        }
    }
    launch_override_preset(overrides)
}

pub(super) fn multi_provider_account_error<'a>(
    kinds: impl IntoIterator<Item = &'a str>,
) -> anyhow::Error {
    anyhow::anyhow!(
        concat!(
            "--account names one provider's account, but this layout launches {}; ",
            "launch each provider's cells separately, or switch the room with ",
            "`rimz accounts use`"
        ),
        kinds.into_iter().collect::<Vec<_>>().join(", ")
    )
}

use crate::harness::run::SupervisedRunRequest;
use crate::ids::AgentKind;
use crate::store::writer::LaunchLogin;

/// Whether the adapter's system text channel delivers the launch text to `cell`. An agent-file
/// channel carries it only for a launch whose prompt sources plan the file; a resumed
/// conversation keeps what its first launch wrote.
pub(super) fn launch_text_delivered(
    adapter: &crate::agents::AgentDefinition,
    cell: &crate::harness::spec::AgentCell,
) -> bool {
    match adapter.append_system_text_channel() {
        None => false,
        Some(crate::agents::capabilities::SystemTextChannel::AgentFile) => {
            !crate::harness::prompt_compose::SystemPromptSources::from_cell(cell).is_empty()
        }
        Some(_) => true,
    }
}

pub fn supervised_prompt<'a>(
    request: &'a SupervisedRunRequest,
    adapter: &crate::agents::AgentDefinition,
    cell: &crate::harness::spec::AgentCell,
) -> Cow<'a, str> {
    if request.subagent && !launch_text_delivered(adapter, cell) {
        Cow::Owned(format!(
            "{}\n\n{}",
            request.prompt,
            crate::harness::launch_reminders::subagent_reminder()
        ))
    } else {
        Cow::Borrowed(&request.prompt)
    }
}

/// A call's launch prompt `prompt` for leader `cell`: with no channel for the launch text, it
/// carries the call's reminder section (its Answer), which would otherwise reach no one. A retry's
/// prompt, built on the first attempt's, already carries it, so it carries it once.
pub(super) fn call_prompt(
    prompt: String,
    call: &crate::harness::call::CallSpec,
    adapter: &crate::agents::AgentDefinition,
    cell: &crate::harness::spec::AgentCell,
) -> String {
    let Some(section) = call.reminder() else {
        return prompt;
    };
    let reminder = crate::harness::launch_reminders::section_reminder(&section);
    if launch_text_delivered(adapter, cell) || prompt.contains(&reminder) {
        return prompt;
    }
    format!("{prompt}\n\n{reminder}")
}

pub fn check_supervised_subagent_allowed(
    request: &SupervisedRunRequest,
    caller: Option<&crate::agents::AgentState>,
    profiles: &crate::config::ProfilesConfig,
    subagent_profiles: &crate::config::ProfilesConfig,
) -> Result<()> {
    if !request.subagent {
        return Ok(());
    }
    let Some(caller) = caller else {
        return Ok(());
    };
    crate::harness::subagent_policy::check_allowed(
        caller,
        profiles,
        subagent_profiles,
        &request.spec,
    )?;
    Ok(())
}

/// The account a supervised launch of `kind` runs under: the request's pin,
/// else a subagent's same-kind parent's account, else the room default.
pub fn launch_login(
    request: &SupervisedRunRequest,
    caller: Option<&crate::agents::AgentState>,
    kind: &AgentKind,
) -> LaunchLogin {
    if request.login != LaunchLogin::RoomDefault {
        return request.login.clone();
    }
    match caller.filter(|caller| request.subagent && &caller.kind == kind) {
        Some(caller) => LaunchLogin::Pinned(caller.login.clone().unwrap_or_default()),
        None => LaunchLogin::RoomDefault,
    }
}
