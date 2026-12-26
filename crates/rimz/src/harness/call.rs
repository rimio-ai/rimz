//! What an `agent` or `team` call asks of its launch beyond opening it: the answer an agent's
//! `schema` asks for, handed in with the `submit` tool or `rimz submit`, the stop at the call's
//! `timeout`, and the close a rest stay books at its first turn end. The record is `store::call`'s,
//! keyed by the launch, so a workflow run's step reads and writes the same record as a tool call's
//! launch.

use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;

use crate::Store;
use crate::disk::paths::StatePaths;
use crate::harness::block::{Schema, Stay};
use crate::harness::launch::ReminderSection;
use crate::ids::{AgentSessionId, MessageId, RunId};
use crate::store::call::{CallRecord, CallStoreErr, HandedAnswer, Seat};
use crate::store::message::{DeliveryGate, MessageRecord, MessageSender};

/// What a call asks of its launch beyond the launch itself.
#[derive(Clone, Debug)]
pub struct CallSpec {
    pub stay: Stay,
    pub schema: Option<Schema>,
    pub timeout: Option<Duration>,
}

impl CallSpec {
    /// The launch reminder section that tells the agent its schema and how to hand in the answer.
    pub(crate) fn reminder(&self) -> Option<ReminderSection> {
        self.schema
            .as_ref()
            .map(crate::harness::launch_reminders::answer_section)
    }

    /// Whether the call asks anything a call record keeps: a schema, a timeout, or a rest.
    pub(crate) fn asks(&self) -> bool {
        self.schema.is_some() || self.timeout.is_some() || self.stay.rest().is_some()
    }

    /// Publish the call record of the launch that opened `seats`, its leader first, when the call
    /// `asks` anything; a call that asks nothing keeps none.
    pub(crate) fn publish(
        &self,
        paths: &StatePaths,
        seats: Vec<Seat>,
        now: Timestamp,
    ) -> Result<(), CallStoreErr> {
        let rest = self.stay.rest();
        if !self.asks() {
            return Ok(());
        }
        let Some(leader) = seats.first() else {
            return Ok(());
        };
        crate::store::call::create(
            paths,
            &CallRecord {
                launch_id: leader.launch_id.clone(),
                seats,
                stay: self.stay != Stay::TurnEnd,
                rest_secs: rest.map(|rest| rest.as_secs()),
                rest_booked_at: None,
                answer_type: self
                    .schema
                    .as_ref()
                    .map(|schema| schema.as_str().to_owned()),
                created_at: now,
                deadline: self.timeout.map(|timeout| now + timeout),
                answer: None,
                asked: None,
                timed_out_at: None,
            },
        )
    }
}

/// Why a launch cannot open the one agent seat its call needs, in the `agent` tool's terms;
/// `rimz agents` words each in its own flag's.
#[derive(Debug, thiserror::Error)]
pub enum SeatRefusal {
    #[error("`{spec}` is a layout of several seats; `agent` launches one")]
    Layout { spec: String },
    #[error("`{spec}` runs no agent; `agent` launches one")]
    NoAgent { spec: String },
    #[error("`{spec}` is a team; launch it with `team`")]
    Team { spec: String },
    #[error(
        "`{spec}` is not an agent profile; pass a configured profile, a provider kind, or a team \
         role"
    )]
    NotAgentProfile { spec: String },
    #[error(
        "`{spec}` is a seat of team `{team}`; with `stay: false` `agent` runs one agent outside \
         any team, so launch it with `stay: true` or launch the team with `team`"
    )]
    TeamSeat { spec: String, team: String },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum BookRestErr {
    #[error(transparent)]
    Call(#[from] CallStoreErr),
    #[error(transparent)]
    IdleStop(#[from] crate::store::idle_stop::IdleStopErr),
}

/// Book the close of `agent`'s rest stay at the end of its turn at `turn_ended_at`: the first
/// turn end claims the rest once on the launch's call record, then books the stop `rimz agents
/// stop --when-idle` books, requested at that turn end, unless a close the user or the agent
/// booked during that turn stands. Returns the rest it booked, in seconds; none for a launch with
/// no rest, whose rest an earlier turn end claimed, so a close a typed prompt withdrew is never
/// booked again, or whose own booked close stands.
pub(crate) fn book_rest(
    paths: &StatePaths,
    agent: &crate::agents::AgentState,
    turn_ended_at: Timestamp,
) -> Result<Option<u64>, BookRestErr> {
    let launch_id = agent.launch_key();
    let unbooked = |call: &CallRecord| call.rest_secs.filter(|_| call.rest_booked_at.is_none());
    if crate::store::call::load(paths, launch_id)?
        .as_ref()
        .and_then(unbooked)
        .is_none()
    {
        return Ok(None);
    }
    let claimed = crate::store::call::update(paths, launch_id, |call| {
        let rest = unbooked(call)?;
        call.rest_booked_at = Some(turn_ended_at);
        Some(rest)
    })?;
    let Some((_, after_secs)) = claimed else {
        return Ok(None);
    };
    let armed = crate::store::idle_stop::arm_unless_pending(
        paths,
        crate::store::idle_stop::IdleStopRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            stop: crate::agents::IdleStop {
                after_secs,
                requested_at: turn_ended_at,
                requested_by: None,
            },
        },
    )?;
    Ok(armed.then_some(after_secs))
}

#[derive(Debug, thiserror::Error)]
pub enum SubmitErr {
    #[error(
        "this launch was given no `schema`, so it takes no answer: end your turn with your answer \
         as your last message"
    )]
    NoSchema,
    #[error("the answer does not fit its schema: {0}; nothing was stored")]
    Misfit(String),
    #[error("the launch's stored schema is invalid: {0}; nothing was stored")]
    InvalidSchema(String),
    #[error(transparent)]
    Store(#[from] CallStoreErr),
}

/// Hand in `value` as the answer of launch `launch_id`: stored once it fits the launch's schema,
/// in place of an earlier answer, returning whether it replaced one; refused with nothing stored
/// otherwise.
pub fn submit(
    paths: &StatePaths,
    launch_id: &AgentSessionId,
    value: Value,
    now: Timestamp,
) -> Result<bool, SubmitErr> {
    let raw = crate::store::call::load(paths, launch_id)?
        .and_then(|record| record.answer_type)
        .ok_or(SubmitErr::NoSchema)?;
    let schema = Schema::parse(&raw).map_err(SubmitErr::InvalidSchema)?;
    if let Some(reason) = schema.answer_misfit(&value) {
        return Err(SubmitErr::Misfit(reason));
    }
    let stored = crate::store::call::update(paths, launch_id, |record| {
        let replaced = record.answer.is_some();
        record.answer = Some(HandedAnswer {
            value: value.clone(),
            at: now,
        });
        Some(replaced)
    })?;
    stored
        .map(|(_, replaced)| replaced)
        .ok_or(SubmitErr::NoSchema)
}

/// The JSON text of the answer launch `launch_id` handed in from `since` to `until`: the
/// response of the turn that started and ended then, in place of its last message. An answer
/// handed in after the turn ended is a later turn's, which a late turn end never takes.
pub(super) fn handed_answer(
    paths: &StatePaths,
    launch_id: &AgentSessionId,
    since: Timestamp,
    until: Timestamp,
) -> Option<String> {
    let record = crate::store::call::load(paths, launch_id)
        .inspect_err(|error| tracing::warn!(%launch_id, %error, "could not read a call record"))
        .ok()??;
    let answer = record
        .answer
        .filter(|answer| since <= answer.at && answer.at <= until)?;
    serde_json::to_string_pretty(&answer.value).ok()
}

/// Queue the one notice that tells the agent of run `run_id`, parked at a clean turn end on the
/// answer it owes, how to hand it in: a System notice into its pane, gated on its rest and linked
/// to the run, so a run that ended first withdraws it. A run parked on anything else (its own
/// shell, its subagents) is woken by that and told nothing. The notice's id is stored before it
/// is queued, so a later turn end queues a notice the first never queued (a queue error, a stop
/// between the two writes) under that id, which `queue_message_once` keeps to one.
pub(crate) fn queue_answer_notice(
    store: &Store,
    session_name: &str,
    run_id: &RunId,
) -> crate::store::Result<()> {
    let Ok(run) = crate::harness::run::load(store.paths(), run_id) else {
        return Ok(());
    };
    let (Some(launch_id), Some(agent_id)) = (run.launch_id.as_ref(), run.agent_id.as_ref()) else {
        return Ok(());
    };
    if run.status.is_terminal() || run.parked_at.is_none() {
        return Ok(());
    }
    let Some(call) =
        crate::store::call::load(store.paths(), launch_id)?.filter(CallRecord::owes_answer)
    else {
        return Ok(());
    };
    if crate::harness::owed::owed_wake(store, &run.kind, agent_id)?
        != Some(crate::harness::owed::OwedWake::Answer)
    {
        return Ok(());
    }
    let snapshot = store.snapshot_cached()?;
    let Some(row) =
        crate::harness::owed::resolve_agent(store, &snapshot.agents, &run.kind, agent_id)?
    else {
        return Ok(());
    };
    let message_id = match call.asked {
        Some(id) => id,
        None => {
            let asked = crate::store::call::update(store.paths(), launch_id, |call| {
                (call.owes_answer() && call.asked.is_none()).then(|| {
                    let id = MessageId::new();
                    call.asked = Some(id.clone());
                    id
                })
            })?;
            let Some((_, id)) = asked else {
                return Ok(());
            };
            id
        }
    };
    let mut notice = MessageRecord::new(
        run.workspace_id.clone(),
        &row,
        ANSWER_OWED.to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(row.lane_name())
    .with_sender(MessageSender::System)
    .with_about_run(Some(run_id.clone()));
    notice.message_id = message_id;
    store.queue_message_once(&notice, session_name)
}

/// Queue run `run_id`'s owed-answer notice under the room's session name when a strand check
/// discovers a park now owes `Answer` with no notice queued yet (for example after an open raised
/// ask or queued prompt closed without starting a turn, or after a crash between stamping
/// `CallRecord::asked` and queueing the notice).
pub(super) fn requeue_answer_notice(store: &Store, run_id: &RunId) {
    let result = crate::workspace::record::read(&store.paths().workspace_record)
        .map_err(|error| error.to_string())
        .and_then(|room| {
            queue_answer_notice(store, &room.session_name, run_id)
                .map_err(|error| error.to_string())
        });
    if let Err(error) = result {
        tracing::warn!(%run_id, %error, "answer notice: could not queue the missing notice");
    }
}

const ANSWER_OWED: &str = "Your launcher has no answer for this task yet: your turn ended without \
submitting one. Hand in the answer as one JSON value that fits the schema in your launch reminder \
with the `submit` tool (or `rimz submit '<answer>'` if you do not have that tool), then end your \
turn. Your session stays open until a turn ends with the answer handed in.";

pub(super) fn deadline_due(call: &CallRecord, now: Timestamp) -> bool {
    call.timed_out_at.is_none() && call.deadline.is_some_and(|deadline| deadline <= now)
}

/// Claim the deadline's stop of launch `launch_id` at `now`, once: the record as claimed, or
/// none when it has no deadline, its deadline has not passed, or an earlier claim took it.
pub fn claim_timeout(
    paths: &StatePaths,
    launch_id: &AgentSessionId,
    now: Timestamp,
) -> Result<Option<CallRecord>, CallStoreErr> {
    Ok(crate::store::call::update(paths, launch_id, |call| {
        deadline_due(call, now).then(|| call.timed_out_at = Some(now))
    })?
    .map(|(call, ())| call))
}

/// The live rows of `call`'s seats: each seat's current row, when it still holds that seat's own
/// launch id and has not ended. A row that revived a seat under a new launch id is another
/// launch, which this call's deadline never stops.
pub fn live_seats<'a>(
    call: &CallRecord,
    agents: impl IntoIterator<Item = &'a crate::agents::AgentState> + Clone,
) -> Vec<&'a crate::agents::AgentState> {
    call.seats
        .iter()
        .filter_map(|seat| {
            crate::address::launch_row(agents.clone(), &seat.kind, &seat.launch_id)
                .filter(|row| row.launch_key() == &seat.launch_id && row.ended_at.is_none())
        })
        .collect()
}

/// The failure a timed-out launch's report and `join` read: the timeout that stopped it.
pub fn timeout_failure(call: &CallRecord) -> String {
    let timeout = call
        .deadline
        .map(|deadline| deadline.duration_since(call.created_at).as_secs().max(0) as u64)
        .unwrap_or_default();
    format!(
        "its {} timeout stopped it",
        crate::theme::fmt::format_compact_duration(timeout)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> (tempfile::TempDir, StatePaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
        std::fs::create_dir_all(&paths.calls_dir).unwrap();
        (dir, paths)
    }

    fn record(launch_id: &AgentSessionId, now: Timestamp) -> CallRecord {
        CallRecord {
            launch_id: launch_id.clone(),
            seats: Vec::new(),
            stay: false,
            answer_type: Some("{ verdict: any }".to_owned()),
            created_at: now,
            deadline: Some(now + Duration::from_secs(1800)),
            answer: None,
            asked: None,
            timed_out_at: None,
            rest_secs: None,
            rest_booked_at: None,
        }
    }

    fn owes_answer(paths: &StatePaths, launch: &AgentSessionId) -> bool {
        crate::store::call::load(paths, launch)
            .unwrap()
            .is_some_and(|record| record.owes_answer())
    }

    #[test]
    fn a_fitting_answer_is_stored_and_a_misfit_or_schemaless_one_is_refused() {
        let (_dir, paths) = room();
        let launch: AgentSessionId = "launch-task".into();
        let now = Timestamp::now();
        let bare: AgentSessionId = "launch-bare".into();
        assert!(matches!(
            submit(&paths, &bare, serde_json::json!({}), now),
            Err(SubmitErr::NoSchema)
        ));
        crate::store::call::create(&paths, &record(&launch, now)).unwrap();
        assert!(owes_answer(&paths, &launch));

        let misfit = submit(&paths, &launch, serde_json::json!({"note": 1}), now).unwrap_err();
        assert_eq!(
            misfit.to_string(),
            "the answer does not fit its schema: `answer` lacks the required `verdict`; \
             nothing was stored"
        );
        let later = now + Duration::from_secs(1);
        assert_eq!(
            handed_answer(&paths, &launch, now, later),
            None,
            "a refusal stores nothing"
        );
        assert!(owes_answer(&paths, &launch));

        let first = submit(&paths, &launch, serde_json::json!({"verdict": "ok"}), now).unwrap();
        assert!(!first, "first submission does not replace");
        assert_eq!(
            handed_answer(&paths, &launch, now, later).as_deref(),
            Some("{\n  \"verdict\": \"ok\"\n}")
        );
        assert_eq!(
            handed_answer(&paths, &launch, later, later),
            None,
            "an answer from before the turn is not its response"
        );
        assert_eq!(
            handed_answer(
                &paths,
                &launch,
                now - Duration::from_secs(1),
                now - Duration::from_secs(1)
            ),
            None,
            "an answer from after the turn ended is a later turn's"
        );
        assert!(!owes_answer(&paths, &launch));

        let misfit_after =
            submit(&paths, &launch, serde_json::json!({"note": 2}), later).unwrap_err();
        assert!(
            matches!(misfit_after, SubmitErr::Misfit(_)),
            "{misfit_after}"
        );
        assert_eq!(
            handed_answer(&paths, &launch, now, later).as_deref(),
            Some("{\n  \"verdict\": \"ok\"\n}"),
            "a misfit after an earlier answer leaves the earlier answer stored"
        );
        let second = submit(
            &paths,
            &launch,
            serde_json::json!({"verdict": "revised"}),
            later,
        )
        .unwrap();
        assert!(second, "second submission replaces the earlier one");
        assert_eq!(
            handed_answer(&paths, &launch, now, later).as_deref(),
            Some("{\n  \"verdict\": \"revised\"\n}")
        );
    }

    #[test]
    fn a_deadline_is_claimed_once_and_only_once_it_has_passed() {
        let (_dir, paths) = room();
        let launch: AgentSessionId = "launch-timed".into();
        let now = Timestamp::now();
        crate::store::call::create(&paths, &record(&launch, now)).unwrap();
        assert!(claim_timeout(&paths, &launch, now).unwrap().is_none());
        let due = now + Duration::from_secs(1800);
        let claimed = claim_timeout(&paths, &launch, due)
            .unwrap()
            .expect("the claim");
        assert_eq!(claimed.timed_out_at, Some(due));
        assert_eq!(timeout_failure(&claimed), "its 30m timeout stopped it");
        assert!(claim_timeout(&paths, &launch, due).unwrap().is_none());
        assert!(
            !owes_answer(&paths, &launch),
            "a stopped launch owes nothing"
        );
    }

    #[test]
    fn a_rest_stay_records_its_rest_and_a_record_without_one_still_parses() {
        let (_dir, paths) = room();
        let now = Timestamp::now();
        let seat = |launch_id: &str| Seat {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            launch_id: launch_id.into(),
        };
        let rest = CallSpec {
            stay: Stay::Rest(Duration::from_secs(600)),
            schema: None,
            timeout: None,
        };
        rest.publish(&paths, vec![seat("launch-rest")], now)
            .unwrap();
        let record = crate::store::call::load(&paths, &"launch-rest".into())
            .unwrap()
            .expect("a rest is published");
        assert!(record.stay && record.rest_secs == Some(600) && record.rest_booked_at.is_none());
        let bare = CallSpec {
            stay: Stay::TurnEnd,
            ..rest
        };
        bare.publish(&paths, vec![seat("launch-bare")], now)
            .unwrap();
        assert!(
            crate::store::call::load(&paths, &"launch-bare".into())
                .unwrap()
                .is_none()
        );
        std::fs::write(
            paths.calls_dir.join("launch-old.json"),
            br#"{"launch_id":"launch-old","seats":[],"stay":false,"created_at":"2026-11-28T00:00:00Z"}"#,
        )
        .unwrap();
        let old = crate::store::call::load(&paths, &"launch-old".into())
            .unwrap()
            .expect("a record from before rests");
        assert!(!old.stay && old.rest_secs.is_none() && old.rest_booked_at.is_none());
    }

    #[test]
    fn an_unreadable_record_is_skipped_by_the_listing() {
        let (_dir, paths) = room();
        let launch: AgentSessionId = "launch-listed".into();
        crate::store::call::create(&paths, &record(&launch, Timestamp::now())).unwrap();
        std::fs::write(paths.calls_dir.join("launch-torn.json"), b"{\"launch_id\":").unwrap();
        let listed: Vec<_> = crate::store::call::list(&paths)
            .unwrap()
            .into_iter()
            .map(|call| call.launch_id)
            .collect();
        assert_eq!(listed, [launch]);
    }

    #[test]
    fn queue_answer_notice_queues_and_stamps_asked_when_runtime_row_is_missing() {
        use crate::agents::{AgentLifecycleObservation, LifecycleSignal, PermissionMode};
        use crate::ids::AgentKind;
        use crate::store::message::HarnessNotice;
        use crate::store::run::{ParkCause, RunRecord, RunStatus};
        use crate::store::writer::AgentLifecycleIntent;
        use crate::{RuntimePaths, WorkspaceResolver};

        let setup = |with_wait_notice: bool| {
            let dir = tempfile::tempdir().unwrap();
            let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
            let state = StatePaths::for_project_root(dir.path()).unwrap();
            let runtime = RuntimePaths::for_state(&state).unwrap();
            let store = Store::open(state, runtime).unwrap();
            store.record_workspace(&workspace).unwrap();
            std::fs::create_dir_all(&store.paths().calls_dir).unwrap();

            let kind = AgentKind::new_unchecked("antigravity");
            let launch_id = AgentSessionId::from("launch_hidden_call");
            let session_id = AgentSessionId::from("hidden-call-session");
            let pane = crate::ids::PaneId::parse("tmux:%1").unwrap();
            let mut run = RunRecord::new(
                store.paths().workspace_id.clone(),
                kind.clone(),
                PermissionMode::Auto,
                "return verdict".to_owned(),
                dir.path().to_owned(),
            );
            run.status = RunStatus::Running;
            run.launch_id = Some(launch_id.clone());
            run.agent_id = Some(session_id.clone());
            crate::harness::run::create(store.paths(), &run).unwrap();

            let identity = crate::store::writer::AgentLaunchIdentity {
                kind: kind.clone(),
                agent_id: launch_id.clone(),
                launch_id: None,
                name: "hidden".to_owned(),
                name_explicit: false,
                launch: crate::agents::LaunchParams::default(),
                run_id: Some(run.run_id.clone()),
                prompt: None,
            };
            store
                .bind_agent_launch(&identity, "call-test", dir.path(), &pane, None)
                .unwrap();
            let mut registered = AgentLifecycleObservation::new(
                Some(session_id.clone()),
                LifecycleSignal::Registered,
            );
            registered.agent_name = Some("hidden".to_owned());
            registered.launch_id = Some(launch_id.clone());
            registered.pane_id = Some(pane);
            registered.runtime_owner = Some(crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                session_id.as_str(),
                u32::MAX,
                None,
            ));
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "call-test",
                    agent_kind: kind.clone(),
                    event_name: "SessionStart",
                    observation: &registered,
                    spawned_subagents: &[],
                })
                .unwrap();
            assert!(
                crate::store::snapshot::find_agent(
                    &store.snapshot_cached().unwrap().agents,
                    kind.as_str(),
                    &session_id,
                )
                .is_none(),
                "precondition: dead owner hides row from runtime snapshot"
            );
            let audit_row = store
                .audit_rows()
                .unwrap()
                .find(kind.as_str(), &session_id)
                .cloned()
                .expect("precondition: audit rows retain hidden session");

            let call = CallRecord {
                deadline: None,
                ..record(&launch_id, Timestamp::now())
            };
            crate::store::call::create(store.paths(), &call).unwrap();

            if with_wait_notice {
                let wake = MessageRecord::new(
                    store.paths().workspace_id.clone(),
                    &audit_row,
                    "shell finished".to_owned(),
                    DeliveryGate::Any,
                )
                .with_sender(MessageSender::Harness {
                    notice: HarnessNotice::Wait,
                });
                store.queue_message(&wake, "call-test").unwrap();
            }

            let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
            let started = AgentLifecycleObservation::new(
                Some(session_id.clone()),
                LifecycleSignal::TurnStarted { turn_id: None },
            );
            assert!(
                crate::harness::run::settle_lifecycle(
                    &store,
                    &run.run_id,
                    adapter,
                    &started,
                    None,
                    None,
                )
                .unwrap()
                .is_none()
            );
            let ended = AgentLifecycleObservation::new(
                Some(session_id.clone()),
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
            );
            assert!(
                crate::harness::run::settle_lifecycle(
                    &store,
                    &run.run_id,
                    adapter,
                    &ended,
                    Some("forgot to call submit".to_owned()),
                    None,
                )
                .unwrap()
                .is_none(),
                "clean turn end must park rather than complete"
            );
            let parked = crate::harness::run::load(store.paths(), &run.run_id).unwrap();
            assert!(parked.parked_at.is_some(), "run must be parked: {parked:?}");
            (dir, store, kind, launch_id, session_id, run, parked)
        };

        // Parked on Answer alone with a missing runtime row: queues one System notice and stamps
        // call.asked.
        {
            let (_dir, store, kind, launch_id, session_id, run, parked) = setup(false);
            assert_eq!(parked.parked_on, Some(ParkCause::Wait));

            queue_answer_notice(&store, "call-test", &run.run_id).unwrap();
            queue_answer_notice(&store, "call-test", &run.run_id).unwrap();

            let stored_call = crate::store::call::load(store.paths(), &launch_id)
                .unwrap()
                .unwrap();
            let notices: Vec<_> = store
                .list_messages()
                .unwrap()
                .into_iter()
                .filter(|msg| msg.sender == MessageSender::System)
                .collect();
            assert!(
                stored_call.asked.is_some(),
                "call.asked must be stamped when runtime row is missing: {stored_call:?}"
            );
            assert_eq!(notices.len(), 1, "expected one System notice: {notices:?}");
            let notice = &notices[0];
            assert_eq!(Some(notice.message_id.clone()), stored_call.asked);
            assert_eq!(notice.kind, kind);
            assert_eq!(notice.agent_id, session_id);
            assert_eq!(notice.launch_id.as_ref(), Some(&launch_id));
            assert_eq!(notice.about_run.as_ref(), Some(&run.run_id));
            assert_eq!(notice.text, ANSWER_OWED);
        }

        // Parked on a higher-priority Wait notice too: queues no answer notice and leaves asked
        // unset.
        {
            let (_dir, store, _kind, launch_id, _session_id, run, parked) = setup(true);
            assert_eq!(parked.parked_on, Some(ParkCause::WakeInFlight));

            queue_answer_notice(&store, "call-test", &run.run_id).unwrap();

            let stored_call = crate::store::call::load(store.paths(), &launch_id)
                .unwrap()
                .unwrap();
            let notices: Vec<_> = store
                .list_messages()
                .unwrap()
                .into_iter()
                .filter(|msg| msg.sender == MessageSender::System)
                .collect();
            assert_eq!(stored_call.asked, None, "{stored_call:?}");
            assert!(notices.is_empty(), "{notices:?}");
        }
    }

    #[test]
    fn call_record_writes_retired_empty_schema_beside_answer_type_and_ignores_legacy_schema() {
        let (_dir, paths) = room();
        let now = Timestamp::now();
        let typed: AgentSessionId = "launch-typed".into();
        let raw_type = "{\n  // verdict\n  verdict: 'pass' | 'fail',\n}";
        let mut call = record(&typed, now);
        call.answer_type = Some(raw_type.to_owned());
        crate::store::call::create(&paths, &call).unwrap();

        let disk_json = |id: &AgentSessionId| -> Value {
            let bytes = std::fs::read(paths.calls_dir.join(format!("{id}.json"))).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        };
        let created = disk_json(&typed);
        assert_eq!(
            created.get("answer_type"),
            Some(&serde_json::json!(raw_type))
        );
        assert_eq!(created.get("schema"), Some(&serde_json::json!({})));

        submit(&paths, &typed, serde_json::json!({"verdict": "pass"}), now).unwrap();
        let updated = disk_json(&typed);
        assert_eq!(
            updated.get("answer_type"),
            Some(&serde_json::json!(raw_type))
        );
        assert_eq!(updated.get("schema"), Some(&serde_json::json!({})));

        let untyped: AgentSessionId = "launch-untyped".into();
        let mut bare = record(&untyped, now);
        bare.answer_type = None;
        crate::store::call::create(&paths, &bare).unwrap();
        let bare_json = disk_json(&untyped);
        assert_eq!(bare_json.get("answer_type"), None);
        assert_eq!(bare_json.get("schema"), None);
        claim_timeout(&paths, &untyped, now + Duration::from_secs(1800))
            .unwrap()
            .expect("untyped deadline claimed");
        let bare_updated = disk_json(&untyped);
        assert_eq!(bare_updated.get("answer_type"), None);
        assert_eq!(bare_updated.get("schema"), None);

        let legacy: AgentSessionId = "launch-legacy".into();
        std::fs::write(
            paths.calls_dir.join("launch-legacy.json"),
            br#"{"launch_id":"launch-legacy","seats":[],"stay":false,"schema":{"type":"object","required":["verdict"]},"created_at":"2026-11-28T00:00:00Z","deadline":"2026-11-28T00:30:00Z"}"#,
        )
        .unwrap();
        let loaded_legacy = crate::store::call::load(&paths, &legacy).unwrap().unwrap();
        assert_eq!(loaded_legacy.answer_type, None);
        assert!(!loaded_legacy.owes_answer());
        assert!(matches!(
            submit(&paths, &legacy, serde_json::json!({"verdict": "pass"}), now),
            Err(SubmitErr::NoSchema)
        ));
        let past_deadline: Timestamp = "2026-11-28T01:00:00Z".parse().unwrap();
        let claimed = claim_timeout(&paths, &legacy, past_deadline)
            .unwrap()
            .expect("legacy deadline claimed");
        assert_eq!(claimed.timed_out_at, Some(past_deadline));
        let rewritten_legacy = disk_json(&legacy);
        assert_eq!(
            rewritten_legacy.get("schema"),
            Some(&serde_json::json!({"type": "object", "required": ["verdict"]}))
        );
        assert_eq!(rewritten_legacy.get("answer_type"), None);
        assert!(rewritten_legacy.get("timed_out_at").is_some());

        let broken: AgentSessionId = "launch-broken".into();
        let mut bad = record(&broken, now);
        bad.answer_type = Some("not_a_type".to_owned());
        crate::store::call::create(&paths, &bad).unwrap();
        let err = submit(&paths, &broken, serde_json::json!("x"), now).unwrap_err();
        assert!(
            matches!(err, SubmitErr::InvalidSchema(_)),
            "expected InvalidSchema, got {err}"
        );
        assert_eq!(
            err.to_string(),
            "the launch's stored schema is invalid: line 1, column 1: unknown type `not_a_type`; \
             nothing was stored"
        );
    }
}
