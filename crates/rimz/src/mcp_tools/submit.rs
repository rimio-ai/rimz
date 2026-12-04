//! `submit`: hand in the answer an `agent` call's `schema` asked the calling agent for.

use jiff::Timestamp;
use serde::Serialize;

use super::Tools;
use super::room::Room;
use crate::harness::ancestry::resolve_calling_agent;
use crate::harness::call::{self, SubmitErr};
use crate::mcp::catalog::SubmitArgs;
use crate::mcp::{Answer, Failure};

/// What `submit` answers: the answer is stored, and whether it replaced an earlier one.
#[derive(Serialize)]
struct Receipt {
    stored: bool,
    replaced: bool,
}

/// Store the calling agent's answer on its own launch's call record. The caller is the agent's
/// own row, so a child of that agent cannot answer for it.
pub(super) fn submit(tools: &Tools, args: &SubmitArgs) -> Result<Answer, Failure> {
    let outside = || {
        Failure::new(
            "caller is not an agent RimZ launched, so this session takes no submitted answer: end \
             your turn with your answer as your last message",
        )
    };
    let room = Room::open(&tools.start_dir)?;
    let snapshot = room.store.snapshot().map_err(anyhow::Error::from)?;
    let agent = resolve_calling_agent(&snapshot.agents).map_err(|_| outside())?;
    let launch_id = agent.launch_id.as_ref().ok_or_else(outside)?;
    let replaced = call::submit(
        room.store.paths(),
        launch_id,
        args.answer.clone(),
        Timestamp::now(),
    )
    .map_err(|error| match error {
        SubmitErr::NoSchema | SubmitErr::Misfit(_) | SubmitErr::InvalidSchema(_) => {
            Failure::new(error.to_string())
        }
        SubmitErr::Store(error) => Failure::from(anyhow::Error::from(error)),
    })?;
    Ok(Answer::data(&Receipt {
        stored: true,
        replaced,
    }))
}
