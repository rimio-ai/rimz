//! Launch-history candidate computation, canonicalization, and best-effort boundary recording.

use crate::agents::{Automation, LaunchPreset, PermissionMode, Runtime, TierSkipReason};
use crate::config::effective::{LaunchAgents, ProfileScope};
use crate::config::tiers::ModelTier;
use crate::config::{
    CombinationFields, CombinationKey, CommandsConfig, MachineConfig, ProfilesConfig, Selection,
    TeamsConfig,
};
use crate::harness::ancestry::LaunchAncestry;
use crate::harness::plan::{
    EmbeddedAdmission, LaunchCompactPolicy, LaunchFinalizeOptions, finalize_launch_layout,
    resolve_launch,
};
use crate::harness::seat::normalized_preset_value;
use crate::harness::spec::{AgentCell, Cell, LayoutSpec};
use crate::ids::FireId;
use crate::launch_history::LaunchOrigin;

use super::{Selection as LaunchSelection, Starter};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HistoryCandidate {
    Combination(CombinationKey, LaunchOrigin),
    Team(String, LaunchOrigin),
}

pub(super) struct CandidateInputs<'a> {
    pub(super) origin: Option<LaunchOrigin>,
    pub(super) effective: &'a LaunchAgents,
    pub(super) machine_config: &'a MachineConfig,
    pub(super) layout: &'a LayoutSpec,
    pub(super) raw_spec: Option<&'a str>,
    pub(super) team_name: Option<&'a str>,
    pub(super) teams_scene: bool,
    pub(super) subagent: bool,
    pub(super) subagent_profile: bool,
    pub(super) selection: LaunchSelection,
    pub(super) starter: Starter,
    pub(super) ancestry: Option<&'a LaunchAncestry>,
    pub(super) automation: Option<&'a Automation>,
    pub(super) loop_fire: Option<&'a FireId>,
    pub(super) loop_task: Option<&'a str>,
    pub(super) typed_model: Option<&'a str>,
    pub(super) typed_tier: Option<ModelTier>,
    pub(super) typed_harness: Option<Runtime>,
    pub(super) typed_effort: Option<&'a str>,
    pub(super) typed_fast: Option<bool>,
    pub(super) typed_mode: Option<PermissionMode>,
}

/// Compute and canonicalize the launch-history candidate for one fresh human launch (either a
/// single-agent combination or a whole team launch). Returns `None` for any excluded origin,
/// multi-seat non-team layout, single team role, or unlisted profile. Performs no baseline
/// resolution when no `model`, `effort`, or `fast` override was typed.
pub(super) fn compute_candidate(inputs: CandidateInputs<'_>) -> Option<HistoryCandidate> {
    let origin = inputs.origin?;
    if !matches!(inputs.starter, Starter::Human)
        || inputs.selection != LaunchSelection::Fresh
        || inputs.ancestry.is_some()
        || inputs.automation.is_some()
        || inputs.loop_fire.is_some()
        || inputs.loop_task.is_some()
        || inputs.subagent
        || inputs.subagent_profile
    {
        return None;
    }

    if let Some(team) = inputs.team_name {
        return (inputs
            .raw_spec
            .is_some_and(|spec| crate::harness::plan::names_team(spec, Some(team)))
            && inputs.effective.teams.0.contains_key(team))
        .then(|| HistoryCandidate::Team(team.to_owned(), origin));
    }

    if inputs.teams_scene {
        return None;
    }

    let mut cells = inputs.layout.columns.iter().flat_map(|column| &column.rows);
    let (Some(Cell::Agent(_)), None) = (cells.next(), cells.next()) else {
        return None;
    };

    let (profile, spec_fast, spec_mode) = parse_spec_profile_and_posture(
        inputs.raw_spec?,
        &inputs.effective.profiles,
        &inputs.effective.teams,
        &inputs.machine_config.agents.commands,
    )?;

    let typed_model = normalized_preset_value(inputs.typed_model);
    let typed_effort = normalized_preset_value(inputs.typed_effort);
    let effective_fast = inputs.typed_fast.or(spec_fast.then_some(true));
    let effective_mode = inputs.typed_mode.or(spec_mode);
    let harness = inputs.typed_harness.map(|rt| rt.name().to_owned());

    // Zero extra resolution work when no model, effort, or fast flag was typed.
    if typed_model.is_none() && typed_effort.is_none() && effective_fast.is_none() {
        return CombinationKey::new(CombinationFields {
            profile: profile.to_owned(),
            model: None,
            tier: inputs.typed_tier,
            harness,
            effort: None,
            fast: None,
            mode: effective_mode,
        })
        .ok()
        .map(|key| HistoryCandidate::Combination(key, origin));
    }

    // Model canonicalization compares verbatim strings (no alias folding). Under `--harness`,
    // omitting `--model` refuses (`NeedsModel`), so `--model` never equals a no-model default.
    let mut no_flags_baseline: Option<AgentCell> = None;
    let typed_model_raw = typed_model.clone();
    let model = match typed_model {
        Some(typed) if inputs.typed_harness.is_none() => {
            let static_no_flags = Selection::new(&inputs.machine_config.tiers);
            no_flags_baseline = resolve_cell(
                profile,
                inputs.effective,
                inputs.machine_config,
                &static_no_flags,
                &LaunchPreset::default(),
            );
            let matches_default = no_flags_baseline.as_ref().is_some_and(|base| {
                base.launch.tier.is_none() && base.launch.model.as_deref() == Some(typed.as_str())
            });
            (!matches_default).then_some(typed)
        }
        other => other,
    };

    // Effort and fast canonicalize against what this launch would have used without `--effort`
    // and without `--fast`/`--no-fast`, keeping the launch's model, tier, and harness selection.
    let (effort, fast) = if typed_effort.is_some() || effective_fast.is_some() {
        let mut tuning_selection = Selection::new(&inputs.machine_config.tiers)
            .harness(inputs.typed_harness)
            .model(typed_model_raw.as_deref())
            .tier(inputs.typed_tier);
        let typed_preset = LaunchPreset {
            model: typed_model_raw.clone(),
            effort: typed_effort.clone(),
            fast: effective_fast,
            ..Default::default()
        };
        let typed_cell = resolve_cell(
            profile,
            inputs.effective,
            inputs.machine_config,
            &tuning_selection,
            &typed_preset,
        );
        let reused = no_flags_baseline.as_ref().filter(|base| {
            model.is_none()
                && inputs.typed_harness.is_none()
                && inputs.typed_tier.is_none()
                && typed_cell.as_ref().is_none_or(|typed| {
                    base.kind == typed.kind && base.launch.model == typed.launch.model
                })
        });
        let resolved_tuning;
        let baseline = if let Some(base) = reused {
            Some(base)
        } else {
            if let Some((winning_kind, winning_model)) = typed_cell.as_ref().and_then(|typed| {
                typed
                    .launch
                    .tier
                    .as_ref()
                    .filter(|stamp| stamp.moved())
                    .map(|stamp| (typed.kind.as_str().to_owned(), stamp.model.clone()))
            }) {
                tuning_selection = tuning_selection.availability(move |kind, model| {
                    (kind != winning_kind || model != winning_model)
                        .then_some(TierSkipReason::LoggedOut)
                });
            }
            let baseline_preset = LaunchPreset {
                model: typed_model_raw.clone(),
                ..Default::default()
            };
            resolved_tuning = resolve_cell(
                profile,
                inputs.effective,
                inputs.machine_config,
                &tuning_selection,
                &baseline_preset,
            );
            resolved_tuning.as_ref()
        };
        let effort = typed_effort.filter(|typed| {
            baseline.is_none_or(|base| match typed_cell.as_ref() {
                Some(typed) => typed.launch.effort != base.launch.effort,
                None => base.launch.effort.as_deref() != Some(typed.as_str()),
            })
        });
        let fast = effective_fast.filter(|&typed| {
            baseline.is_none_or(|base| match typed_cell.as_ref() {
                Some(typed) => typed.launch.fast != base.launch.fast,
                None => base.launch.fast != Some(typed),
            })
        });
        (effort, fast)
    } else {
        (None, None)
    };

    CombinationKey::new(CombinationFields {
        profile: profile.to_owned(),
        model,
        tier: inputs.typed_tier,
        harness,
        effort,
        fast,
        mode: effective_mode,
    })
    .ok()
    .map(|key| HistoryCandidate::Combination(key, origin))
}

fn is_repo_shadowed(name: &str, profiles: &ProfilesConfig) -> bool {
    matches!(
        crate::config::split_profile_key(name),
        crate::config::ProfileKey::Machine(_)
    ) && profiles
        .0
        .contains_key(&crate::config::repo_profile_key(name))
}

/// Whether `name` is a machine-tier standalone agent profile (excluding repository `~<name>` and
/// workflow-embedded keys, team roles, and commands).
fn is_listed_agent_profile(name: &str, profiles: &ProfilesConfig, teams: &TeamsConfig) -> bool {
    if !matches!(
        crate::config::split_profile_key(name),
        crate::config::ProfileKey::Machine(_)
    ) || teams.role_spec(name).is_some()
        || is_repo_shadowed(name, profiles)
    {
        return false;
    }
    if profiles.0.contains_key(name) {
        return true;
    }
    crate::agents::find_runtime(name)
        .is_some_and(|runtime| runtime.variant.is_some() && profiles.0.contains_key(runtime.kind()))
}

fn parse_spec_profile_and_posture<'a>(
    raw_spec: &'a str,
    profiles: &ProfilesConfig,
    teams: &TeamsConfig,
    commands: &CommandsConfig,
) -> Option<(&'a str, bool, Option<PermissionMode>)> {
    let raw_spec = raw_spec.trim();
    if raw_spec.is_empty() {
        return None;
    }
    let (cell_word, _) = crate::harness::spec::split_inline_role(raw_spec, profiles, commands);
    let direct = profiles.key(cell_word);
    if is_repo_shadowed(direct, profiles) {
        return None;
    }
    if is_listed_agent_profile(direct, profiles, teams) {
        return Some((direct, false, None));
    }
    let (base_word, spec_fast) = match crate::harness::spec::fast_suffix_base(cell_word) {
        Some(base) => (base, true),
        None => (cell_word, false),
    };
    if spec_fast {
        let fast_profile = profiles.key(base_word);
        if is_repo_shadowed(fast_profile, profiles) {
            return None;
        }
        if is_listed_agent_profile(fast_profile, profiles, teams) {
            return Some((fast_profile, true, None));
        }
    }
    let (kind, mode) = crate::harness::spec::virtual_agent_parts(base_word)?;
    let kind_profile = profiles.key(kind);
    is_listed_agent_profile(kind_profile, profiles, teams).then_some((
        kind_profile,
        spec_fast,
        Some(mode),
    ))
}

fn resolve_cell(
    profile: &str,
    effective: &LaunchAgents,
    machine_config: &MachineConfig,
    selection: &Selection,
    preset: &LaunchPreset,
) -> Option<AgentCell> {
    let mut resolved = resolve_launch(
        effective,
        ProfileScope::Agents,
        &machine_config.agents.commands,
        Some(profile),
        selection,
        EmbeddedAdmission::None,
    )
    .ok()?;
    finalize_launch_layout(
        &mut resolved.layout,
        LaunchFinalizeOptions {
            smart_compact: Some(LaunchCompactPolicy::new(
                effective,
                &machine_config.harness,
                ProfileScope::Agents,
                None,
            )),
            harness: selection.harness_flag(),
            permission_mode: None,
            isolation: None,
            preset,
            passthrough: &[],
            budget: None,
            max_turns: None,
            machine_config: Some(machine_config),
        },
    )
    .ok()?;
    let mut cells = resolved
        .layout
        .columns
        .into_iter()
        .flat_map(|column| column.rows);
    match (cells.next(), cells.next()) {
        (Some(Cell::Agent(cell)), None) => Some(cell),
        _ => None,
    }
}

/// Record one opened launch best-effort; waits at most 1 s for `combinations.lock`, logs any
/// failure (including a lock timeout) at debug with the record path (matching
/// `disk::rotating::append` used by `record_tier_fallbacks`), and skips recording without failing
/// the launch.
pub(super) fn record_launch_history(candidate: Option<HistoryCandidate>) {
    let Some(candidate) = candidate else {
        return;
    };
    match candidate {
        HistoryCandidate::Combination(key, origin) => {
            if let Err(err) = crate::launch_history::record(&key, origin, jiff::Timestamp::now()) {
                tracing::debug!(
                    path = %crate::disk::paths::launch_history_path().display(),
                    error = %err,
                    "launch history record failed",
                );
            }
        }
        HistoryCandidate::Team(team, origin) => {
            if let Err(err) =
                crate::launch_history::record_team(&team, origin, jiff::Timestamp::now())
            {
                tracing::debug!(
                    path = %crate::disk::paths::team_launch_history_path_under(
                        &crate::disk::paths::rimz_home(),
                    )
                    .display(),
                    error = %err,
                    "team launch history record failed",
                );
            }
        }
    }
}
