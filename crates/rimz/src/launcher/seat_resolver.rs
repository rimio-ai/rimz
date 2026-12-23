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

pub(super) type RoomSelection =
    std::result::Result<crate::agents::RoomAccounts, Arc<crate::agents::RoomLoginErr>>;

pub(super) struct ResolveFacts {
    pub(super) room_accounts: RoomSelection,
    accounts_cache: std::result::Result<AccountsCache, AccountUnknownReason>,
    pub(super) availability: Arc<LaunchAvailability>,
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

    pub(super) fn resolve_account(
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

    pub(super) fn readiness(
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

impl std::fmt::Display for ResolveSeatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.source)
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
    pub(super) qualified_spec: Option<String>,
    pub(super) isolation_clamp: Option<ClampSource>,
    pub(super) permission_clamp: Option<PermissionClamp>,
    pub(super) yolo_sandbox: bool,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
}

impl ResolvedSeat {
    pub(super) fn plain(
        cell: AgentCell,
        login: ProviderLogin,
        team_name: Option<String>,
        warnings: Vec<LaunchFinalizeWarning>,
        machine: &MachineConfig,
        facts: &ResolveFacts,
    ) -> Self {
        let isolation = Isolation::resolve(
            cell.launch.isolation,
            cell.isolation_default,
            machine.agents.isolation,
        );
        let readiness = facts.readiness(&cell.kind, &login, cell.launch.model.as_deref());
        Self {
            cell,
            login,
            isolation,
            readiness,
            team_name,
            inferred_lane: None,
            qualified_spec: None,
            isolation_clamp: None,
            permission_clamp: None,
            yolo_sandbox: false,
            warnings,
        }
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LayoutSeatRouting {
    TeamRole {
        spec: String,
    },
    TeamLayoutCell {
        spec: String,
        leads_team: bool,
        is_repo_team: bool,
    },
    InlineCell {
        token: String,
        inline_role: Option<String>,
    },
    OneSeat,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LayoutSeatSlot {
    pub(super) base_profile: String,
    pub(super) routing: LayoutSeatRouting,
    pub(super) profile_fixed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayoutSeatBase {
    Unfinalized,
    FinalizedRefill { after_wait: bool },
}

pub(super) struct LayoutSeatContext<'a> {
    pub(super) layout: &'a LayoutSpec,
    pub(super) slot_index: usize,
    pub(super) slot: &'a LayoutSeatSlot,
    pub(super) base_request: &'a SeatRequest,
    pub(super) base_state: LayoutSeatBase,
    pub(super) cohort_cells: &'a [(Option<String>, Option<String>)],
    pub(super) team_name: Option<&'a str>,
    pub(super) scope: ProfileScope,
    pub(super) knobs: &'a LaunchKnobs,
    pub(super) preset: &'a LaunchPreset,
    pub(super) passthrough: &'a [String],
    pub(super) budget: Option<BudgetSpec>,
    pub(super) default_mode: Option<PermissionMode>,
    pub(super) disallow_team: bool,
    pub(super) snapshot: Option<&'a crate::store::snapshot::SidebarSnapshot>,
    pub(super) lane: Option<&'a LaneName>,
    pub(super) embedded: EmbeddedAdmission<'a>,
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
    if let Some(harness) = request.harness {
        crate::config::HarnessRefusal::check_pin(harness)
            .map_err(|source| ResolveSeatError::plain(source.into()))?;
    }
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
    let mut qualified_spec = None;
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
            qualified_spec = Some(qualified.clone());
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
            models: ctx.machine.models(),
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
        qualified_spec,
        isolation_clamp,
        permission_clamp,
        yolo_sandbox,
        warnings,
    })
}

fn routing_fields_equal(base: &SeatRequest, request: &SeatRequest) -> bool {
    base.profile == request.profile
        && base.harness == request.harness
        && crate::harness::seat::normalized_preset_value(base.model.as_deref())
            == crate::harness::seat::normalized_preset_value(request.model.as_deref())
        && crate::harness::seat::normalized_preset_value(base.effort.as_deref())
            == crate::harness::seat::normalized_preset_value(request.effort.as_deref())
        && base.fast == request.fast
        && base.account.is_some() == request.account.is_some()
}

fn take_single_agent_cell(layout: LayoutSpec) -> std::result::Result<AgentCell, ResolveSeatError> {
    let mut rows = layout.columns.into_iter().flat_map(|column| column.rows);
    let (Some(Cell::Agent(cell)), None) = (rows.next(), rows.next()) else {
        return Err(ResolveSeatError::plain(anyhow::anyhow!(
            "seat routing did not resolve to a single agent cell"
        )));
    };
    Ok(cell)
}

pub(super) struct SingleCellAvailability<'a> {
    pub(super) availability: &'a Arc<LaunchAvailability>,
    pub(super) source_kind: &'a AgentKind,
    pub(super) source_login: LoginName,
}

pub(super) struct SingleCellParams<'a> {
    pub(super) scope: ProfileScope,
    pub(super) embedded: EmbeddedAdmission<'a>,
    pub(super) selection_harness: Option<crate::agents::Runtime>,
    pub(super) default_mode: Option<PermissionMode>,
    pub(super) check_subagent_spec: bool,
    pub(super) availability: Option<SingleCellAvailability<'a>>,
    pub(super) machine: &'a MachineConfig,
    pub(super) effective: &'a LaunchAgents,
}

pub(super) struct FinalizedSingleCell {
    pub(super) cell: AgentCell,
    pub(super) team_name: Option<String>,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
}

pub(super) fn source_profile_admission<'a>(
    source: &'a AgentState,
    peers: &[AgentState],
    effective: &LaunchAgents,
) -> EmbeddedAdmission<'a> {
    if source.team.is_some()
        && std::ptr::eq(
            effective.teams_for_agent(source, peers),
            &effective.machine_teams,
        )
    {
        return EmbeddedAdmission::Machine;
    }
    match source
        .profile
        .as_deref()
        .map(crate::config::split_profile_key)
    {
        Some(crate::config::ProfileKey::Workflow { workflow, .. }) => {
            EmbeddedAdmission::Workflow(workflow)
        }
        _ => EmbeddedAdmission::None,
    }
}

pub(super) fn resolve_single_cell(
    request: &SeatRequest,
    params: SingleCellParams<'_>,
    before_finalize: impl FnOnce(&mut AgentCell) -> std::result::Result<(), ResolveSeatError>,
) -> std::result::Result<FinalizedSingleCell, ResolveSeatError> {
    let inputs = request.to_seat_inputs();
    let raw_spec = inputs
        .spec
        .as_deref()
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .ok_or_else(|| ResolveSeatError::plain(crate::harness::spec::LayoutErr::Empty.into()))?;
    if params.check_subagent_spec && params.scope == ProfileScope::Subagents {
        crate::harness::plan::check_subagent_profile_spec(
            params.effective,
            &params.machine.agents.commands,
            Some(raw_spec),
            params.embedded,
        )
        .map_err(ResolveSeatError::plain)?;
    }
    let mut selection = crate::config::Selection::new(&params.machine.tiers)
        .harness(params.selection_harness)
        .model(inputs.overrides.preset.model.as_deref())
        .tier(inputs.overrides.tier);
    if let Some(SingleCellAvailability {
        availability,
        source_kind,
        source_login,
    }) = params.availability
    {
        let availability = Arc::clone(availability);
        let source_kind = source_kind.clone();
        selection = selection.availability(move |kind, model| {
            let login = (source_kind.as_str() == kind).then_some(&source_login);
            availability.unavailable_for(kind, login, model)
        });
    }
    let resolved = crate::harness::plan::resolve_launch(
        params.effective,
        params.scope,
        &params.machine.agents.commands,
        Some(raw_spec),
        &selection,
        params.embedded,
    )
    .map_err(|source| ResolveSeatError::plain(source.into()))?;
    super::require_one_seat(raw_spec, &resolved.layout, resolved.team_name.as_deref())
        .map_err(ResolveSeatError::plain)?;
    let mut cell = take_single_agent_cell(resolved.layout)?;
    before_finalize(&mut cell)?;
    let cohort_cells = [(cell.launch.team.clone(), cell.launch.profile.clone())];
    let mut warnings = Vec::new();
    if let Err(err) = crate::harness::plan::finalize_launch_cell(
        &mut cell,
        LaunchFinalizeOptions {
            smart_compact: Some(LaunchCompactPolicy::new(
                params.effective,
                &params.machine.harness,
                params.scope,
                resolved.team_name.as_deref(),
            )),
            harness: params.selection_harness,
            permission_mode: request
                .mode
                .map(PermissionModeChoice::Explicit)
                .or_else(|| params.default_mode.map(PermissionModeChoice::Default)),
            isolation: request.isolation,
            preset: &inputs.overrides.preset,
            passthrough: &[],
            budget: None,
            max_turns: request.max_turns,
            models: params.machine.models(),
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
    if params.scope == ProfileScope::Subagents {
        cell.launch.profile_scope = Some(ProfileScope::Subagents);
    }
    Ok(FinalizedSingleCell {
        cell,
        team_name: resolved.team_name,
        warnings,
    })
}

pub(super) const RUN_BEARING_TEAM_REFUSAL: &str =
    "a run-bearing layout cannot launch a team; use an agent layout instead";

struct RoutedLayoutSeat {
    cell: AgentCell,
    team_name: Option<String>,
    inferred_lane: Option<LaneName>,
    qualified_spec: Option<String>,
}

fn route_one_seat_request(
    request: &SeatRequest,
    ctx: &LayoutSeatContext<'_>,
    selection: &crate::config::Selection,
) -> std::result::Result<RoutedLayoutSeat, ResolveSeatError> {
    let raw = request
        .profile
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if raw.is_empty() {
        return Err(ResolveSeatError::plain(
            crate::harness::spec::LayoutErr::Empty.into(),
        ));
    }
    if ctx.scope == ProfileScope::Subagents {
        crate::harness::plan::check_subagent_profile_spec(
            ctx.effective,
            &ctx.machine.agents.commands,
            Some(raw),
            ctx.embedded,
        )
        .map_err(ResolveSeatError::plain)?;
    }
    let (resolved, inferred_lane, qualified_spec) = super::resolve::qualify_and_resolve(
        ctx.snapshot,
        ctx.machine,
        ctx.effective,
        ctx.scope,
        Some(raw),
        ctx.lane,
        selection,
        ctx.embedded,
        false,
    )
    .map_err(ResolveSeatError::plain)?;
    if ctx.disallow_team && resolved.team_name.is_some() {
        return Err(ResolveSeatError::plain(anyhow::anyhow!(
            "{RUN_BEARING_TEAM_REFUSAL}"
        )));
    }
    super::require_one_seat(raw, &resolved.layout, resolved.team_name.as_deref())
        .map_err(ResolveSeatError::plain)?;
    let cell = take_single_agent_cell(resolved.layout)?;
    Ok(RoutedLayoutSeat {
        cell,
        team_name: resolved.team_name,
        inferred_lane,
        qualified_spec,
    })
}

fn route_layout_seat_alone(
    request: &SeatRequest,
    seat_inputs: &crate::harness::seat::SeatInputs,
    ctx: &LayoutSeatContext<'_>,
    facts: &ResolveFacts,
) -> std::result::Result<RoutedLayoutSeat, ResolveSeatError> {
    let mut selection = super::resolve::selection_of(ctx.machine, &seat_inputs.overrides);
    if request.account.is_none() {
        let availability = Arc::clone(&facts.availability);
        selection =
            selection.availability(move |kind, model| availability.unavailable(kind, model));
    }
    let commands = &ctx.machine.agents.commands;
    match &ctx.slot.routing {
        LayoutSeatRouting::TeamRole { spec } | LayoutSeatRouting::TeamLayoutCell { spec, .. } => {
            let admission = match &ctx.slot.routing {
                LayoutSeatRouting::TeamLayoutCell {
                    is_repo_team: true, ..
                } => EmbeddedAdmission::Any,
                LayoutSeatRouting::TeamLayoutCell {
                    is_repo_team: false,
                    ..
                } => EmbeddedAdmission::Machine,
                _ => ctx.embedded,
            };
            let resolved = crate::harness::plan::resolve_launch(
                ctx.effective,
                ProfileScope::Agents,
                commands,
                Some(spec),
                &selection,
                admission,
            )
            .map_err(|source| ResolveSeatError::plain(source.into()))?;
            let mut cell = take_single_agent_cell(resolved.layout)?;
            if let LayoutSeatRouting::TeamLayoutCell { leads_team, .. } = &ctx.slot.routing {
                cell.leads_team = *leads_team;
            }
            Ok(RoutedLayoutSeat {
                cell,
                team_name: ctx.team_name.map(str::to_owned),
                inferred_lane: None,
                qualified_spec: None,
            })
        }
        LayoutSeatRouting::InlineCell { token, inline_role } => {
            if !ctx.slot.profile_fixed && request.profile != ctx.base_request.profile {
                let mut routed = route_one_seat_request(request, ctx, &selection)?;
                if routed.cell.launch.role.is_none() {
                    routed.cell.launch.role.clone_from(inline_role);
                }
                routed.qualified_spec = None;
                return Ok(routed);
            }
            let resolved = crate::harness::plan::resolve_launch(
                ctx.effective,
                ctx.scope,
                commands,
                Some(token),
                &selection,
                ctx.embedded,
            )
            .map_err(|source| ResolveSeatError::plain(source.into()))?;
            let mut cell = take_single_agent_cell(resolved.layout)?;
            if let Some(role) = inline_role {
                cell.launch.role = Some(role.clone());
            }
            Ok(RoutedLayoutSeat {
                cell,
                team_name: ctx.team_name.map(str::to_owned),
                inferred_lane: None,
                qualified_spec: None,
            })
        }
        LayoutSeatRouting::OneSeat => route_one_seat_request(request, ctx, &selection),
    }
}

pub(super) fn fixed_field_error(field: &str, entry_point: &str) -> ResolveSeatError {
    ResolveSeatError::plain(anyhow::anyhow!(
        "`{field}` is fixed on {entry_point} and cannot be changed"
    ))
}

pub(super) fn launch_context_error(field: &str, entry_point: &str) -> ResolveSeatError {
    ResolveSeatError::plain(anyhow::anyhow!(
        "`{field}` is launch context on {entry_point} and cannot be changed"
    ))
}

pub(super) fn check_fixed_fields(
    base: &SeatRequest,
    request: &SeatRequest,
    profile_fixed_on: Option<&str>,
    launch_context_on: Option<&str>,
) -> std::result::Result<(), ResolveSeatError> {
    if let Some(where_fixed) = profile_fixed_on
        && request.profile != base.profile
    {
        return Err(fixed_field_error("profile", where_fixed));
    }
    if let Some(entry_point) = launch_context_on {
        if request.budget != base.budget {
            return Err(launch_context_error("budget", entry_point));
        }
        if request.timeout != base.timeout {
            return Err(launch_context_error("timeout", entry_point));
        }
    }
    Ok(())
}

fn resolve_layout_seat(
    request: &SeatRequest,
    ctx: LayoutSeatContext<'_>,
    facts: &ResolveFacts,
) -> std::result::Result<ResolvedSeat, ResolveSeatError> {
    let base_cell = ctx
        .layout
        .agent_cells()
        .nth(ctx.slot_index)
        .ok_or_else(|| {
            ResolveSeatError::plain(anyhow::anyhow!(
                "layout slot {} out of bounds",
                ctx.slot_index
            ))
        })?;
    if matches!(
        ctx.base_state,
        LayoutSeatBase::FinalizedRefill { after_wait }
            if !(after_wait && base_cell.launch.tier.is_some())
    ) && crate::harness::middleware::changed_fields(ctx.base_request, request).is_empty()
    {
        let cell = base_cell.clone();
        let login = facts
            .resolve_account(
                &cell.kind,
                request.account.as_ref(),
                None,
                &ctx.machine.accounts,
            )
            .map_err(ResolveSeatError::plain)?;
        return Ok(ResolvedSeat::plain(
            cell,
            login,
            ctx.team_name.map(str::to_owned),
            Vec::new(),
            ctx.machine,
            facts,
        ));
    }
    if let Some(harness) = request.harness {
        crate::config::HarnessRefusal::check_pin(harness)
            .map_err(|source| ResolveSeatError::plain(source.into()))?;
    }
    check_fixed_fields(
        ctx.base_request,
        request,
        ctx.slot
            .profile_fixed
            .then_some("a seat of a multi-seat or team launch"),
        Some("a layout seat"),
    )?;
    let mut seat_inputs = request.to_seat_inputs_with_knobs(Some(ctx.knobs));
    let preserved_harness = (matches!(ctx.base_state, LayoutSeatBase::FinalizedRefill { .. })
        && request.harness == ctx.base_request.harness
        && request.model.is_none()
        && request
            .harness
            .is_some_and(|harness| harness.kind() == base_cell.kind.as_str()))
    .then(|| seat_inputs.overrides.harness.take())
    .flatten();
    let profile_changed = request.profile != ctx.base_request.profile;
    let RoutedLayoutSeat {
        mut cell,
        team_name,
        inferred_lane,
        qualified_spec,
    } = if ctx.base_state == LayoutSeatBase::Unfinalized
        && routing_fields_equal(ctx.base_request, request)
    {
        RoutedLayoutSeat {
            cell: base_cell.clone(),
            team_name: ctx.team_name.map(str::to_owned),
            inferred_lane: None,
            qualified_spec: None,
        }
    } else {
        route_layout_seat_alone(request, &seat_inputs, &ctx, facts)?
    };
    if let Some(harness) = preserved_harness {
        if cell.kind != harness.kind() {
            return Err(ResolveSeatError::plain(
                crate::config::HarnessRefusal::NeedsModelPlain { harness }.into(),
            ));
        }
        harness.apply_variant_args(&mut cell.args);
        cell.variant = harness.variant;
    }
    let mut seat_preset = ctx.preset.clone();
    seat_preset.model = seat_inputs.overrides.preset.model.clone();
    seat_preset.effort = seat_inputs.overrides.preset.effort.clone();
    seat_preset.fast = seat_inputs.overrides.preset.fast;
    let own_cohort_cells = [(cell.launch.team.clone(), cell.launch.profile.clone())];
    let cohort_cells = if profile_changed && !ctx.slot.profile_fixed {
        &own_cohort_cells[..]
    } else {
        ctx.cohort_cells
    };
    let mut warnings = Vec::new();
    if let Err(err) = crate::harness::plan::finalize_launch_cell(
        &mut cell,
        LaunchFinalizeOptions {
            smart_compact: Some(LaunchCompactPolicy::new(
                ctx.effective,
                &ctx.machine.harness,
                ctx.scope,
                team_name.as_deref(),
            )),
            harness: request.harness,
            permission_mode: request
                .mode
                .map(PermissionModeChoice::Explicit)
                .or_else(|| ctx.default_mode.map(PermissionModeChoice::Default)),
            isolation: request.isolation,
            preset: &seat_preset,
            passthrough: ctx.passthrough,
            budget: ctx.budget,
            max_turns: request.max_turns,
            models: ctx.machine.models(),
        },
        cohort_cells,
        &mut warnings,
    ) {
        warnings.extend_from_slice(err.warnings());
        return Err(ResolveSeatError {
            source: err.into(),
            warnings,
        });
    }
    cell.launch.login = request.account.clone();
    if matches!(ctx.base_state, LayoutSeatBase::FinalizedRefill { .. }) {
        cell.launch
            .automation
            .clone_from(&base_cell.launch.automation);
        if cell.launch.team.is_none() {
            cell.launch.team.clone_from(&base_cell.launch.team);
        }
    }
    if ctx.scope == ProfileScope::Subagents {
        cell.launch.profile_scope = Some(ProfileScope::Subagents);
    }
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
    let mut seat = ResolvedSeat::plain(cell, login, team_name, warnings, ctx.machine, facts);
    seat.inferred_lane = inferred_lane;
    seat.qualified_spec = qualified_spec;
    Ok(seat)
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
    pub(super) single_agent_only: bool,
    pub(super) call: Option<&'a CallSpec>,
    pub(super) leader_default_mode: Option<PermissionMode>,
    pub(super) disallow_team: bool,
    pub(super) cohort_probe: Option<&'a super::reconcile::CohortPresenceProbe<'a>>,
}

pub(super) struct ResolvedLayoutPass {
    pub(super) layout: LayoutSpec,
    pub(super) teams: crate::config::TeamsConfig,
    pub(super) team_name: Option<String>,
    pub(super) typed_team_name: Option<String>,
    pub(super) inferred_lane: Option<LaneName>,
    pub(super) qualified_spec: Option<String>,
    pub(super) seats: Vec<ResolvedSeat>,
    pub(super) accepted_requests: Vec<SeatRequest>,
    pub(super) change_notices: Vec<String>,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
    pub(super) traces: Vec<super::middleware::SeatTraceEntry>,
    pub(super) limits: Vec<super::start_gate::SeatLimit>,
    pub(super) planned_fill: Option<super::fill::PlannedFill>,
    pub(super) probed_present: bool,
}

pub(super) struct LayoutPassError {
    pub(super) error: ResolveSeatError,
    pub(super) traces: Vec<super::middleware::SeatTraceEntry>,
    pub(super) fill_target: Option<(String, String)>,
}

impl From<ResolveSeatError> for LayoutPassError {
    fn from(error: ResolveSeatError) -> Self {
        Self {
            error,
            traces: Vec::new(),
            fill_target: None,
        }
    }
}

pub(super) enum LayoutPassOutcome {
    Ready(Box<ResolvedLayoutPass>),
    Hold {
        reason: String,
        key: String,
        traces: Vec<super::middleware::SeatTraceEntry>,
        fill_target: Option<(String, String)>,
    },
}

pub(super) struct LayoutSlotSource<'a> {
    pub(super) layout: &'a LayoutSpec,
    pub(super) teams: &'a crate::config::TeamsConfig,
    pub(super) team_name: Option<&'a str>,
    pub(super) effective_spec: Option<&'a str>,
    pub(super) scope: ProfileScope,
    pub(super) teams_scene: bool,
}

pub(super) fn extract_layout_seat_slots(
    source: &LayoutSlotSource<'_>,
    effective: &LaunchAgents,
    commands: &crate::config::CommandsConfig,
) -> (Vec<LayoutSeatSlot>, bool) {
    let LayoutSlotSource {
        layout,
        teams,
        team_name,
        effective_spec,
        scope,
        teams_scene,
    } = *source;
    let agent_cells: Vec<&AgentCell> = layout.agent_cells().collect();
    let agent_count = agent_cells.len();
    let total_cells: usize = layout.columns.iter().map(|column| column.rows.len()).sum();
    let trimmed_spec = effective_spec.map(str::trim).filter(|raw| !raw.is_empty());
    let whole_team = team_name.filter(|team_name| {
        teams_scene
            || trimmed_spec.is_some_and(|raw| {
                raw == *team_name
                    || matches!(
                        crate::config::split_profile_key(raw),
                        crate::config::ProfileKey::Repo(bare) if bare == *team_name
                    )
            })
    });
    if let Some(team_name) = whole_team
        && let Some(team) = teams.0.get(team_name)
    {
        let mut slots = Vec::with_capacity(agent_count);
        if let Some(raw_layout) = team.layout.as_deref()
            && let Ok(structure) = crate::harness::spec::parse_layout_structure(raw_layout)
        {
            let flat_cells = layout.columns.iter().flat_map(|column| &column.rows);
            for (word, cell) in structure.cells().zip(flat_cells) {
                let Cell::Agent(agent_cell) = cell else {
                    continue;
                };
                if team.roles.iter().any(|binding| binding.role == word) {
                    let spec = format!("{team_name}.{word}");
                    slots.push(LayoutSeatSlot {
                        base_profile: spec.clone(),
                        routing: LayoutSeatRouting::TeamRole { spec },
                        profile_fixed: true,
                    });
                } else {
                    let target = if team.is_repo() {
                        crate::harness::spec::qualify_cell(
                            crate::config::ProfileReferrer::Repo,
                            word,
                            &effective.profiles,
                            commands,
                            |key| {
                                effective.profiles.0.contains_key(key)
                                    || effective.profiles.failed(key).is_some()
                                    || matches!(
                                        crate::config::split_profile_key(key),
                                        crate::config::ProfileKey::Repo(bare)
                                            if bare.split_once('.').is_some_and(|(team, _)| {
                                                teams
                                                    .0
                                                    .get(team)
                                                    .is_some_and(crate::config::Team::is_repo)
                                            })
                                    )
                            },
                        )
                        .into_owned()
                    } else {
                        word.to_owned()
                    };
                    slots.push(LayoutSeatSlot {
                        base_profile: word.to_owned(),
                        routing: LayoutSeatRouting::TeamLayoutCell {
                            spec: target,
                            leads_team: agent_cell.leads_team,
                            is_repo_team: team.is_repo(),
                        },
                        profile_fixed: true,
                    });
                }
            }
            if slots.len() == agent_count {
                return (slots, true);
            }
        }
        slots.clear();
        for binding in &team.roles {
            let spec = format!("{team_name}.{}", binding.role);
            slots.push(LayoutSeatSlot {
                base_profile: spec.clone(),
                routing: LayoutSeatRouting::TeamRole { spec },
                profile_fixed: true,
            });
        }
        if slots.len() == agent_count {
            return (slots, true);
        }
    }
    if total_cells == 1 && agent_count == 1 {
        let cell = agent_cells[0];
        let base_profile = trimmed_spec.map(str::to_owned).unwrap_or_else(|| {
            cell.launch
                .profile
                .clone()
                .unwrap_or_else(|| cell.kind.to_string())
        });
        return (
            vec![LayoutSeatSlot {
                base_profile,
                routing: LayoutSeatRouting::OneSeat,
                profile_fixed: false,
            }],
            false,
        );
    }
    let profile_fixed = agent_count > 1;
    if let Some(raw) = trimmed_spec
        && let Ok(structure) = crate::harness::spec::parse_layout_structure(raw)
    {
        let profiles = effective.profiles_for(scope);
        let flat_cells = layout.columns.iter().flat_map(|column| &column.rows);
        let mut slots = Vec::with_capacity(agent_count);
        for (word, cell) in structure.cells().zip(flat_cells) {
            let Cell::Agent(_) = cell else {
                continue;
            };
            let (token, inline_role) =
                crate::harness::spec::split_inline_role(word.trim(), profiles, commands);
            slots.push(LayoutSeatSlot {
                base_profile: token.to_owned(),
                routing: LayoutSeatRouting::InlineCell {
                    token: token.to_owned(),
                    inline_role: inline_role.map(str::to_owned),
                },
                profile_fixed,
            });
        }
        if slots.len() == agent_count {
            return (slots, false);
        }
    }
    let slots = agent_cells
        .into_iter()
        .map(|cell| {
            let token = cell
                .launch
                .profile
                .clone()
                .unwrap_or_else(|| cell.kind.to_string());
            LayoutSeatSlot {
                base_profile: token.clone(),
                routing: LayoutSeatRouting::InlineCell {
                    token,
                    inline_role: cell.launch.role.clone(),
                },
                profile_fixed,
            }
        })
        .collect();
    (slots, false)
}

#[cfg(test)]
pub(super) fn resolve_layout_pass(
    pass: &LayoutPassRequest<'_>,
    snapshot: Option<&crate::store::snapshot::SidebarSnapshot>,
    machine: &MachineConfig,
    effective: &LaunchAgents,
    facts: &ResolveFacts,
) -> std::result::Result<ResolvedLayoutPass, ResolveSeatError> {
    let empty = crate::harness::middleware::Chain::empty();
    match resolve_layout_pass_with_chain(pass, snapshot, machine, effective, facts, &empty, None)
        .map_err(|err| err.error)?
    {
        LayoutPassOutcome::Ready(resolved) => Ok(*resolved),
        LayoutPassOutcome::Hold { .. } => {
            unreachable!("empty middleware chain never returns a hold")
        }
    }
}

pub(super) fn resolve_layout_pass_with_chain(
    pass: &LayoutPassRequest<'_>,
    snapshot: Option<&crate::store::snapshot::SidebarSnapshot>,
    machine: &MachineConfig,
    effective: &LaunchAgents,
    facts: &ResolveFacts,
    chain: &crate::harness::middleware::Chain,
    ctx_input: Option<&super::middleware::LaunchCtxInput<'_>>,
) -> std::result::Result<LayoutPassOutcome, LayoutPassError> {
    let inputs = pass.seat.to_seat_inputs_with_knobs(Some(pass.knobs));
    let mut selection = super::resolve::selection_of(machine, &inputs.overrides);
    if pass.seat.account.is_none() {
        let availability = Arc::clone(&facts.availability);
        selection =
            selection.availability(move |kind, model| availability.unavailable(kind, model));
    }
    let (mut resolved, mut inferred_lane, mut qualified_spec) =
        super::resolve::qualify_and_resolve(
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
    let typed_team_name = resolved.team_name.clone();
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
        return Err(ResolveSeatError::plain(anyhow::anyhow!("unknown team `{raw_spec}`")).into());
    }
    if pass.disallow_team && resolved.team_name.is_some() {
        return Err(ResolveSeatError::plain(anyhow::anyhow!("{RUN_BEARING_TEAM_REFUSAL}")).into());
    }
    if pass.one_seat {
        super::require_one_seat(raw_spec, &resolved.layout, resolved.team_name.as_deref())
            .map_err(ResolveSeatError::plain)?;
    }
    if pass.single_agent_only {
        let count = resolved.layout.agent_cells().count();
        let cell_count: usize = resolved
            .layout
            .columns
            .iter()
            .map(|column| column.rows.len())
            .sum();
        if count != 1 || cell_count != 1 {
            return Err(ResolveSeatError::plain(anyhow::anyhow!(
                "explain describes one agent; `{raw_spec}` is a {cell_count}-cell layout — name a profile or <team>.<role>"
            ))
            .into());
        }
    }
    if pass.call.is_some_and(CallSpec::asks) && resolved.layout.agent_cells().next().is_none() {
        return Err(ResolveSeatError::plain(
            crate::harness::call::SeatRefusal::NoAgent {
                spec: raw_spec.to_owned(),
            }
            .into(),
        )
        .into());
    }
    let cohort_cells: Vec<(Option<String>, Option<String>)> = resolved
        .layout
        .agent_cells()
        .map(|cell| (cell.launch.team.clone(), cell.launch.profile.clone()))
        .collect();
    let (slots, whole_team) = extract_layout_seat_slots(
        &LayoutSlotSource {
            layout: &resolved.layout,
            teams: &resolved.teams,
            team_name: resolved.team_name.as_deref(),
            effective_spec,
            scope: pass.scope,
            teams_scene: pass.teams_scene,
        },
        effective,
        &machine.agents.commands,
    );
    let base_budget = pass.budget.or(pass.seat.budget);
    let base_timeout = pass
        .call
        .and_then(|call| call.timeout)
        .or(pass.seat.timeout);
    let base_requests: Vec<SeatRequest> = slots
        .iter()
        .map(|slot| {
            let mut seat_request = pass.seat.clone();
            seat_request.profile = Some(slot.base_profile.clone());
            seat_request.budget = base_budget;
            seat_request.timeout = base_timeout;
            seat_request
        })
        .collect();
    let roles: Vec<Option<String>> = resolved
        .layout
        .agent_cells()
        .map(|cell| cell.launch.role.clone())
        .collect();
    let non_empty_prompt = pass.prompt.filter(|prompt| !prompt.trim().is_empty());
    let prompt_seat_index = if pass.leader_default_mode.is_some() {
        Some(
            crate::harness::spec::prompt_leader(&resolved.layout)
                .map_err(|source| ResolveSeatError::plain(source.into()))?,
        )
    } else {
        crate::harness::spec::prompt_leader(&resolved.layout).ok()
    };
    let full_cells = super::cohort_cells(&resolved.layout);
    let full_leader_index = if resolved.team_name.is_some() {
        resolved
            .layout
            .agent_cells()
            .position(|cell| cell.leads_team)
    } else {
        prompt_seat_index
    };
    let probe = match pass.cohort_probe {
        Some(probe) => probe
            .inspect(
                &resolved.layout,
                resolved.team_name.as_deref(),
                qualified_spec.as_deref(),
            )
            .map_err(ResolveSeatError::plain)?,
        None => None,
    };
    let (selected_indices, planned_fill, probed_present): (
        Vec<usize>,
        Option<super::fill::PlannedFill>,
        bool,
    ) = match (resolved.team_name.as_deref(), probe) {
        (
            Some(team),
            Some((worktree_name, super::reconcile::CohortCheck::PromptSeatStarting { seat_label })),
        ) => {
            return Err(ResolveSeatError::plain(anyhow::anyhow!(
                super::fill::still_starting_error(team, &worktree_name, &seat_label)
            ))
            .into());
        }
        (
            Some(team),
            Some((
                worktree_name,
                super::reconcile::CohortCheck::Fill {
                    missing_indices, ..
                },
            )),
        ) => {
            if pass.call.is_some_and(CallSpec::asks) {
                return Err(ResolveSeatError::plain(anyhow::anyhow!(
                    super::fill::join_call_refusal(team, &worktree_name)
                ))
                .into());
            }
            let planned = super::fill::PlannedFill {
                team: team.to_owned(),
                worktree_name,
                missing_indices: missing_indices.clone(),
                full_cells,
                full_leader_index,
                full_prompt_seat_index: prompt_seat_index,
            };
            (missing_indices, Some(planned), false)
        }
        (_, Some((_, super::reconcile::CohortCheck::Present { .. }))) => {
            ((0..slots.len()).collect(), None, true)
        }
        _ => ((0..slots.len()).collect(), None, false),
    };
    let fill_target = planned_fill
        .as_ref()
        .map(|fill| (fill.team.clone(), fill.worktree_name.clone()));
    super::resolve::validate_account_kinds(
        &inputs.overrides,
        resolved
            .layout
            .agent_kinds()
            .enumerate()
            .filter_map(|(index, kind)| selected_indices.contains(&index).then_some(kind)),
    )
    .map_err(ResolveSeatError::plain)?;
    let selected_base_requests: Vec<SeatRequest> = selected_indices
        .iter()
        .map(|&slot_index| base_requests[slot_index].clone())
        .collect();
    let mut ctx_builder = if chain.is_empty() {
        None
    } else {
        ctx_input
            .map(|input| {
                super::middleware::SeatCtxBuilder::new(
                    input,
                    resolved.team_name.as_deref(),
                    &selected_base_requests,
                )
                .map(|builder| builder.with_enforce_limits(!probed_present))
            })
            .transpose()
            .map_err(ResolveSeatError::plain)?
    };
    let mut seats = Vec::with_capacity(selected_indices.len());
    let mut accepted_requests = Vec::with_capacity(selected_indices.len());
    let mut change_notices = Vec::new();
    let mut warnings = Vec::new();
    let mut traces = Vec::new();
    let mut launch_limits = Vec::new();
    let total_seats = selected_indices.len();
    for (eval_index, (&slot_index, base_request)) in selected_indices
        .iter()
        .zip(&selected_base_requests)
        .enumerate()
    {
        let slot = &slots[slot_index];
        let role = roles.get(slot_index).and_then(Option::as_deref);
        let label = super::middleware::seat_label(
            eval_index,
            total_seats,
            role,
            base_request.profile.as_deref(),
        );
        let seat_ctx = ctx_builder
            .as_ref()
            .map_or(serde_json::Value::Null, |builder| {
                builder.seat_ctx(
                    eval_index,
                    role,
                    non_empty_prompt.filter(|_| Some(slot_index) == prompt_seat_index),
                    None,
                )
            });
        let default_mode = pass
            .leader_default_mode
            .filter(|_| Some(slot_index) == prompt_seat_index);
        let report = super::middleware::evaluate_seat(
            chain,
            &label,
            base_request,
            &seat_ctx,
            ctx_builder
                .as_mut()
                .map(super::middleware::SeatCtxBuilder::facts_mut),
            |request| {
                let seat = resolve_seat(
                    request,
                    SeatContext::Layout(LayoutSeatContext {
                        layout: &resolved.layout,
                        slot_index,
                        slot,
                        base_request,
                        base_state: LayoutSeatBase::Unfinalized,
                        cohort_cells: &cohort_cells,
                        team_name: resolved.team_name.as_deref(),
                        scope: pass.scope,
                        knobs: pass.knobs,
                        preset: &preset,
                        passthrough: &inputs.overrides.passthrough,
                        budget: pass.budget,
                        default_mode,
                        disallow_team: pass.disallow_team,
                        snapshot,
                        lane: pass.lane,
                        embedded: pass.embedded,
                        machine,
                        effective,
                    }),
                    facts,
                )?;
                let fields = super::middleware::build_plan_fields(&seat);
                Ok((seat, fields))
            },
        );
        let trace_index = report.trace.map(|trace| {
            let index = traces.len();
            traces.push(super::middleware::SeatTraceEntry {
                seat: label.clone(),
                trace,
            });
            index
        });
        let outcome = match report.result {
            Ok(outcome) => outcome,
            Err(err) => {
                warnings.extend(err.warnings);
                return Err(LayoutPassError {
                    error: ResolveSeatError {
                        source: err.source,
                        warnings: std::mem::take(&mut warnings),
                    },
                    traces,
                    fill_target,
                });
            }
        };
        match outcome {
            super::middleware::SeatEvalOutcome::Hold { reason, key } => {
                return Ok(LayoutPassOutcome::Hold {
                    reason,
                    key,
                    traces,
                    fill_target,
                });
            }
            super::middleware::SeatEvalOutcome::Accepted {
                handle: mut seat,
                request,
                plan_json,
                change_notice,
                stamp,
                labels,
                limits,
            } => {
                seat.cell.launch.middleware = stamp;
                seat.cell.launch.labels = labels;
                if planned_fill.is_some() {
                    seat.cell.launch.launch_ordinal = u32::try_from(slot_index).ok();
                }
                launch_limits.extend(super::start_gate::seat_limits_from_plan(
                    &label,
                    trace_index,
                    limits,
                ));
                if let Some(builder) = &mut ctx_builder {
                    builder.record_plan(eval_index, plan_json, &seat.cell.launch.labels);
                }
                if let Some(notice) = change_notice {
                    change_notices.push(notice);
                }
                warnings.extend(seat.warnings.iter().cloned());
                seats.push(seat);
                accepted_requests.push(*request);
            }
        }
    }
    if seats.len() == 1
        && !whole_team
        && planned_fill.is_none()
        && accepted_requests[0].profile != base_requests[0].profile
    {
        resolved.team_name.clone_from(&seats[0].team_name);
        inferred_lane.clone_from(&seats[0].inferred_lane);
        qualified_spec.clone_from(&seats[0].qualified_spec);
    }
    if planned_fill.is_some() {
        super::fill::trim_layout(&mut resolved.layout, &selected_indices, &seats);
    } else {
        for (cell, seat) in resolved.layout.agent_cells_mut().zip(&seats) {
            *cell = seat.cell.clone();
        }
    }
    Ok(LayoutPassOutcome::Ready(Box::new(ResolvedLayoutPass {
        layout: resolved.layout,
        teams: resolved.teams,
        team_name: resolved.team_name,
        typed_team_name,
        inferred_lane,
        qualified_spec,
        seats,
        accepted_requests,
        change_notices,
        warnings,
        traces,
        limits: launch_limits,
        planned_fill,
        probed_present,
    })))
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
