//! Workflow run phrases shared by workflow and loop inspection.

use jiff::Timestamp;
use rimz::harness::workflow::{Definition, Target};
use rimz::store::workflow::{
    Asking, AttemptKind, Hold, LiveAttempt, ParkReason, RunRecord, RunState,
};

use super::render;

pub(super) use rimz::launcher::workflow_start::definition_dir;

pub(super) mod resolve;

pub(super) fn live_specs(
    state: &rimz::StatePaths,
    records: &[RunRecord],
) -> std::collections::BTreeMap<rimz::ids::WorkflowRunId, Definition> {
    records
        .iter()
        .filter(|record| !record.state.is_terminal())
        .filter_map(|record| {
            rimz::harness::workflow::load(&record.definition_dir(&state.workflow(&record.id)))
                .ok()
                .map(|spec| (record.id.clone(), spec))
        })
        .collect()
}

pub(super) fn with_you(record: &RunRecord) -> bool {
    record.state == RunState::Active
        && record
            .session_attempt()
            .is_some_and(|attempt| !attempt.lifecycle.is_turn() && attempt.run.is_some())
}

/// The ask the run's live agent attempt shows, with the attempt that shows it.
pub(super) fn asker(record: &RunRecord) -> Option<(&LiveAttempt, &Asking)> {
    record
        .live_attempts()
        .find_map(|attempt| Some((attempt, attempt.asking.as_ref()?)))
}

pub(super) fn asking(record: &RunRecord) -> Option<&Asking> {
    asker(record).map(|(_, asking)| asking)
}

/// The handle of the agent judging the run's current check.
pub(super) fn judge(record: &RunRecord) -> Option<&str> {
    let attempt = record.attempt.as_ref()?;
    let run = attempt.run.as_ref()?;
    (attempt.kind == AttemptKind::Judge).then_some(run.handle.as_str())
}

/// The stop the run's live agent attempt is held on, with the attempt it holds.
pub(super) fn holder(record: &RunRecord) -> Option<(&LiveAttempt, &Hold)> {
    record
        .live_attempts()
        .find_map(|attempt| Some((attempt, attempt.held_on.as_ref()?)))
}

/// The agent a hold names: its own handle, else its attempt's agent.
pub(super) fn hold_handle<'r>(attempt: &'r LiveAttempt, hold: &'r Hold) -> Option<&'r str> {
    hold.handle
        .as_deref()
        .or_else(|| attempt.run.as_ref().map(|run| run.handle.as_str()))
}

/// `<handle> held <age>: <what holds it>`, the hold as one phrase.
pub(super) fn hold_phrase(attempt: &LiveAttempt, hold: &Hold, now: Timestamp) -> String {
    format!(
        "{} held {}: {}",
        hold_handle(attempt, hold).unwrap_or("—"),
        render::age_short(hold.since, now),
        render::one_line(&hold.label()),
    )
}

pub(super) fn wait(
    record: &RunRecord,
    spec: Option<&Definition>,
    now: Timestamp,
) -> Option<String> {
    let wait = record.wait.as_ref()?;
    if let Some(check) = spec.and_then(|spec| spec.check(&wait.node))
        && check.is_sleep()
    {
        let when = check
            .when()
            .and_then(|when| when.expression().ok())
            .map_or_else(String::new, |expression| format!(" when {expression}"));
        return Some(format!(
            "sleeping {}/{}{when} → {}",
            render::age_short(record.entered_at, now),
            check.sleep().unwrap_or_default(),
            check.then().first().map_or("", Target::as_str)
        ));
    }
    if wait.outcome == "capacity" {
        return Some(format!(
            "{} · {}",
            rimz::theme::fmt::held_start(wait.first, wait.gives_up_at, now),
            render::one_line(wait.detail.as_deref().unwrap_or("—")),
        ));
    }
    let detail = match wait.outcome.as_str() {
        "hold" if wait.unknown.is_some() => match wait.unknown.as_deref().unwrap_or_default() {
            "" => "unknown".into(),
            reason => format!("unknown: {}", render::one_line(reason)),
        },
        "hold" => {
            let hold = spec
                .and_then(|spec| spec.check(&wait.node))
                .and_then(|check| {
                    wait.case.and_then(|index| {
                        check
                            .cases()
                            .get(index as usize)
                            .and_then(|case| Some(case.hold()?.text().to_owned()))
                    })
                })
                .unwrap_or_else(|| "?".into());
            format!(
                "holding {} {}/{hold}",
                render::one_line(wait.detail.as_deref().unwrap_or("—")),
                render::age_short(wait.first, now),
            )
        }
        "unknown" | "retry" | "window" | "budget" | "runs" => match wait.detail.as_deref() {
            Some(detail) => format!(
                "{}{}{detail}",
                wait.outcome,
                if matches!(wait.outcome.as_str(), "window" | "budget") {
                    " "
                } else {
                    ": "
                },
                detail = render::one_line(detail),
            ),
            None => wait.outcome.clone(),
        },
        "occupied" => occupied(wait.detail.as_deref()),
        "trust" => format!(
            "needs trust: {}",
            render::one_line(wait.detail.as_deref().unwrap_or("—"))
        ),
        _ => wait.outcome.clone(),
    };
    let recheck = wait
        .recheck_at
        .map(|at| format!(", recheck {}", render::workflow_clock(at, now)))
        .unwrap_or_default();
    Some(format!("{detail}{recheck}"))
}

/// An `occupied` wait's phrase: its detail holds the occupants' handles, absent on a wait
/// written before they were kept.
pub(super) fn occupied(occupants: Option<&str>) -> String {
    occupants.map_or_else(
        || "occupied".into(),
        |occupants| format!("occupied by {occupants}"),
    )
}

pub(super) fn park(
    record: &RunRecord,
    spec: Option<&Definition>,
    now: Timestamp,
) -> Option<String> {
    if record.state != RunState::Parked {
        return None;
    }
    let park = record.park.as_ref()?;
    let derived = match park.reason {
        ParkReason::Cap => spec
            .and_then(|spec| spec.step(&record.node))
            .and_then(|step| step.tripped_visit_bound(record))
            .map(|(used, max)| format!("{used} of {max} visits")),
        ParkReason::Timeout => spec
            .and_then(|spec| {
                spec.check(&record.node)
                    .and_then(|check| check.timeout())
                    .or_else(|| spec.step(&record.node)?.timeout())
            })
            .map(|timeout| format!("waited {}", timeout.text())),
        ParkReason::Deadline => record
            .deadline
            .map(|at| format!("passed {}", render::workflow_clock(at, now))),
        _ => None,
    };
    Some(match derived.as_deref().or(park.text.as_deref()) {
        Some(text) => format!("{}: {}", park.reason.as_str(), render::one_line(text)),
        None => park.reason.as_str().into(),
    })
}

/// The one-line state of a live run, empty once terminal. It is also the `detail` string
/// of `workflow list --json` and `workflow_runs[].detail` in `loop list --json` and
/// `loop show --json`, so a change to its words or clocks changes those fields too.
pub(super) fn detail(
    record: &RunRecord,
    spec: Option<&Definition>,
    now: Timestamp,
    agent: Option<&str>,
) -> String {
    if record.state.is_terminal() {
        return String::new();
    }
    if let Some(asking) = asking(record) {
        let ask = &asking.ask;
        return format!(
            "asking you: {} ({}): {}",
            ask.handle,
            ask.kind,
            render::one_line(&ask.text),
        );
    }
    if let Some((attempt, hold)) = holder(record) {
        let suffix = if with_you(record) {
            with_you_suffix(record, spec, now)
        } else {
            String::new()
        };
        return format!("{}{suffix}", hold_phrase(attempt, hold, now));
    }
    if with_you(record) {
        let agent = agent.map_or_else(String::new, |agent| format!(" in {agent}"));
        return format!("with you{agent}{}", with_you_suffix(record, spec, now));
    }
    if let Some(park) = park(record, spec, now) {
        return park;
    }
    if let Some(wait) = wait(record, spec, now) {
        return wait;
    }
    if let Some(step) = spec.and_then(|spec| spec.step(&record.node)) {
        return step
            .visit_cap(record.visit_grant(&record.node))
            .map_or_else(
                || "running".into(),
                |max| {
                    format!(
                        "running · visit {} of {max}",
                        record.visits_to(&record.node)
                    )
                },
            );
    }
    judge(record).map_or_else(|| "checking".into(), |judge| format!("checking in {judge}"))
}

pub(super) fn with_you_suffix(
    record: &RunRecord,
    spec: Option<&Definition>,
    now: Timestamp,
) -> String {
    let phrase = wait(record, spec, now);
    if record.held.is_some() {
        let wait = phrase.map_or_else(String::new, |phrase| format!(": {phrase}"));
        return format!(" · checking {}{wait}", record.node);
    }
    match (record.wait.as_ref(), phrase) {
        (Some(wait), Some(phrase)) => format!(" · {}: {phrase}", wait.node),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rimz::store::workflow::ScopeKind;
    use serde_json::json;

    fn record() -> RunRecord {
        serde_json::from_value(json!({
            "version":rimz::store::workflow::VERSION, "id":rimz::ids::WorkflowRunId::new(), "workflow":"land",
            "spec_dir":"/spec", "project_root":"/repo",
            "scope":{"kind":"worktree", "path":"/repo/lane"},
            "created_at":Timestamp::UNIX_EPOCH, "entered_at":Timestamp::UNIX_EPOCH,
            "state":"active", "node":"triage", "visits":{},
            "deadline_fired":false, "next_seq":2,
        }))
        .unwrap()
    }

    fn session(record: &mut RunRecord, held: bool) {
        let attempt = json!({
            "kind":"agent", "lifecycle":"session", "seq":1, "node":"triage",
            "started_at":Timestamp::UNIX_EPOCH, "host":{"pid":1, "start":null},
            "run":{"run_id":rimz::ids::RunId::new(), "handle":"@fox"},
        });
        if held {
            record.node = "ruled".into();
            record.held = Some(
                serde_json::from_value(json!({
                    "attempt":attempt, "entered_at":Timestamp::UNIX_EPOCH,
                }))
                .unwrap(),
            );
        } else {
            record.attempt = Some(serde_json::from_value(attempt).unwrap());
        }
    }

    fn waiting(record: &mut RunRecord, outcome: &str) {
        record.wait = Some(
            serde_json::from_value(json!({
                "node":"ruled", "outcome":outcome, "detail":"pending",
                "first":Timestamp::UNIX_EPOCH, "last":Timestamp::UNIX_EPOCH, "count":3,
            }))
            .unwrap(),
        );
    }

    /// A held session's rest-check judge asks or is held: the phrase names the judge's agent,
    /// and a hold that carries no handle names its attempt's.
    #[test]
    fn a_rest_check_judge_held_without_a_handle_names_its_own_agent() {
        let now = Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_mins(2);
        let mut record = record();
        session(&mut record, true);
        let mut judge = record.held.as_ref().unwrap().attempt.clone();
        judge.kind = AttemptKind::Judge;
        judge.node = "ruled".into();
        judge.seq = 2;
        judge.run.as_mut().unwrap().handle = "@owl".into();
        judge.held_on = Some(
            serde_json::from_value(json!({"since":Timestamp::UNIX_EPOCH, "stop":"error"})).unwrap(),
        );
        record.attempt = Some(judge);
        assert_eq!(
            detail(&record, None, now, None),
            "@owl held 2m: errored turn · checking ruled"
        );
    }

    #[test]
    fn a_header_names_its_run_by_the_records_own_address() {
        let cases = [
            (ScopeKind::Worktree, "/repo/a#b", "land#a-b"),
            (ScopeKind::Project, "/repo/a#b", "land#main"),
            (ScopeKind::Worktree, "/repo", "land#main"),
        ];
        for (kind, path, address) in cases {
            let mut record = record();
            record.scope.kind = kind;
            record.scope.path = path.into();
            assert_eq!(record.address().to_string(), address, "{kind:?} {path}");
        }
    }

    #[test]
    fn wait_outcomes_are_count_free_status_phrases() {
        let cases = [
            ("pending", "pending"),
            ("hold", "holding pending 0s/?"),
            ("unknown", "unknown: pending"),
            ("window", "window pending"),
            ("budget", "budget pending"),
            ("retry", "retry: pending"),
            ("takeover", "takeover"),
            ("runs", "runs: pending"),
            ("occupied", "occupied by pending"),
            ("capacity", "held 0s · pending"),
            ("trust", "needs trust: pending"),
        ];
        let actual = cases.map(|(outcome, _)| {
            let mut record = record();
            waiting(&mut record, outcome);
            wait(&record, None, Timestamp::UNIX_EPOCH).unwrap()
        });
        assert_eq!(actual, cases.map(|(_, expected)| expected.to_owned()));
        let mut occupied = record();
        waiting(&mut occupied, "occupied");
        occupied.wait.as_mut().unwrap().detail = Some("@otter, @fox".into());
        assert_eq!(
            wait(&occupied, None, Timestamp::UNIX_EPOCH).unwrap(),
            "occupied by @otter, @fox"
        );
        // A wait written before the occupants were stored names nobody.
        occupied.wait.as_mut().unwrap().detail = None;
        assert_eq!(
            wait(&occupied, None, Timestamp::UNIX_EPOCH).unwrap(),
            "occupied"
        );
        let mut record = record();
        waiting(&mut record, "pending");
        record.wait.as_mut().unwrap().recheck_at = Some(Timestamp::UNIX_EPOCH);
        assert_eq!(
            wait(&record, None, Timestamp::UNIX_EPOCH).unwrap(),
            format!(
                "pending, recheck {}",
                render::workflow_clock(Timestamp::UNIX_EPOCH, Timestamp::UNIX_EPOCH)
            )
        );
    }

    #[test]
    fn with_you_names_the_check_and_optional_agent() {
        let cases = [
            (true, false, None, "with you · checking ruled"),
            (true, true, None, "with you · checking ruled: open"),
            (false, true, None, "with you · ruled: open"),
            (
                true,
                false,
                Some("@yagni"),
                "with you in @yagni · checking ruled",
            ),
            (
                true,
                true,
                Some("@yagni"),
                "with you in @yagni · checking ruled: open",
            ),
            (
                false,
                true,
                Some("@yagni"),
                "with you in @yagni · ruled: open",
            ),
        ];
        let actual = cases.map(|(held, has_wait, agent, _)| {
            let mut record = record();
            session(&mut record, held);
            if has_wait {
                waiting(&mut record, "open");
            }
            detail(&record, None, Timestamp::UNIX_EPOCH, agent)
        });
        assert_eq!(actual, cases.map(|(_, _, _, expected)| expected.to_owned()));
    }

    #[test]
    fn sleeps_replace_every_wait_phrase_with_the_entry_based_clock() {
        let now = Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_mins(12);
        let actual = ["", "when=['ci=passed']\n"].map(|when| {
            let spec: Definition = toml::from_str(&format!(
                "[workflow]\nscope='worktree'\nstart='ruled'\n\
                 [sleep.ruled]\nsleep='30m'\nthen='fix'\n{when}"
            ))
            .unwrap();
            ["sleeping", "unknown", "hold"].map(|outcome| {
                let mut record = record();
                record.node = "ruled".into();
                waiting(&mut record, outcome);
                record.wait.as_mut().unwrap().recheck_at = Some(now);
                detail(&record, Some(&spec), now, None)
            })
        });
        assert_eq!(
            actual,
            [
                std::array::from_fn(|_| "sleeping 12m/30m → fix".to_owned()),
                std::array::from_fn(|_| "sleeping 12m/30m when ci=passed → fix".to_owned()),
            ]
        );
    }
}
