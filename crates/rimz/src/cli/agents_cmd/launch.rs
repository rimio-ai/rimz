//! CLI boundary for layout launches.

use super::*;
use crate::cli::launch_interaction::{
    LaunchInteraction, LayoutReceipt, budget_exceeded_exit_error, declined_exit_error,
};
use crate::cli::{machine_config, render};

pub(super) fn validate_resume_inputs(args: &AgentLaunchArgs) -> Result<()> {
    rimz::launcher::validate_resume_inputs(&typed_overrides(&args.overrides)?)
}

pub(super) fn launch_layout(
    args: AgentsArgs,
    globals: &GlobalFlags,
    allow_in_place: bool,
    fire: Option<rimz::harness::loop_task::FireEnv>,
    history_origin: Option<rimz::launch_history::LaunchOrigin>,
) -> Result<()> {
    if args.launch.cohort.continue_cohort {
        validate_resume_inputs(&args.launch)?;
    }
    let machine_config = machine_config();
    let room = rimz::launcher::LayoutRoom::enter(rimz::launcher::LayoutEntry {
        root: globals.root.clone(),
        mux: globals.mux,
        machine: machine_config.clone(),
        worktree: args.launch.cohort.worktree.as_deref(),
        existing: args.launch.cohort.existing,
        cwd: args.launch.cwd.as_deref(),
        under_fire: fire.is_some(),
        caller_repo: false,
    })?;

    let launch = args.launch;
    if matches!(launch.resume, Some(Some(_))) {
        let ctx = Ctx::entered(room.workspace.clone(), room.store.clone(), globals.mux);
        if let Some(name) = launch
            .cohort
            .worktree
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            rimz::worktree::parse_requested_name(name)?;
        }
        crate::cli::report_unknown_config_keys(&machine_config)?;
        let effective =
            rimz::config::effective::load(&machine_config, &ctx.workspace.project_root)?;
        let lane = launch
            .cohort
            .channel
            .as_deref()
            .map(rimz::ids::LaneName::dashed)
            .or_else(|| ctx.current_channel().as_deref().cloned());
        let resolved_snapshot = if launch.spec.is_some() && lane.is_some() {
            Some(ctx.cached_snapshot()?)
        } else {
            None
        };
        let print_warning = |warning: &rimz::harness::plan::LaunchFinalizeWarning| {
            if matches!(
                warning,
                rimz::harness::plan::LaunchFinalizeWarning::TierMoved { .. }
            ) {
                return Ok(());
            }
            writeln!(render::err(), "{warning}")
        };
        let finalized = resolve_finalized_layout(
            resolved_snapshot.as_ref(),
            &machine_config,
            &effective,
            rimz::config::effective::ProfileScope::Agents,
            launch.spec.as_deref(),
            launch.prompt(),
            &LaunchOverrideArgs::default(),
            launch.cohort.budget,
            launch.max_turns,
            lane.as_ref(),
            launch.name.is_some(),
            Some((ctx.store.runtime_paths(), ctx.store.paths())),
            if fire.as_ref().is_some_and(|fire| !fire.allows_repo()) {
                rimz::harness::plan::EmbeddedAdmission::Machine
            } else {
                rimz::harness::plan::EmbeddedAdmission::None
            },
            jiff::Timestamp::now(),
        )
        .inspect_err(|err| {
            if let Some(err) = err.downcast_ref::<rimz::harness::plan::LaunchFinalizeError>() {
                for warning in err.warnings() {
                    let _ = print_warning(warning);
                }
            }
        })?;
        for warning in &finalized.warnings {
            print_warning(warning)?;
        }
        return super::resume::resume_provider(
            &launch,
            &finalized.resolved.layout,
            finalized.resolved.team_name.as_deref(),
            &ctx,
            globals,
        )
        .map(|_| ());
    }
    let layout = build_layout_launch(launch, fire, history_origin)?;
    let mut interaction = LaunchInteraction::take();
    let outcome = rimz::launcher::launch_layout(&room, layout, allow_in_place, &mut interaction)
        .inspect_err(|err| interaction.send_refusal_if_any(err))?;
    finish_layout_outcome(outcome, &room.store, &mut interaction)
}

fn finish_layout_outcome(
    outcome: rimz::launcher::LaunchOutcome,
    store: &rimz::Store,
    interaction: &mut LaunchInteraction,
) -> Result<()> {
    match outcome {
        rimz::launcher::LaunchOutcome::Opened(launched) => {
            launched.write_receipt(&mut render::out(), store)?;
            launched.write_report_without_recipient(&mut render::err())?;
            let agent_id = (launched.identities.len() == 1)
                .then(|| launched.identities[0].agent_id.as_str().to_owned());
            interaction.send_receipt(
                &rimz::launcher::answer_channel::LaunchReceipt::StartedFresh { agent_id },
            );
        }
        rimz::launcher::LaunchOutcome::Declined => return Err(declined_exit_error()),
        rimz::launcher::LaunchOutcome::Existing { .. } => {
            if !interaction.receipt_sent() {
                interaction.send_receipt(
                    &rimz::launcher::answer_channel::LaunchReceipt::AlreadyLive { agent_id: None },
                );
            }
        }
        rimz::launcher::LaunchOutcome::BudgetExceeded { reason } => {
            return Err(budget_exceeded_exit_error(reason));
        }
    }
    Ok(())
}

fn build_layout_launch(
    mut launch: AgentLaunchArgs,
    fire: Option<rimz::harness::loop_task::FireEnv>,
    history_origin: Option<rimz::launch_history::LaunchOrigin>,
) -> Result<rimz::launcher::LayoutLaunch> {
    let call = call_options(&launch)?;
    let prompt = launch.take_prompt();
    let ask = if launch.cohort.continue_cohort {
        rimz::launcher::LayoutAsk::Continue {
            spec: launch.spec.take(),
            overrides: typed_overrides(&launch.overrides)?,
            max_turns: launch.max_turns,
        }
    } else if launch.resume.is_some() {
        rimz::launcher::LayoutAsk::Picker {
            spec: launch.spec.take(),
            overrides: typed_overrides(&launch.overrides)?,
            max_turns: launch.max_turns,
        }
    } else {
        let mode = interactive_permission_mode_from_flags(
            launch.overrides.ask,
            launch.overrides.auto_approve,
            launch.overrides.yolo,
        )?;
        let fast = launch.overrides.fast_override();
        let seat =
            rimz::harness::seat::SeatRequest::from_choices(rimz::harness::seat::SeatChoices {
                profile: launch.spec.take(),
                harness: launch.overrides.harness,
                model: launch.overrides.model,
                tier: launch.overrides.tier,
                effort: launch.overrides.effort,
                account: launch.overrides.account,
                mode,
                isolation: launch.overrides.isolation,
                budget: None,
                timeout: None,
                max_turns: launch.max_turns,
                fast,
            })?;
        rimz::launcher::LayoutAsk::fresh(
            seat,
            rimz::harness::seat::LaunchKnobs {
                auto_compact: None,
                system_prompt_file: launch.overrides.system_prompt_file,
                append_system_prompt_files: launch.overrides.append_system_prompt_files,
                passthrough: launch.overrides.passthrough,
            },
        )
    };
    Ok(rimz::launcher::LayoutLaunch {
        ask,
        prompt,
        name: launch.name.take(),
        cwd: launch.cwd.take(),
        cohort: rimz::launcher::CohortRequest {
            worktree: launch.cohort.worktree,
            from_trunk: launch.from_trunk,
            channel: launch.cohort.channel,
            description: launch.cohort.description,
            budget: launch.cohort.budget,
            existing: launch.cohort.existing,
            bg: launch.cohort.bg,
            new_tab: launch.cohort.new_tab,
        },
        new_pane: launch.new_pane,
        teams_scene: launch.teams_scene,
        report: launch.cohort.report,
        report_to: rimz::agents::ReportTo::resolve(launch.cohort.report, fire.is_some(), false),
        loop_task: fire
            .as_ref()
            .map(|fire| fire.task.clone())
            .filter(|task| !task.is_empty()),
        loop_booked_by: fire
            .as_ref()
            .map(|fire| fire.booked_by.clone())
            .unwrap_or_default(),
        loop_on: fire.as_ref().and_then(|fire| fire.on),
        loop_booked_tier: fire.as_ref().and_then(|fire| fire.booked_tier),
        loop_fire: fire.map(|fire| fire.fire),
        subagent_profile: launch.subagent_profile,
        one_seat: call.as_ref().is_some_and(|call| {
            call.schema.is_some() || matches!(call.stay, rimz::harness::block::Stay::Rest(_))
        }),
        call,
        history_origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use rimz::agents::PermissionMode;
    use rimz::config::Isolation;
    use rimz::harness::budget::BudgetSpec;
    use rimz::harness::seat::{LaunchKnobs, SeatRequest};
    use rimz::launcher::LayoutAsk;
    use std::path::PathBuf;
    use std::time::Duration;

    #[derive(Parser)]
    struct AgentsHarness {
        #[command(flatten)]
        args: AgentsArgs,
    }

    fn parse_agents(argv: &[&str]) -> AgentsArgs {
        AgentsHarness::try_parse_from(argv)
            .expect("parse agents")
            .args
    }

    #[test]
    fn build_layout_launch_builds_fresh_seat_requests_and_skips_continue_and_picker() {
        let layout_args = parse_agents(&[
            "rimz",
            "coder",
            "ship",
            "--harness",
            "claude",
            "--tier",
            "senior",
            "--effort",
            " high ",
            "--account",
            "work",
            "--yolo",
            "--isolation",
            "sandbox",
            "--fast",
            "--budget",
            "5",
            "--timeout",
            "10m",
            "--system-prompt-file",
            "/tmp/sys.md",
            "--append-system-prompt-file",
            "/tmp/app.md",
            "--",
            "--extra",
        ]);
        let layout = build_layout_launch(layout_args.launch, None, None).unwrap();
        let LayoutAsk::Fresh { seat, knobs } = layout.ask else {
            panic!("expected fresh layout ask");
        };
        assert_eq!(
            seat,
            SeatRequest {
                profile: Some("coder".to_owned()),
                harness: Some(rimz::agents::resolve_harness("claude").unwrap()),
                model: Some("senior".to_owned()),
                effort: Some("high".to_owned()),
                account: Some("work".parse().unwrap()),
                mode: Some(PermissionMode::Yolo),
                isolation: Some(Isolation::Sandbox),
                budget: None,
                timeout: None,
                max_turns: None,
                fast: Some(true),
            }
        );
        assert_eq!(
            knobs,
            LaunchKnobs {
                auto_compact: None,
                system_prompt_file: Some(PathBuf::from("/tmp/sys.md")),
                append_system_prompt_files: vec![PathBuf::from("/tmp/app.md")],
                passthrough: vec!["--extra".to_owned()],
            }
        );
        assert_eq!(
            layout.cohort.budget,
            Some("5".parse::<BudgetSpec>().unwrap())
        );

        let tier_in_model = parse_agents(&["rimz", "coder", "--model", "senior"]);
        let Err(err) = build_layout_launch(tier_in_model.launch, None, None) else {
            panic!("expected --model senior refusal");
        };
        assert!(err.to_string().contains("use `--tier senior`"), "{err}");

        let Err(droid_err) = build_layout_launch(
            parse_agents(&["rimz", "coder", "--harness", "droid", "--model", "senior"]).launch,
            None,
            None,
        ) else {
            panic!("expected droid --model refusal");
        };
        assert!(
            matches!(
                droid_err
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<rimz::harness::seat::SeatRequestError>()),
                Some(rimz::harness::seat::SeatRequestError::Harness(
                    rimz::config::HarnessRefusal::NoModelSupport { .. }
                ))
            ),
            "{droid_err:#}"
        );

        let create = rimz::address::create_mention("@codex", None, None)
            .unwrap()
            .unwrap();
        let create_args = create_launch_args(
            create,
            "@codex",
            None,
            None,
            &crate::cli::CurrentChannel::Unscoped,
            "hello",
        );
        let create_layout = build_layout_launch(create_args.launch, None, None).unwrap();
        let LayoutAsk::Fresh { seat, knobs } = create_layout.ask else {
            panic!("expected fresh layout ask for message --create");
        };
        assert_eq!(seat, SeatRequest::for_profile("codex"));
        assert_eq!(knobs, LaunchKnobs::default());

        let teams_launch = AgentLaunchArgs {
            spec: Some("peer".to_owned()),
            teams_scene: true,
            cohort: CohortLaunchArgs {
                worktree: Some("feat".to_owned()),
                budget: Some("5".parse::<BudgetSpec>().unwrap()),
                ..Default::default()
            },
            overrides: LaunchOverrideArgs {
                isolation: Some(Isolation::Sandbox),
                ..Default::default()
            },
            timeout: Some(Duration::from_secs(15 * 60)),
            ..Default::default()
        }
        .with_prompt(Some("ship it".to_owned()));
        let teams_layout = build_layout_launch(teams_launch, None, None).unwrap();
        let LayoutAsk::Fresh { seat, knobs } = teams_layout.ask else {
            panic!("expected fresh layout ask for teams launch");
        };
        assert_eq!(
            seat,
            SeatRequest {
                profile: Some("peer".to_owned()),
                isolation: Some(Isolation::Sandbox),
                ..Default::default()
            }
        );
        assert_eq!(knobs, LaunchKnobs::default());
        assert_eq!(
            teams_layout.cohort.budget,
            Some("5".parse::<BudgetSpec>().unwrap())
        );
        assert_eq!(teams_layout.cohort.worktree.as_deref(), Some("feat"));
        assert_eq!(
            teams_layout.call.and_then(|call| call.timeout),
            Some(Duration::from_secs(15 * 60))
        );

        for (argv, expected) in [
            (
                &[
                    "rimz",
                    "brainstormer",
                    "--model",
                    "neon",
                    "--effort",
                    "xhigh",
                    "-w",
                    "feature",
                ][..],
                SeatRequest {
                    profile: Some("brainstormer".to_owned()),
                    model: Some("neon".to_owned()),
                    effort: Some("xhigh".to_owned()),
                    ..Default::default()
                },
            ),
            (
                &["rimz", "brainstormer", "--tier", "junior", "-w", "feature"][..],
                SeatRequest {
                    profile: Some("brainstormer".to_owned()),
                    model: Some("junior".to_owned()),
                    ..Default::default()
                },
            ),
        ] {
            let layout = build_layout_launch(parse_agents(argv).launch, None, None).unwrap();
            let LayoutAsk::Fresh { seat, .. } = layout.ask else {
                panic!("palette argv must build a fresh layout ask");
            };
            assert_eq!(seat, expected);
        }

        for harness in ["droid", "claude"] {
            let cont_args = parse_agents(&["rimz", harness, "--continue", "--harness", harness]);
            validate_resume_inputs(&cont_args.launch).expect("continue --harness validates");
            let cont_layout = build_layout_launch(cont_args.launch, None, None)
                .expect("continue --harness builds no SeatRequest and skips check_pin");
            let LayoutAsk::Continue {
                spec,
                overrides,
                max_turns,
            } = cont_layout.ask
            else {
                panic!("expected continue ask for {harness}");
            };
            assert_eq!(spec.as_deref(), Some(harness));
            assert_eq!(
                overrides.harness.map(rimz::agents::Runtime::name),
                Some(harness)
            );
            assert_eq!(max_turns, None);
        }

        let picker_args = parse_agents(&["rimz", "claude", "--resume"]);
        let picker_layout = build_layout_launch(picker_args.launch, None, None).unwrap();
        assert!(matches!(
            picker_layout.ask,
            LayoutAsk::Picker { ref spec, .. } if spec.as_deref() == Some("claude")
        ));
    }

    #[test]
    fn finish_layout_outcome_reports_budget_exceeded_with_exit_code_125_and_no_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace_id = rimz::ids::WorkspaceId::from_project_root(tmp.path());
        let state = rimz::StatePaths::under(workspace_id, &tmp.path().join("state")).unwrap();
        let runtime = rimz::RuntimePaths::for_state(&state).unwrap();
        let store = rimz::Store::open(state, runtime).unwrap();
        let mut interaction = LaunchInteraction::take();
        let reason =
            "fleet budget exhausted ($12.34/$10.00/day); use `rimz budget` to raise or clear it"
                .to_owned();

        let err = finish_layout_outcome(
            rimz::launcher::LaunchOutcome::BudgetExceeded {
                reason: reason.clone(),
            },
            &store,
            &mut interaction,
        )
        .expect_err("BudgetExceeded must return an error instead of exiting 0");

        assert!(
            !interaction.receipt_sent(),
            "BudgetExceeded must not emit a launch receipt"
        );
        let mapped = crate::cli::render::launch_suggestions::agents_error(
            super::super::in_flag_terms(err, "--timeout"),
            false,
        );
        let exit_err = mapped
            .downcast_ref::<crate::cli::ExitCodeError>()
            .expect("BudgetExceeded must carry ExitCodeError");
        assert_eq!(
            exit_err.code,
            rimz::store::run::RunStatus::BudgetExceeded.exit_code()
        );
        assert_eq!(exit_err.message, reason);
        assert!(
            mapped.downcast_ref::<render::AlreadyReported>().is_none(),
            "BudgetExceeded error must remain reportable to stderr"
        );
    }
}
