//! `subagent`: the job of `rimz subagents <profile> <prompt>`, launched through the one
//! background launch the command goes through.

use super::Tools;
use super::notices::{CollectedNotices, with_warnings};
use super::room::Room;
use super::start::{Start, TaskKind};
use crate::harness::run::SupervisedRunRequest;
use crate::harness::seat::{SeatChoices, SeatRequest};
use crate::launcher::context::resolve_caller;
use crate::launcher::{BackgroundLaunchOutcome, RunCompletion, SupervisedContext};
use crate::mcp::catalog::SubagentArgs;
use crate::mcp::{Answer, Failure};

/// How a subagent's result reaches the agent that launched it.
const REPORT: &str = "a SUBAGENT_REPORT message to you once every subagent you have running \
                      settles; keep working or end your turn";

/// Launch the subagent in the caller's room. A call without `cwd` leaves the child's
/// directory to the launch, as the command does: the caller's own checkout, or the profile's
/// empty directory.
pub(super) fn launch(tools: &Tools, args: &SubagentArgs) -> Result<Answer, Failure> {
    let cwd = args
        .cwd
        .as_deref()
        .map(|cwd| tools.dir(Some(cwd)))
        .transpose()?;
    let room = Room::open(&tools.dir(None)?)?;
    if resolve_caller(&room.store)?.is_none() {
        return Err(Failure::new(
            "launching a subagent is only available to an agent RimZ can identify",
        )
        .with_hint("serve this tool to an agent RimZ launched in this room"));
    }
    let request = build_request(args, cwd)?;
    let context = SupervisedContext {
        root: Some(room.workspace.project_root.clone()),
        worktree_existing_command: None,
        machine: crate::config::MachineConfig::load_lenient(),
        mux: None,
        recovery: crate::room::AttendedRecovery::RequireExplicitReset,
        completion: RunCompletion::Detached,
    };
    let mut notices = CollectedNotices::default();
    let outcome = crate::launcher::launch_background(&request, context, None, &mut notices);
    let warnings = notices.into_lines();
    let failure = match outcome {
        Ok(BackgroundLaunchOutcome::Launched(child)) => {
            return Ok(Answer::data(&Start {
                warnings,
                ..Start::running(TaskKind::Subagent, &child.name, REPORT)
            }));
        }
        Ok(BackgroundLaunchOutcome::BudgetExceeded { reason }) => Failure::new(reason),
        Ok(BackgroundLaunchOutcome::Declined | BackgroundLaunchOutcome::Aborted) => Failure::new(
            "the launch was declined or found an open launch of the same name; nothing launched",
        )
        .with_hint("call `tasks` to see what you have running"),
        Err(err) => Failure::from(err),
    };
    Err(with_warnings(failure, warnings))
}

fn build_request(
    args: &SubagentArgs,
    cwd: Option<std::path::PathBuf>,
) -> Result<SupervisedRunRequest, Failure> {
    let harness = crate::agents::resolve_optional_harness(args.harness.as_deref())
        .map_err(|err| Failure::new(err.to_string()))?;
    let timeout = args
        .timeout
        .as_deref()
        .map(|raw| {
            crate::utils::time::parse_compact_duration(raw)
                .map_err(|err| Failure::new(format!("invalid timeout `{raw}`: {err}")))
        })
        .transpose()?;
    let seat = SeatRequest::from_choices(SeatChoices {
        profile: Some(args.profile.clone()),
        harness,
        model: args.model.clone(),
        effort: args.effort.clone(),
        timeout,
        ..Default::default()
    })
    .map_err(|err| Failure::from(anyhow::Error::from(err)))?;
    let mut request = SupervisedRunRequest::subagent(seat, args.prompt.clone());
    request.cwd = cwd;
    request.description.clone_from(&args.description);
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_subagent_builds_seat_request_and_refuses_tier_in_model() {
        let make = |harness: Option<&str>, model: Option<&str>| SubagentArgs {
            profile: "scout".to_owned(),
            prompt: "check".to_owned(),
            description: Some("audit".to_owned()),
            cwd: None,
            timeout: Some("10m".to_owned()),
            harness: harness.map(str::to_owned),
            model: model.map(str::to_owned),
            effort: Some(" low ".to_owned()),
        };
        let request = build_request(&make(Some("claude"), Some(" sonnet ")), None).unwrap();
        assert_eq!(
            request.seat,
            SeatRequest {
                profile: Some("scout".to_owned()),
                harness: Some(crate::agents::resolve_harness("claude").unwrap()),
                model: Some("sonnet".to_owned()),
                effort: Some("low".to_owned()),
                timeout: Some(std::time::Duration::from_secs(10 * 60)),
                ..Default::default()
            }
        );

        let tier_err = build_request(&make(Some("claude"), Some("senior")), None).unwrap_err();
        assert!(
            tier_err.error.contains("use `--tier senior`"),
            "{}",
            tier_err.error
        );

        let droid_err = build_request(&make(Some("droid"), Some("senior")), None).unwrap_err();
        assert!(droid_err.error.contains("droid"), "{}", droid_err.error);
    }
}
