//! CLI posture parsing for the library's read-only layout resolver.

use super::LaunchOverrideArgs;
use anyhow::{Result, bail};
use rimz::agents::PermissionMode;
use rimz::config::{
    MachineConfig,
    effective::{LaunchAgents, ProfileScope},
};
use rimz::harness::budget::BudgetSpec;
pub(super) use rimz::launcher::resolve::{
    FinalizedLaunch, resolve_launch_prompt_file, resolve_launch_prompt_files,
};
use rimz::store::snapshot::SidebarSnapshot;

pub(super) fn fresh_seat_and_knobs(
    spec: Option<String>,
    overrides: &LaunchOverrideArgs,
    max_turns: Option<u32>,
) -> Result<(
    rimz::harness::seat::SeatRequest,
    rimz::harness::seat::LaunchKnobs,
)> {
    let mode = interactive_permission_mode_from_flags(
        overrides.ask,
        overrides.auto_approve,
        overrides.yolo,
    )?;
    let fast = overrides.fast_override();
    let seat = rimz::harness::seat::SeatRequest::from_choices(rimz::harness::seat::SeatChoices {
        profile: spec,
        harness: overrides.harness,
        model: overrides.model.clone(),
        tier: overrides.tier,
        effort: overrides.effort.clone(),
        account: overrides.account.clone(),
        mode,
        isolation: overrides.isolation,
        budget: None,
        timeout: None,
        max_turns,
        fast,
    })?;
    let knobs = rimz::harness::seat::LaunchKnobs {
        auto_compact: None,
        system_prompt_file: overrides.system_prompt_file.clone(),
        append_system_prompt_files: overrides.append_system_prompt_files.clone(),
        passthrough: overrides.passthrough.clone(),
    };
    Ok((seat, knobs))
}

pub(super) fn typed_overrides(
    overrides: &LaunchOverrideArgs,
) -> Result<rimz::harness::seat::LaunchOverrides> {
    Ok(rimz::harness::seat::LaunchOverrides {
        login: overrides.account.clone(),
        mode: interactive_permission_mode_from_flags(
            overrides.ask,
            overrides.auto_approve,
            overrides.yolo,
        )?,
        tier: overrides.tier,
        harness: overrides.harness,
        preset: rimz::agents::LaunchPreset {
            model: rimz::harness::seat::normalized_preset_value(overrides.model.as_deref()),
            effort: rimz::harness::seat::normalized_preset_value(overrides.effort.as_deref()),
            fast: overrides.fast_override(),
            auto_compact: None,
            system_prompt_file: overrides.system_prompt_file.clone(),
            append_system_prompt_files: overrides.append_system_prompt_files.clone(),
        },
        isolation: overrides.isolation,
        passthrough: overrides.passthrough.clone(),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "CLI wrapper forwards the launch inputs and clock to `rimz::launcher::resolve::resolve_finalized_layout`"
)]
pub(super) fn resolve_finalized_layout(
    snapshot: Option<&SidebarSnapshot>,
    machine_config: &MachineConfig,
    effective: &LaunchAgents,
    scope: ProfileScope,
    spec: Option<&str>,
    prompt: Option<&str>,
    overrides: &LaunchOverrideArgs,
    budget: Option<BudgetSpec>,
    max_turns: Option<u32>,
    lane: Option<&rimz::ids::LaneName>,
    enforce_name_cardinality: bool,
    room: Option<(&rimz::RuntimePaths, &rimz::StatePaths)>,
    embedded: rimz::harness::plan::EmbeddedAdmission<'_>,
    now: jiff::Timestamp,
) -> Result<FinalizedLaunch> {
    rimz::launcher::resolve::resolve_finalized_layout(
        snapshot,
        machine_config,
        effective,
        scope,
        spec,
        prompt,
        &typed_overrides(overrides)?,
        budget,
        max_turns,
        lane,
        enforce_name_cardinality,
        room,
        embedded,
        now,
    )
}

pub(super) fn interactive_permission_mode_from_flags(
    ask: bool,
    auto_approve: bool,
    yolo: bool,
) -> Result<Option<PermissionMode>> {
    if usize::from(ask) + usize::from(auto_approve) + usize::from(yolo) > 1 {
        bail!("choose at most one of --ask, --auto-approve, and --yolo");
    }
    Ok(if yolo {
        Some(PermissionMode::Yolo)
    } else if auto_approve {
        Some(PermissionMode::AutoApprove)
    } else if ask {
        Some(PermissionMode::Ask)
    } else {
        None
    })
}

/// The resume flags, `--tier` read under `selection`'s tier table and availability.
pub(super) fn resume_overrides<'a>(
    overrides: &'a LaunchOverrideArgs,
    selection: &rimz::config::Selection,
) -> Result<rimz::harness::resume::ResumeOverrides<'a>> {
    Ok(rimz::harness::resume::ResumeOverrides {
        team: None,
        permission_mode: interactive_permission_mode_from_flags(
            overrides.ask,
            overrides.auto_approve,
            overrides.yolo,
        )?,
        preset: launch_override_preset(overrides)?,
        selection: selection
            .clone()
            .tier(overrides.tier)
            .harness(overrides.harness),
    })
}

pub(super) fn launch_override_preset(
    overrides: &LaunchOverrideArgs,
) -> Result<rimz::agents::LaunchPreset> {
    rimz::launcher::resolve::launch_override_preset(&typed_overrides(overrides)?)
}
