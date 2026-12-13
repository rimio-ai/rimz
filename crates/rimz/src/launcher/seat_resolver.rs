use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use crate::agents::account::AccountsCache;
use crate::agents::{AgentState, LaunchPreset, PermissionMode, ProviderLogin, TierSkipReason};
use crate::config::effective::{LaunchAgents, ProfileScope};
use crate::config::{AccountsConfig, Isolation, MachineConfig};
use crate::harness::budget::BudgetSpec;
use crate::harness::call::CallSpec;
use crate::harness::plan::{
    CachedAccountStatus, ClampSource, EmbeddedAdmission, LaunchAvailability, LaunchCompactPolicy,
    LaunchFinalizeOptions, LaunchFinalizeWarning, PermissionClamp, PermissionClampSource,
    PermissionModeChoice,
};
use crate::harness::seat::{LaunchKnobs, SeatRequest};
use crate::harness::spec::{AgentCell, Cell, LayoutSpec};
use crate::ids::{AgentKind, LaneName, LoginKey, LoginName};

pub(super) struct ResolveFacts {
    room_accounts:
        std::result::Result<crate::agents::RoomAccounts, Arc<crate::agents::RoomLoginErr>>,
    accounts_cache: std::result::Result<AccountsCache, AccountUnknownReason>,
    availability: Arc<LaunchAvailability>,
}

impl ResolveFacts {
    pub(super) fn read(
        runtime: &crate::RuntimePaths,
        state: &crate::StatePaths,
        project_root: &Path,
        machine: &MachineConfig,
        now: jiff::Timestamp,
    ) -> Self {
        let room_accounts =
            crate::agents::room_accounts(&state.workspace_record, Some(project_root), machine)
                .map_err(Arc::new);
        let accounts_cache = read_accounts_cache(&runtime.shared_accounts_path());
        let empty = AccountsCache::default();
        let accounts = accounts_cache.as_ref().unwrap_or(&empty);
        let (catalog, _) = crate::agents::LoginCatalog::room_view(&machine.accounts);
        let extra_keys: Vec<LoginKey> = catalog
            .all()
            .map(ProviderLogin::key)
            .chain(
                crate::agents::known_kinds()
                    .map(|kind| LoginKey::default_for(AgentKind::new_unchecked(kind))),
            )
            .collect();
        let availability = Arc::new(LaunchAvailability::read_with_room(
            runtime,
            state,
            machine,
            now,
            room_accounts.as_ref().ok(),
            accounts,
            extra_keys,
        ));
        Self {
            room_accounts,
            accounts_cache,
            availability,
        }
    }

    fn resolve_account(
        &self,
        kind: &AgentKind,
        request_account: Option<&LoginName>,
        subagent_caller: Option<&AgentState>,
        accounts: &AccountsConfig,
    ) -> Result<ProviderLogin> {
        if let Some(name) = request_account {
            return Ok(crate::agents::session_login(kind, Some(name), accounts)?);
        }
        if let Some(caller) = subagent_caller.filter(|caller| &caller.kind == kind) {
            let name = caller.login.clone().unwrap_or_default();
            return Ok(crate::agents::session_login(kind, Some(&name), accounts)?);
        }
        match &self.room_accounts {
            Ok(room) => Ok(room.login(kind, accounts)?),
            Err(err) => Err(anyhow::Error::new(Arc::clone(err))),
        }
    }

    fn unknown_reason(&self, kind: &AgentKind, login: &LoginName) -> AccountUnknownReason {
        match &self.accounts_cache {
            Err(reason) => reason.clone(),
            Ok(cache) => match cache
                .logins
                .get(&LoginKey::new(kind.clone(), login.clone()))
            {
                None => AccountUnknownReason::NoRecord,
                Some(record) if !record.ok => {
                    if record.known_login().is_some() {
                        AccountUnknownReason::StaleProbe
                    } else {
                        AccountUnknownReason::FailedProbe
                    }
                }
                Some(record) if record.login_is_ambiguous() => AccountUnknownReason::AmbiguousLogin,
                Some(_) => AccountUnknownReason::NoRecord,
            },
        }
    }

    fn readiness(
        &self,
        kind: &AgentKind,
        login: &ProviderLogin,
        model: Option<&str>,
    ) -> SeatReadiness {
        let check = self.availability.check_account(kind, login.name(), model);
        let status = match check.status {
            CachedAccountStatus::Ready => SeatReadinessStatus::Yes,
            CachedAccountStatus::Unavailable(reason) => SeatReadinessStatus::No(reason),
            CachedAccountStatus::Unknown => {
                SeatReadinessStatus::Unknown(self.unknown_reason(kind, login.name()))
            }
        };
        SeatReadiness {
            status,
            checked_at: check.checked_at,
        }
    }
}

fn read_accounts_cache(path: &Path) -> std::result::Result<AccountsCache, AccountUnknownReason> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(AccountUnknownReason::CacheMissing);
        }
        Err(err) => {
            return Err(AccountUnknownReason::CacheUnreadable(format!(
                "{}: {err}",
                path.display()
            )));
        }
    };
    serde_json::from_slice(&bytes)
        .map_err(|err| AccountUnknownReason::CacheCorrupt(format!("{}: {err}", path.display())))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AccountUnknownReason {
    NoRecord,
    AmbiguousLogin,
    StaleProbe,
    FailedProbe,
    CacheMissing,
    CacheUnreadable(String),
    CacheCorrupt(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SeatReadinessStatus {
    Yes,
    No(TierSkipReason),
    Unknown(AccountUnknownReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeatReadiness {
    pub(super) status: SeatReadinessStatus,
    pub(super) checked_at: Option<jiff::Timestamp>,
}

#[derive(Debug)]
pub(super) struct ResolveSeatError {
    pub(super) source: anyhow::Error,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
}

impl ResolveSeatError {
    pub(super) fn plain(source: anyhow::Error) -> Self {
        Self {
            source,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ResolvedSeat {
    pub(super) cell: AgentCell,
    pub(super) login: ProviderLogin,
    pub(super) isolation: Isolation,
    pub(super) readiness: SeatReadiness,
    pub(super) team_name: Option<String>,
    pub(super) inferred_lane: Option<LaneName>,
    pub(super) isolation_clamp: Option<ClampSource>,
    pub(super) permission_clamp: Option<PermissionClamp>,
    pub(super) yolo_sandbox: bool,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
}

pub(super) struct SupervisedSeatContext<'a> {
    pub(super) prompt: &'a str,
    pub(super) subagent: bool,
    pub(super) subagent_profile: bool,
    pub(super) background: bool,
    pub(super) team_seat_alone: bool,
    pub(super) call: Option<&'a CallSpec>,
    pub(super) knobs: &'a LaunchKnobs,
    pub(super) caller: Option<&'a AgentState>,
    pub(super) lane: Option<(&'a LaneName, &'a str, &'a [AgentState])>,
    pub(super) parent_isolation: Option<Isolation>,
    pub(super) machine: &'a MachineConfig,
    pub(super) effective: &'a LaunchAgents,
    pub(super) embedded: EmbeddedAdmission<'a>,
}

pub(super) struct LayoutSeatContext<'a> {
    pub(super) layout: &'a LayoutSpec,
    pub(super) slot_index: usize,
    pub(super) cohort_cells: &'a [(Option<String>, Option<String>)],
    pub(super) team_name: Option<&'a str>,
    pub(super) scope: ProfileScope,
    pub(super) preset: &'a LaunchPreset,
    pub(super) passthrough: &'a [String],
    pub(super) budget: Option<BudgetSpec>,
    pub(super) machine: &'a MachineConfig,
    pub(super) effective: &'a LaunchAgents,
}

pub(super) enum SeatContext<'a> {
    Supervised(SupervisedSeatContext<'a>),
    Layout(LayoutSeatContext<'a>),
}

pub(super) fn resolve_seat(
    request: &SeatRequest,
    context: SeatContext<'_>,
    facts: &ResolveFacts,
) -> std::result::Result<ResolvedSeat, ResolveSeatError> {
    match context {
        SeatContext::Supervised(ctx) => resolve_supervised_seat(request, ctx, facts),
        SeatContext::Layout(ctx) => resolve_layout_seat(request, ctx, facts),
    }
}

fn resolve_supervised_seat(
    request: &SeatRequest,
    ctx: SupervisedSeatContext<'_>,
    facts: &ResolveFacts,
) -> std::result::Result<ResolvedSeat, ResolveSeatError> {
    if ctx.subagent
        && let Some(caller) = ctx.caller
    {
        crate::harness::subagent_policy::check_allowed(
            caller,
            &ctx.effective.profiles,
            &ctx.effective.subagent_profiles,
            request.profile.as_deref().unwrap_or_default(),
        )
        .map_err(|source| ResolveSeatError::plain(source.into()))?;
    }
    let seat = request.to_seat_inputs_with_knobs(Some(ctx.knobs));
    let raw_spec = seat.spec.as_deref().unwrap_or_default();
    let scope = if ctx.subagent || ctx.subagent_profile {
        ProfileScope::Subagents
    } else {
        ProfileScope::Agents
    };
    let commands = &ctx.machine.agents.commands;
    if ctx.subagent_profile {
        crate::harness::plan::check_subagent_profile_spec(
            ctx.effective,
            commands,
            Some(raw_spec),
            ctx.embedded,
        )
        .map_err(ResolveSeatError::plain)?;
    }
    let mut spec = Cow::Owned(raw_spec.to_owned());
    let mut inferred_lane = None;
    let mut resolve_embedded = ctx.embedded;
    if let Some(lane_ctx) = ctx.lane.filter(|_| !ctx.subagent_profile) {
        let (qualified, inferred, next_embedded) = crate::harness::plan::qualify_spec_in_lane(
            raw_spec,
            lane_ctx,
            ctx.effective,
            scope,
            commands,
            ctx.embedded,
        )
        .map_err(ResolveSeatError::plain)?;
        if let Cow::Owned(qualified) = qualified {
            spec = Cow::Owned(qualified);
            inferred_lane = inferred;
            resolve_embedded = next_embedded;
        }
    }
    let parent_engine = ctx.caller.filter(|_| ctx.subagent).map(|parent| {
        let kind = parent.kind.as_str();
        match crate::agents::find_definition(kind) {
            Some(adapter) => match adapter.inherit_model(parent) {
                Ok(model) => crate::config::engine::ParentEngine::Resolved {
                    kind: kind.to_owned(),
                    model,
                },
                Err(reason) => crate::config::engine::ParentEngine::Unsupported {
                    kind: kind.to_owned(),
                    reason,
                },
            },
            None => crate::config::engine::ParentEngine::Unsupported {
                kind: kind.to_owned(),
                reason: format!(
                    "`model: inherit` is not supported for {kind} parents; pass `model` at launch"
                ),
            },
        }
    });
    let mut selection = crate::config::Selection::new(&ctx.machine.tiers)
        .harness(seat.overrides.harness)
        .model(seat.overrides.preset.model.as_deref())
        .tier(seat.overrides.tier)
        .parent(parent_engine);
    if request.account.is_none() {
        let availability = Arc::clone(&facts.availability);
        let subagent_parent = ctx.caller.filter(|_| ctx.subagent).map(|caller| {
            (
                caller.kind.clone(),
                caller.login.clone().unwrap_or_default(),
            )
        });
        selection = selection.availability(move |kind, model| {
            let login = subagent_parent
                .as_ref()
                .filter(|(parent_kind, _)| parent_kind.as_str() == kind)
                .map(|(_, login)| login);
            availability.unavailable_for(kind, login, model)
        });
    }
    let resolved = crate::harness::plan::resolve_launch(
        ctx.effective,
        scope,
        commands,
        Some(&spec),
        &selection,
        resolve_embedded,
    )
    .map_err(|source| ResolveSeatError::plain(source.into()))?;
    crate::harness::plan::reject_prompt_that_looks_like_spec(
        Some(&spec),
        Some(ctx.prompt),
        ctx.effective.profiles_for(scope),
        commands,
        &resolved.teams,
    )
    .map_err(ResolveSeatError::plain)?;
    let total_cells: usize = resolved
        .layout
        .columns
        .iter()
        .map(|column| column.rows.len())
        .sum();
    let agents = resolved.layout.agent_cells().count();
    let one_agent = ctx
        .call
        .is_some_and(|call| ctx.background || call.schema.is_some());
    if one_agent && crate::harness::plan::names_team(&spec, resolved.team_name.as_deref()) {
        return Err(ResolveSeatError::plain(
            crate::harness::call::SeatRefusal::Team {
                spec: spec.into_owned(),
            }
            .into(),
        ));
    }
    if ctx.call.is_some() && ctx.background {
        use crate::harness::call::SeatRefusal;
        let owned = spec.clone().into_owned();
        if total_cells > 1 {
            return Err(ResolveSeatError::plain(
                SeatRefusal::Layout { spec: owned }.into(),
            ));
        }
        if agents == 0 {
            return Err(ResolveSeatError::plain(
                SeatRefusal::NoAgent { spec: owned }.into(),
            ));
        }
        if !ctx.team_seat_alone
            && let Some(team) = resolved.team_name.clone()
        {
            return Err(ResolveSeatError::plain(
                SeatRefusal::TeamSeat { spec: owned, team }.into(),
            ));
        }
    }
    if agents != 1 {
        return Err(ResolveSeatError::plain(anyhow::anyhow!(
            "--print requires a layout with exactly one agent cell"
        )));
    }
    let mut rows = resolved
        .layout
        .columns
        .into_iter()
        .flat_map(|column| column.rows);
    let (Some(Cell::Agent(mut cell)), None) = (rows.next(), rows.next()) else {
        return Err(ResolveSeatError::plain(anyhow::anyhow!(
            "--print requires a single-cell agent layout"
        )));
    };
    let profiles = ctx.effective.profiles_for(scope);
    let (cell_spec, _) = crate::harness::spec::split_inline_role(spec.trim(), profiles, commands);
    let mode_cell = crate::harness::spec::fast_suffix_base(cell_spec).unwrap_or(cell_spec);
    let source = if cell.launch.mode.is_none() {
        PermissionClampSource::AutoDefault
    } else if !profiles.0.contains_key(cell_spec)
        && !profiles.0.contains_key(mode_cell)
        && crate::harness::spec::virtual_agent_parts(mode_cell).is_some()
    {
        PermissionClampSource::ModeCell
    } else {
        PermissionClampSource::ProfileDefault
    };
    let (permission_mode, permission_clamp) = crate::harness::plan::cap_child_permission(
        &cell.kind,
        ctx.caller.filter(|_| ctx.subagent),
        seat.overrides.mode,
        cell.launch.mode,
        source,
    )
    .map_err(|source| ResolveSeatError::plain(source.into()))?;
    let inherited_isolation = seat.overrides.isolation.or_else(|| {
        ctx.caller
            .filter(|_| ctx.subagent)
            .and_then(|caller| caller.isolation)
    });
    let cohort_cells = [(cell.launch.team.clone(), cell.launch.profile.clone())];
    let mut warnings = Vec::new();
    if let Err(err) = crate::harness::plan::finalize_launch_cell(
        &mut cell,
        LaunchFinalizeOptions {
            smart_compact: Some(LaunchCompactPolicy::new(
                ctx.effective,
                &ctx.machine.harness,
                scope,
                resolved.team_name.as_deref(),
            )),
            harness: seat.overrides.harness,
            permission_mode: Some(permission_mode),
            isolation: inherited_isolation,
            preset: &seat.overrides.preset,
            passthrough: &seat.overrides.passthrough,
            budget: seat.budget,
            max_turns: seat.max_turns,
            machine_config: Some(ctx.machine),
        },
        &cohort_cells,
        &mut warnings,
    ) {
        warnings.extend_from_slice(err.warnings());
        return Err(ResolveSeatError {
            source: err.into(),
            warnings,
        });
    }
    if ctx.subagent_profile {
        cell.launch.profile_scope = Some(scope);
    }
    let mut isolation_clamp = None;
    if ctx.subagent {
        let capped = crate::harness::plan::cap_child_isolation(
            ctx.parent_isolation,
            cell.launch.isolation,
            cell.isolation_default,
            ctx.machine.agents.isolation,
        )
        .map_err(|source| ResolveSeatError {
            source: source.into(),
            warnings: warnings.clone(),
        })?;
        cell.launch.isolation = capped.isolation;
        isolation_clamp = capped.clamped;
    }
    let isolation = Isolation::resolve(
        cell.launch.isolation,
        cell.isolation_default,
        ctx.machine.agents.isolation,
    );
    let yolo_sandbox = ctx.subagent
        && cell.launch.mode.is_some_and(|mode| {
            crate::agents::definition::LaunchPermissionArgs::of_kind(&cell.kind)
                .transport_mode(mode)
                == PermissionMode::Yolo
        })
        && isolation.is_scoped();
    let login = facts
        .resolve_account(
            &cell.kind,
            request.account.as_ref(),
            ctx.caller.filter(|_| ctx.subagent),
            &ctx.machine.accounts,
        )
        .map_err(|source| ResolveSeatError {
            source,
            warnings: warnings.clone(),
        })?;
    let readiness = facts.readiness(&cell.kind, &login, cell.launch.model.as_deref());
    Ok(ResolvedSeat {
        cell,
        login,
        isolation,
        readiness,
        team_name: resolved.team_name,
        inferred_lane,
        isolation_clamp,
        permission_clamp,
        yolo_sandbox,
        warnings,
    })
}

fn resolve_layout_seat(
    request: &SeatRequest,
    ctx: LayoutSeatContext<'_>,
    facts: &ResolveFacts,
) -> std::result::Result<ResolvedSeat, ResolveSeatError> {
    let mut cell = ctx
        .layout
        .agent_cells()
        .nth(ctx.slot_index)
        .cloned()
        .ok_or_else(|| {
            ResolveSeatError::plain(anyhow::anyhow!(
                "layout slot {} out of bounds",
                ctx.slot_index
            ))
        })?;
    let mut warnings = Vec::new();
    if let Err(err) = crate::harness::plan::finalize_launch_cell(
        &mut cell,
        LaunchFinalizeOptions {
            smart_compact: Some(LaunchCompactPolicy::new(
                ctx.effective,
                &ctx.machine.harness,
                ctx.scope,
                ctx.team_name,
            )),
            harness: request.harness,
            permission_mode: request.mode.map(PermissionModeChoice::Explicit),
            isolation: request.isolation,
            preset: ctx.preset,
            passthrough: ctx.passthrough,
            budget: ctx.budget,
            max_turns: request.max_turns,
            machine_config: Some(ctx.machine),
        },
        ctx.cohort_cells,
        &mut warnings,
    ) {
        warnings.extend_from_slice(err.warnings());
        return Err(ResolveSeatError {
            source: err.into(),
            warnings,
        });
    }
    if let Some(account) = &request.account {
        cell.launch.login = Some(account.clone());
    }
    if ctx.scope == ProfileScope::Subagents {
        cell.launch.profile_scope = Some(ProfileScope::Subagents);
    }
    let isolation = Isolation::resolve(
        cell.launch.isolation,
        cell.isolation_default,
        ctx.machine.agents.isolation,
    );
    let login = facts
        .resolve_account(
            &cell.kind,
            request.account.as_ref(),
            None,
            &ctx.machine.accounts,
        )
        .map_err(|source| ResolveSeatError {
            source,
            warnings: warnings.clone(),
        })?;
    let readiness = facts.readiness(&cell.kind, &login, cell.launch.model.as_deref());
    Ok(ResolvedSeat {
        cell,
        login,
        isolation,
        readiness,
        team_name: ctx.team_name.map(str::to_owned),
        inferred_lane: None,
        isolation_clamp: None,
        permission_clamp: None,
        yolo_sandbox: false,
        warnings,
    })
}

pub(super) struct LayoutPassRequest<'a> {
    pub(super) seat: &'a SeatRequest,
    pub(super) knobs: &'a LaunchKnobs,
    pub(super) scope: ProfileScope,
    pub(super) prompt: Option<&'a str>,
    pub(super) budget: Option<BudgetSpec>,
    pub(super) lane: Option<&'a LaneName>,
    pub(super) enforce_name_cardinality: bool,
    pub(super) embedded: EmbeddedAdmission<'a>,
    pub(super) teams_scene: bool,
    pub(super) one_seat: bool,
    pub(super) call: Option<&'a CallSpec>,
}

pub(super) struct ResolvedLayoutPass {
    pub(super) layout: LayoutSpec,
    pub(super) teams: crate::config::TeamsConfig,
    pub(super) team_name: Option<String>,
    pub(super) inferred_lane: Option<LaneName>,
    pub(super) qualified_spec: Option<String>,
    pub(super) seats: Vec<ResolvedSeat>,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
}

pub(super) fn resolve_layout_pass(
    pass: &LayoutPassRequest<'_>,
    snapshot: Option<&crate::store::snapshot::SidebarSnapshot>,
    machine: &MachineConfig,
    effective: &LaunchAgents,
    facts: &ResolveFacts,
) -> std::result::Result<ResolvedLayoutPass, ResolveSeatError> {
    let inputs = pass.seat.to_seat_inputs_with_knobs(Some(pass.knobs));
    let mut selection = super::resolve::selection_of(machine, &inputs.overrides);
    if pass.seat.account.is_none() {
        let availability = Arc::clone(&facts.availability);
        selection =
            selection.availability(move |kind, model| availability.unavailable(kind, model));
    }
    let (mut resolved, inferred_lane, qualified_spec) = super::resolve::qualify_and_resolve(
        snapshot,
        machine,
        effective,
        pass.scope,
        inputs.spec.as_deref(),
        pass.lane,
        &selection,
        pass.embedded,
        pass.teams_scene,
    )
    .map_err(ResolveSeatError::plain)?;
    let effective_spec = qualified_spec.as_deref().or(inputs.spec.as_deref());
    let preset = super::resolve::validate_resolved_launch_inputs(
        effective_spec,
        pass.prompt,
        &inputs.overrides,
        effective,
        pass.scope,
        &machine.agents.commands,
        &resolved,
        pass.enforce_name_cardinality,
    )
    .map_err(ResolveSeatError::plain)?;
    let raw_spec = pass.seat.profile.as_deref().unwrap_or_default();
    if pass.teams_scene && resolved.team_name.is_none() {
        return Err(ResolveSeatError::plain(anyhow::anyhow!(
            "unknown team `{raw_spec}`"
        )));
    }
    if pass.one_seat {
        super::require_one_seat(raw_spec, &resolved.layout, resolved.team_name.as_deref())
            .map_err(ResolveSeatError::plain)?;
    }
    if pass.call.is_some_and(CallSpec::asks) && resolved.layout.agent_cells().next().is_none() {
        return Err(ResolveSeatError::plain(
            crate::harness::call::SeatRefusal::NoAgent {
                spec: raw_spec.to_owned(),
            }
            .into(),
        ));
    }
    let cohort_cells: Vec<(Option<String>, Option<String>)> = resolved
        .layout
        .agent_cells()
        .map(|cell| (cell.launch.team.clone(), cell.launch.profile.clone()))
        .collect();
    let mut seats = Vec::with_capacity(cohort_cells.len());
    let mut warnings = Vec::new();
    let mut unsupported_max_turns = None;
    for (slot_index, cell) in resolved.layout.agent_cells().enumerate() {
        let mut seat_request = pass.seat.clone();
        seat_request.profile = Some(
            cell.launch
                .profile
                .clone()
                .unwrap_or_else(|| cell.kind.to_string()),
        );
        match resolve_seat(
            &seat_request,
            SeatContext::Layout(LayoutSeatContext {
                layout: &resolved.layout,
                slot_index,
                cohort_cells: &cohort_cells,
                team_name: resolved.team_name.as_deref(),
                scope: pass.scope,
                preset: &preset,
                passthrough: &inputs.overrides.passthrough,
                budget: pass.budget,
                machine,
                effective,
            }),
            facts,
        ) {
            Ok(seat) => {
                warnings.extend(seat.warnings.iter().cloned());
                seats.push(seat);
            }
            Err(err) => {
                warnings.extend(err.warnings);
                if let Some(crate::harness::plan::LaunchFinalizeError::UnsupportedMaxTurns {
                    agent,
                    ..
                }) = err
                    .source
                    .downcast_ref::<crate::harness::plan::LaunchFinalizeError>()
                {
                    unsupported_max_turns.get_or_insert(*agent);
                    continue;
                }
                return Err(ResolveSeatError {
                    source: err.source,
                    warnings,
                });
            }
        }
    }
    if let Some(agent) = unsupported_max_turns {
        return Err(ResolveSeatError {
            source: crate::harness::plan::LaunchFinalizeError::UnsupportedMaxTurns {
                agent,
                warnings: Vec::new(),
            }
            .into(),
            warnings,
        });
    }
    for (cell, seat) in resolved.layout.agent_cells_mut().zip(&seats) {
        *cell = seat.cell.clone();
    }
    Ok(ResolvedLayoutPass {
        layout: resolved.layout,
        teams: resolved.teams,
        team_name: resolved.team_name,
        inferred_lane,
        qualified_spec,
        seats,
        warnings,
    })
}

pub(super) fn replay_cell_login(
    kind: &AgentKind,
    pinned: Option<&LoginName>,
    state: &crate::StatePaths,
    project_root: &Path,
    machine: &MachineConfig,
) -> Result<ProviderLogin> {
    match pinned {
        Some(name) => Ok(crate::agents::session_login(
            kind,
            Some(name),
            &machine.accounts,
        )?),
        None => {
            Ok(
                crate::agents::room_accounts(&state.workspace_record, Some(project_root), machine)?
                    .login(kind, &machine.accounts)?,
            )
        }
    }
}

#[cfg(test)]
mod tests;
