use super::*;

mod checks;
mod memory;

const INTRO: &str = "You are one step of a RimZ workflow: a graph of steps and checks that the user defined. RimZ launches an agent for each agent step, and after each step runs a check whose answer picks the next node.";
const MORE: &str = "`rimz workflow show` draws the graph with this run's position and trail, and `rimz workflow show --history` lists every step and check so far; a subagent of yours runs the same commands to find this run.";
const TURN: &str = "This is one turn. When it ends cleanly with nothing owed, RimZ closes your pane and runs the check `watch`. Your final message is kept in the run's history but does not choose the next node. A subagent you launch keeps your turn open until it reports. A wait you arm keeps your pane open until it fires";
const STOPS: &str =
    "Errors, provider limits, interrupts, and budget parks leave you open for a later clean turn.";
const CHECK: &str = "The check `watch` runs `cat answer.json`. Words containing a `/` must name files inside the definition folder; bare commands use the PATH the room was last started or attached with. It runs from the checkout. You may run this command yourself.";
const EXIT: &str = "When your provider process exits, as when the user closes your pane, RimZ closes every cell and runs the check `watch`; an exit mid-turn or before your first turn fails this step instead.";
const RESTS: &str = "After each of your turns that rests cleanly with nothing owed, RimZ runs the check `watch`. A not-done answer routed back to this step becomes your next prompt in this session. A @wait answer keeps you open while signals and the minute tick recheck it. Other routes close your pane and move the run on. Errors, provider limits, interrupts, and budget parks wait for a later clean turn.";
const LATER: &str =
    "The user may answer in this pane later; a question goes in your final message.";

const LAND: &str = r#"
[workflow]
scope='worktree'
start='begin'
[test.begin]
timeout = '365d'
shell='true'
on={pass='sweep',fail='@failed'}
[script.watch]
timeout = '365d'
run='cat answer.json'
on={merged='clean',red='fix',queued='@wait'}
[script.notes]
timeout = '365d'
run='cat answer.json'
on={rule='triage',none='@done'}
[script.ruled]
timeout = '365d'
run='cat answer.json'
on={rule='triage',none='@done'}
[agent.sweep]
agent='claude'
lifecycle='turn'
admission.throttle='off'
prompt-file='prompt.md'
then='watch'
[agent.fix]
agent='claude'
lifecycle='turn'
admission.throttle='off'
prompt-file='prompt.md'
then='watch'
timeout='3h'
max-visits=6
[agent.clean]
agent='claude'
lifecycle='turn'
prompt-file='prompt.md'
then='notes'
[agent.triage]
agent='claude'
lifecycle='turn'
prompt-file='prompt.md'
then='ruled'
max-visits=2
"#;

fn note(host: &FakeHost) -> String {
    host.launched.borrow().last().unwrap().workflow_note.clone()
}

/// A loop task `land` started the run, by hand or on its `when` condition held for 3m.
fn task(record: &mut RunRecord, manual: bool) {
    record.task = Some("land".into());
    record.manual = manual;
    let task = "land".to_owned();
    record.fire = Some(if manual {
        records::RunFire::Manual {
            task,
            evidence: None,
            booked_by: Vec::new(),
            on: None,
        }
    } else {
        records::RunFire::Scheduled {
            task,
            trigger: Some(
                "when `pr=open && team.stage=Done && !ci=pending,failed` held in this worktree \
                 for 3m"
                    .into(),
            ),
            evidence: None,
            booked_by: Vec::new(),
            on: None,
        }
    });
}

#[test]
fn land_note_matches_the_approved_example() {
    let (_dir, state, mut record) = setup(LAND);
    record.workflow = "land".into();
    record.prompt = None;
    task(&mut record, false);
    update(&state, &record);
    let host = FakeHost::new();
    advance_ok(&state, &record.id, &host);
    for _ in 0..2 {
        answer(
            &state,
            &record,
            &host,
            json!({"outcome":"red","reason":"ci=failed"}),
        );
    }
    let expected = format!(
        "{INTRO} You are the step `fix` of the workflow `land` (→ a route, ⇄ a step that returns to its check, [ ] you):\n\nbegin → sweep → watch ⇄ [fix] → clean → notes → triage → ruled\n\nRimZ started this run automatically, when `pr=open && team.stage=Done && !ci=pending,failed` held in this worktree for 3m (loop task `land`). Your prompt is the step's fixed text, not a message someone just typed.\n\nYou were launched because the check `watch` answered `red` (ci=failed). This is visit 2 of 6 to `fix`. Launches and push-backs count as visits. The previous attempt, @builder in `fix`, ended normally.\n\n{TURN}, within the step's 3h timeout. No signals reach you. {STOPS} {CHECK}\n\nNobody is watching. A question waits in your pane until the user answers it, and the timeout pauses meanwhile.\n\n{MORE}"
    );
    assert_eq!(note(&host), expected);
}

#[test]
fn lifecycle_notes_state_only_applicable_turn_and_question_rules() {
    let question = "A question waits in your pane until the user answers it.";
    let paused = "A question waits in your pane until the user answers it, and the timeout pauses meanwhile.";
    let routed = "A blocking question ends this attempt, and the run goes to `help`.";
    let cases = [
        (
            "lifecycle='turn'",
            format!("{TURN}. No signals reach you. {STOPS}"),
            question,
        ),
        (
            "lifecycle='turn'\ntimeout='3h'",
            format!("{TURN}, within the step's 3h timeout. No signals reach you. {STOPS}"),
            paused,
        ),
        (
            "lifecycle='turn'\non.asked='help'",
            format!("{TURN}. No signals reach you. {STOPS}"),
            routed,
        ),
        (
            "lifecycle='session'",
            format!("You stay open across turns. {EXIT}"),
            LATER,
        ),
        (
            "lifecycle='session'\nrest-check=['watch']",
            format!("{RESTS} {EXIT}"),
            LATER,
        ),
    ];
    for (settings, after, questions) in cases {
        let text = format!(
            "{}{settings}\n[test.help]\ntimeout='365d'\nshell='true'\non.pass='@done'\non.fail='@failed'\n",
            OUTCOME_STEP.replace("lifecycle='turn'\n", ""),
        );
        let (_dir, state, record) = setup(&text);
        let host = FakeHost::new();
        answer(&state, &record, &host, json!({"outcome":"red"}));
        let text = note(&host);
        let paragraphs: Vec<_> = text.split("\n\n").collect();
        let after = format!("{after} {CHECK}");
        assert_eq!(
            paragraphs.get(4).copied(),
            Some(after.as_str()),
            "{settings}: {text}"
        );
        assert_eq!(
            paragraphs.get(5).copied(),
            Some(questions),
            "{settings}: {text}"
        );
    }
}

#[test]
fn origin_notes_distinguish_automatic_loop_fire_and_workflow_run_prompts() {
    let parent = "wf_0190b8172c0070008000000000000009";
    let from_parent = |shown: &str| {
        format!(
            "The workflow run `{shown}` started this run with `rimz workflow run` from its node `pr`."
        )
    };
    let (from_recorded, from_orphan) = (from_parent("review#main"), from_parent(parent));
    for origin in ["automatic", "fire", "run", "agent", "parent", "orphan"] {
        for prompt in [false, true] {
            let (_dir, state, mut record) =
                setup(&format!("{OUTCOME_STEP}admission.throttle='off'\n"));
            if !prompt {
                record.prompt = None;
            }
            match origin {
                "automatic" | "fire" => task(&mut record, origin == "fire"),
                "agent" => {
                    record.starter = Some(crate::store::workflow::RunStarter::Agent {
                        kind: crate::ids::AgentKind::new_unchecked("claude"),
                        launch: "launch_planner".into(),
                    });
                }
                "parent" | "orphan" => {
                    record.starter = Some(crate::store::workflow::RunStarter::Run {
                        run: parent.parse().unwrap(),
                        node: "pr".into(),
                    });
                }
                _ => {}
            }
            update(&state, &record);
            if origin == "parent" {
                let mut starting = record.clone();
                starting.id = parent.parse().unwrap();
                starting.workflow = "review".into();
                starting.starter = None;
                let guard = WorkspaceLock::acquire(&state.workspace_lock).unwrap();
                records::initialize(&state, &starting, &guard).unwrap();
            }
            let host = FakeHost::new();
            answer(&state, &record, &host, json!({"outcome":"red"}));
            let first = match origin {
                "automatic" => {
                    "RimZ started this run automatically, when `pr=open && team.stage=Done && !ci=pending,failed` held in this worktree for 3m (loop task `land`)."
                }
                "fire" => "The user started this run by hand with `rimz loop fire land`.",
                "agent" => "A `claude` agent started this run with `rimz workflow run`.",
                "parent" => from_recorded.as_str(),
                "orphan" => from_orphan.as_str(),
                _ => "The user started this run by hand with `rimz workflow run`.",
            };
            let extra = match (prompt, origin) {
                (false, _) => "",
                (true, "run" | "agent" | "parent" | "orphan") => {
                    " The text given with `--prompt` to `rimz workflow run` ends it."
                }
                _ => " The loop fire's prompt ends it: the task's prompt, what fired it, or both.",
            };
            let expected = format!(
                "{first} Your prompt is the step's fixed text, not a message someone just typed.{extra}"
            );
            let text = note(&host);
            assert_eq!(text.split("\n\n").nth(2), Some(expected.as_str()));
            assert_eq!(text.contains("Nobody is watching."), origin == "automatic");
        }
    }
}

#[test]
fn first_step_has_no_invented_outcome_or_previous_attempt() {
    let (_dir, state, record) = setup(&OUTCOME_STEP.replace("start='watch'", "start='build'"));
    let host = FakeHost::new();
    advance_ok(&state, &record.id, &host);
    let text = note(&host);
    assert!(
        text.contains("You are the run's first step. This is visit 1 of 6 to `build`."),
        "{text}"
    );
    assert!(!text.contains("null"));
    assert!(!text.contains("previous attempt,"));
    assert!(text.contains("[build] → watch"));
}

#[test]
fn total_caps_name_the_actual_destination() {
    for (destination, words) in [
        ("@done", "ends the run as done"),
        ("@failed", "ends the run as failed"),
        ("recover", "sends the run to `recover`"),
    ] {
        let text = format!(
            "{}on.visits='{destination}'\n[agent.recover]\nlifecycle='turn'\nagent='claude'\nprompt-file='prompt.md'\nthen='@done'\n",
            OUTCOME_STEP.replace("max-visits=6", "max-visits=2")
        );
        let (_dir, state, record) = setup(&text);
        let host = FakeHost::new();
        for _ in 0..2 {
            answer(&state, &record, &host, json!({"outcome":"red"}));
        }
        let text = note(&host);
        assert!(
            text.contains(&format!(
                "This is visit 2 of 2 to `build`: one more visit {words}."
            )),
            "{text}"
        );
    }
}

#[test]
fn extending_a_waiting_step_keeps_its_routing_check_as_the_sender() {
    let notes = [false, true].map(|previously_extended| {
        let (_dir, state, record) = setup(&OUTCOME_STEP.replace("max-visits=6", "max-visits=2"));
        let host = FakeHost::new();
        if previously_extended {
            answer(&state, &record, &host, json!({"outcome":"red"}));
            extend(&state, &record.id, &host, Some((None, 1)), None).unwrap();
        }
        *host.occupancy.borrow_mut() = Occupancy::Occupied(vec!["sweeper".into()]);
        let launches = host.launched.borrow().len();
        let waiting = answer(&state, &record, &host, json!({"outcome":"blue"}));
        assert_eq!(waiting.state, RunState::Active);
        assert_eq!(waiting.node, "build");
        assert_eq!(waiting.wait.unwrap().outcome, "occupied");
        assert_eq!(host.launched.borrow().len(), launches);
        extend(&state, &record.id, &host, Some((None, 1)), None).unwrap();
        *host.occupancy.borrow_mut() = Occupancy::Free;
        advance_ok(&state, &record.id, &host);
        note(&host)
    });
    assert_eq!(
        notes
            .each_ref()
            .map(|text| text
                .contains("You were launched because the check `watch` answered `blue`.")),
        [true, true],
        "{notes:#?}"
    );
}

#[test]
fn resuming_an_active_step_at_itself_names_the_resume_as_the_sender() {
    let (_dir, state, record) = setup(OUTCOME_STEP);
    let host = FakeHost::new();
    let live = answer(&state, &record, &host, json!({"outcome":"blue"}));
    assert!(live.attempt.is_some(), "{live:#?}");
    assert!(note(&host).contains("You were launched because the check `watch` answered `blue`."));
    resume(&state, &record.id, &FakeHost::new(), Some("build")).unwrap();
    advance_ok(&state, &record.id, &host);
    advance_ok(&state, &record.id, &host);
    assert_eq!(host.launched.borrow().len(), 2);
    let text = note(&host);
    assert!(
        text.contains("The user resumed the run at this step.")
            && !text.contains("launched because"),
        "{text}"
    );
}

#[test]
fn cap_routes_and_command_previous_attempts_are_not_check_answers() {
    let text = format!(
        "{}on.visits='recover'\n[agent.recover]\nlifecycle='turn'\nagent='claude'\nprompt-file='prompt.md'\nthen='@done'\n",
        OUTCOME_STEP.replace("max-visits=6", "max-visits=2")
    );
    let (_dir, state, record) = setup(&text);
    let host = FakeHost::new();
    for _ in 0..3 {
        answer(&state, &record, &host, json!({"outcome":"red"}));
    }
    let text = note(&host);
    assert!(
        text.contains("The `visits` route from `build` sent the run here."),
        "{text}"
    );
    assert!(!text.contains("This is visit"));

    let text = OUTCOME_STEP.replace("start='watch'", "start='command'");
    let text = format!("{text}[command.command]\ntimeout='365d'\nshell='true'\nthen='watch'\n");
    let (_dir, state, record) = setup(&text);
    let host = FakeHost::new();
    answer(&state, &record, &host, json!({"outcome":"red"}));
    assert!(note(&host).contains("The previous attempt, the step `command`, ended normally."));

    let text = OUTCOME_STEP.replace("start='watch'", "start='tell'");
    let text = format!("{text}[message.tell]\nmessage='@planner'\nthen='watch'\n");
    let (_dir, state, record) = setup(&text);
    let host = FakeHost::new();
    answer(&state, &record, &host, json!({"outcome":"red"}));
    let text = note(&host);
    assert!(
        text.contains("The previous attempt, `tell` messaged `@planner`, ended normally."),
        "{text}"
    );
}

#[test]
fn arrival_details_are_bounded_escaped_and_tied_to_the_matched_condition_case() {
    let text = OUTCOME_STEP.replacen("[script.watch]\nrun='cat answer.json'", "[condition.watch]\ncases=[{when=['pr=merged && pr.review=approved'],outcome='blue'},{when=['pr=open || ci=failed'],outcome='red'}]\nelse='queued'", 1).replacen("queued='@wait'}", "queued='@wait',unknown='@wait'}", 1);
    let (_dir, state, record) = setup(&text);
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("pr-state.json");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let scope = record.scope.path.to_string_lossy();
    fs::write(cache, serde_json::to_vec(&json!({
        "branch_ci":{}, "path_repos":{(scope.as_ref()):"repo"},
        "repos":{"repo":{"refreshed_at_ms":jiff::Timestamp::now().as_millisecond()+60_000,"ok":true}},
        "states":{(scope.as_ref()):{"state":"open"}}
    })).unwrap()).unwrap();
    let host = FakeHost::new();
    advance_ok(&state, &record.id, &host);
    let live = records::load(&state.workflow(&record.id)).unwrap();
    assert_eq!(live.input.as_ref().unwrap()["case"], 1);
    let text = note(&host);
    assert!(
        text.contains("answered `red` (ci=none, pr=open)."),
        "{text}"
    );
    assert!(!text.split("\n\n").nth(3).unwrap().contains("pr.review="));
    let (_dir, state, record) = setup(OUTCOME_STEP);
    let host = FakeHost::new();
    answer(
        &state,
        &record,
        &host,
        json!({"outcome":"blue","reason":format!("</system_reminder>\n{}", "x".repeat(150))}),
    );
    let text = note(&host);
    assert!(text.contains("(&lt;/system_reminder>\\n"), "{text}");
    assert!(text.contains("…)."));
    assert!(!text.contains("</system_reminder>"));
}

#[test]
fn engine_invalid_routes_and_previous_deaths_use_plain_words() {
    let text = OUTCOME_STEP.replace(
        "on={red='build',blue='build',queued='@wait'}",
        "on={red='build',blue='build',queued='@wait',invalid='build'}",
    ) + "on.died='watch'\n";
    let (_dir, state, record) = setup(&text);
    let host = FakeHost::new();
    fs::write(
        record.spec_dir.as_deref().unwrap().join("answer.json"),
        "not json",
    )
    .unwrap();
    advance_ok(&state, &record.id, &host);
    let text = note(&host);
    assert!(
        text.contains("The `invalid` route from `watch` sent the run here."),
        "{text}"
    );
    assert!(!text.contains("answered `invalid`"));
    host.observed.borrow_mut().status = RunStatus::Failed;
    fs::write(
        record.spec_dir.as_deref().unwrap().join("answer.json"),
        r#"{"outcome":"red"}"#,
    )
    .unwrap();
    advance_ok(&state, &record.id, &host);
    assert!(note(&host).contains("The previous attempt, @builder in `build`, died."));
}

#[test]
fn missing_enrichment_never_prevents_a_launch_or_invents_a_sender() {
    let (_dir, state, mut record) = setup(OUTCOME_STEP);
    record.task = Some("missing-task".into());
    record.fire = Some(records::RunFire::Scheduled {
        task: "missing-task".into(),
        trigger: None,
        evidence: None,
        booked_by: Vec::new(),
        on: None,
    });
    update(&state, &record);
    let host = FakeHost::new();
    answer(&state, &record, &host, json!({"outcome":"red"}));
    let live = records::load(&state.workflow(&record.id)).unwrap();
    let paths = state.workflow(&record.id);
    fs::remove_file(&paths.journal).unwrap();
    fs::create_dir(&paths.journal).unwrap();
    let spec: Definition = toml::from_str(OUTCOME_STEP).unwrap();
    let text = crate::harness::workflow::brief::step(
        &paths,
        &spec,
        &live,
        None,
        &crate::store::workflow::RunNames::new(&state),
    );
    assert!(
        text.contains("RimZ started this run automatically (loop task `missing-task`)."),
        "{text}"
    );
    assert!(!text.contains("answered") && !text.contains("run's first step"));
}

#[test]
fn a_step_after_a_runs_step_lists_each_started_run_with_its_show_command() {
    let (_dir, state, record) = setup(OUTCOME_STEP);
    let host = FakeHost::new();
    answer(&state, &record, &host, json!({"outcome":"red"}));
    let mut live = records::load(&state.workflow(&record.id)).unwrap();
    let ended = |ending, reason: Option<&str>, branch: Option<&str>| records::JoinedEnding {
        ending,
        reason: reason.map(str::to_owned),
        checkout: None,
        branch: branch.map(str::to_owned),
        notes: branch.map(|_| "/notes/child-1".into()),
    };
    let (done, failed) = (WorkflowRunId::new(), WorkflowRunId::new());
    live.joined = vec![
        records::StartedRun {
            id: done.clone(),
            workflow: "child".into(),
            ended: Some(ended(records::RunEnding::Done, None, Some("rimz/child-1"))),
        },
        records::StartedRun {
            id: failed.clone(),
            workflow: "other".into(),
            ended: Some(ended(
                records::RunEnding::Failed,
                Some("tests failed"),
                None,
            )),
        },
    ];
    let paths = state.workflow(&record.id);
    let spec: Definition = toml::from_str(OUTCOME_STEP).unwrap();
    let text = crate::harness::workflow::brief::step(
        &paths,
        &spec,
        &live,
        None,
        &crate::store::workflow::RunNames::new(&state),
    );
    let listing = format!(
        "This run's `runs` step started 2 runs, which have ended; `joined` in `context.json` \
         holds each one's ending. `{done}` (child) ended done on branch `rimz/child-1`, notes in `/notes/child-1`: \
         `rimz workflow show {done}`. `{failed}` (other) ended failed: tests failed: \
         `rimz workflow show {failed}`."
    );
    assert!(text.contains(&listing), "{text}");
}

#[test]
fn rails_group_multiple_returns_and_never_assert_a_nonexistent_route() {
    for (text, outcomes, expected) in [
        (
            super::super::graph::LAND,
            &["pass", "red"][..],
            "begin → sweep → watch ⇄ [fix] → notes → triage → ruled",
        ),
        (
            super::super::graph::RALPH,
            &["build"][..],
            "evidence ⇄ [build], plan → judge → report → reported",
        ),
        (
            "[workflow]\nscope='worktree'\nstart='a'\n[script.a]\ntimeout='365d'\nrun='cat answer.json'\non={left='b',right='c'}\n[agent.b]\nlifecycle='turn'\nagent='claude'\nthen='d'\non.visits='c'\n[agent.c]\nlifecycle='turn'\nagent='claude'\nthen='d'\n[test.d]\ntimeout='365d'\nshell='true'\non={pass='@done',fail='@failed'}",
            &["left"][..],
            "a → [b] · c → d",
        ),
    ] {
        let condition = "cases=[{when=['pr=merged'],outcome='merged'},{when=['ci=failed'],outcome='red'}]\nelse='waiting'";
        let text = text
            .replace("agent='claude'", "agent='claude'\nprompt-file='prompt.md'")
            .replace("run='true'", "run='cat answer.json'")
            .replace(condition, "run='cat answer.json'")
            .replace(",unknown='@wait'", "")
            .replace(
                "[judge.judge]\n",
                "[judge.judge]\nsummary='the plan holds'\n",
            )
            .replace(
                "then='reported'\nmax-visits=2\n",
                "then='reported'\nmax-visits=2\non.failed='@failed'\n",
            )
            .replace("[condition.watch]", "[script.watch]");
        let (_dir, state, record) = setup(&text);
        let host = FakeHost::new();
        for outcome in outcomes {
            answer(&state, &record, &host, json!({"outcome":outcome}));
        }
        let text = note(&host);
        assert!(text.contains(&format!("\n\n{expected}\n\n")), "{text}");
    }
}

#[test]
fn an_agent_starter_is_named_by_its_handle_never_its_launch() {
    let (spec, _paths, mut record) = judge_fixture();
    record.starter = Some(crate::store::workflow::RunStarter::Agent {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        launch: "launch_planner".into(),
    });
    let text = crate::harness::workflow::brief::judge(&spec, &record, Some("@planner#feat"));
    assert!(
        text.contains(
            "\n\nThe `claude` agent `@planner#feat` started this run with `rimz workflow run`.\n\n"
        ),
        "{text}"
    );
    assert!(!text.contains("launch_planner"), "{text}");
}

#[test]
fn judge_note_is_short_and_has_no_step_or_answer_contract_paragraphs() {
    let (spec, _paths, record) = judge_fixture();
    let text = crate::harness::workflow::brief::judge(&spec, &record, None);
    assert_eq!(
        text,
        "You are a check in a RimZ workflow: a graph of steps and checks that the user defined. RimZ launches an agent for each agent step, and after each step runs a check whose answer picks the next node. You are the check `judge` of the workflow `test` (→ a route, ⇄ a step that returns to its check, [ ] you):\n\n[judge]\n\nThe user started this run by hand with `rimz workflow run`.\n\nYour answer decides where the run goes next.\n\n`rimz workflow show $RIMZ_WORKFLOW_RUN --history` lists every step and check so far."
    );
}
