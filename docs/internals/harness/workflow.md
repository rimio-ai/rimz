# Workflow engine

A workflow is a script, `workflow.js`, whose calls (`agent`, `team`, `shell`, `watch`, `workflow`, `schedule`, `now`) are the run's steps. A run never keeps a live interpreter: each time something changes, RimZ replays the script from its top over the answers its calls already got, in a sandboxed QuickJS pass, and the calls the replay makes past the last answer are the steps that are open. A step's work (a launch, a command, a watch) runs outside any pass, and its ending is written as the call's answer, which the next pass reads.

Three rules hold the engine together. The run record (`crates/rimz/src/store/workflow_run.rs::Record`) is the only truth: every change is one publish under the room's workspace lock, compared there with the record it was computed from and dropped when that moved (`crates/rimz/src/harness/workflow_run/mod.rs::Run::publish`). Everything that launches, stops, books, or starts a host runs off the lock, and the room hears of each publish only after the lock is released. A step's work starts only after a publish shows the step open at an attempt with its starter, and a later attempt starts only once everything the record names for the earlier one is found dead with no ending, so one attempt never has two live copies. Start reading at `crates/rimz/src/harness/workflow_run/step.rs::advance`.

The [workflow CLI reference](../../reference/cli/workflow.md) owns every command, printed line, and file of a run home; the [workflows guide](../../guide/workflows.md) teaches running one. This page owns how the engine decides, what each decision keeps true, and why.

## Where the code lives

Paths are under `crates/rimz/src/`.

| Path | Owns |
| --- | --- |
| `harness/workflow_script/` | The script engine: `loads` (ES module graph with leading `meta` literal, default-exported function, and static relative helper imports inside the workflow directory), `replay` over a log of answers in a capped QuickJS pass with no clock, randomness, or timers, and `prelude.js` (`pipeline`, `parallel`, `cases`, `brief`, `shell.json`, and `describe`). It imports nothing from `harness::schedule`. |
| `harness/block/` | The seven blocks: each one's object and result types, their JSON Schemas, the `Failure` and its causes, and the TypeScript `rimz workflow types` prints. The MCP tools take the same objects. |
| `harness/workflow_run/mod.rs` | The run's entries (`create`, `advance`, `cancel`, `resume`, `strike_report`, `release`), the bounds a start sets none of (`LAUNCHES`, `STEPS`, `PARALLEL`), and `Run::publish`. `pub(crate)`, and it imports nothing from `harness::schedule`, `harness::throttle`, `launcher`, `mux`, or `mcp` (its `[[module]]` entry in `refactor-target.toml`). |
| `harness/workflow_run/step.rs` | The advance: owed stops, expiries, what the room shows of each step's work, a pass, and the starts, round after round. |
| `harness/workflow_run/pass.rs` | One script pass applied in one publish, and the answers a resume keeps. |
| `harness/workflow_run/command.rs` | A `shell` step's command host. |
| `harness/workflow_run/files.rs` | The sealed copies a run reads. |
| `harness/workflow_run/room.rs` | The `Room` seam: the facts a run reads and the acts it asks for. |
| `store/workflow_run.rs` | The record, its answer lines and journal, the locked `create` and `commit`, the lock-free `load`, `list`, and `unended_under` readers, and `waits_on_user`, the one predicate of a step that waits on the user. |
| `launcher/workflow_start.rs` | The one way in for the CLI, the MCP tools, and the loop runner: target lookup, the refusals a start owes, start, inline advance, wake, cancel, resume, the command host, and the report. |
| `launcher/workflow_host.rs` | `WorkflowRoom`, the production `Room`: admission, launches, the launches under a run's pins, stops, the command environment, and the assists and signals of each publish. |
| `harness/schedule/fire.rs` | `tick_workflows`, the tick's pass over the room's runs. |
| `harness/schedule/signal/workflow.rs` | `run_signals`: the `workflow.*` signals one publish fires. |

## The record

A run's home is `owned/workflow-runs/<id>/` under the room's state directory. The record carries the run's origin (an installed name, a path, or built-in script text), checkout, `args`, bounds (launch cap, step cap, parallel cap, expiry), `give_up` and `skip_capacity`, its launch count, the generations of its sealed files and its answer log, how many answer lines the last pass covered, its open steps, the stops it owes, its ending, and who it belongs to: its starter (the hand; an agent, by kind and launch id, with the call's `detach`; or a loop task's fire, with the task, the fire, its evidence, and its booking chain), its depth, and whether its ending is still owed to that starter (`report`).

Each open step holds its call (number, block, object, summary, phase, the `workflow` call it runs under), its attempt, its expiry, and its work: `Due`, `Held` (by the run's parallel cap or the room), `Starting` (a start published, by the process that made it), `Command` (its host and child processes), `Launch` (the launch ids, the leader first, and an agent's handle), `Watch`, or `Workflow` (a called workflow's own bounds).

The answer log holds one line per answered call. A line's `digest` ties it to the call that made it: a pass whose call under that number has another block or object halts there rather than read the old answer as its own.

The old table-format homes (`owned/workflows/` and `owned/finished-workflows/`) are not read: a table-format run live when this engine was installed was dropped, and its agents run on with no pin.

## Passes

`rimz workflow run`, a loop fire of a workflow included, loads the script once in its own process before it creates the run, and refuses one that does not load with no home made. The MCP `workflow` tool and a shell task's fire create the run without loading the script, and a script that does not load ends that run failed at its first pass, `the workflow's script does not load: <error>`, reported to its starter as any failure is. A pass runs only in a short-lived process: `rimz workflow run`, `cancel`, and `resume` advance inline, as the CLI process they are, and every other path (the MCP `workflow` tool, a hook, the tick, a signal, a supervised run's settlement) spawns the hidden `rimz workflow advance <id>` detached with fresh null stdio. A command host is the hidden `rimz workflow host`, and it advances its run itself once its command ends. `rimz mcp serve`, the sidebar, and the loop timer never run QuickJS, so a fault in the script engine takes no agent's tools or view with it.

`advance` runs rounds until a round moves nothing:

1. Carry out each owed stop off the lock, and strike those that succeeded.
2. Stop every live launch under a pin the record does not hold: an older attempt's, a settled step's, an ended run's.
3. Enforce expiries: the run's timeout ends it `failed`; a step's expiry answers it with a `timeout` failure and owes its stop.
4. Read what the room shows of each step's work and settle, take it up, or start it again: a launch that ended answers its call, a command host that settled its step is left alone, and work gone with no ending makes the step due again, or answers it `died` after its third start.
5. Run a pass when the log holds a line the last one did not cover: the replay's open calls the record does not hold open as steps, the steps no longer open close (their work owed its stop), and a script that returned, threw, or failed to load ends the run.
6. Start what may start, lowest number first.

A pass that finds the record moved since it read it is dropped, and the next round runs it again.

## Steps

- `agent` and `team`: a call that would launch past the launch cap ends the run `failed`. Past the parallel cap the step is held. Then the room's `admit` decides ([admission](#admission)), unless the run or an enclosing `workflow` call skips capacity: a hold past the step's `give_up` answers it with a `capacity` failure, and a refusal with an `invalid` one. The start is published with its starter before the launch, and the launch carries the pin (run, step, attempt) in its supervised run record, so the run finds it again after any crash. A launch's ending answers the call: an agent's last message, or the answer its call record holds for a `schema`; a team's leader's message once its board's stage reads `Done`.
- `shell`: the start is published, `context.json` written, and a detached host started, whose identity is then published. The host claims the step under the lock, holds the lock across the spawn and the publish of its child's identity, runs the command through `sh -c` to its exit or its expiry, and settles its own step.
- `watch`: one look at the condition per advance, from the step's place (the checkout joined with its `cwd`), under the freshness rule a condition task's fire reads with (`crates/rimz/src/harness/when.rs::Verdict::freshen`, the step's start as the fire instant, and the CI commit fence); a true look answers the call with its readings.
- `workflow`: the called script is sealed once, the first time a pass meets the call, with its refusal in its place when it cannot be read, so every later pass reads the same body. Its steps are the run's own, numbered under the call. A called directory holding `agents/` or `subagents/` is refused at `crates/rimz/src/harness/workflow_run/files.rs::seal_call`.
- `schedule`: a booking under the call's name, so a booking again replaces it. It books as its run's starter. A root-body `agent` schedule of a name-origin run whose target profile or `--agent` override would qualify into the workflow is refused by `WorkflowRoom::book`; non-`agent` schedules skip effective agent-config loading so a broken project agent config never blocks them.
- `now`: the room's time, as epoch milliseconds.

## Admission

`WorkflowRoom::admit` holds an `agent` or `team` launch while any profile it launches has a `headroom` clause, in the window grammar, that a reading of its provider and account finds short (a window no reading covers holds nothing), then asks the machine [start throttle](./loops.md#the-start-throttle) through `harness::throttle::admit_step`. A team waits for the headroom of each seat's profile, each clause read against that seat's own provider and account, and the seats resolve as the launch does, an agent call's `agent` included. A clause may join several windows (`5h.left>=25 && 7d.left>=10`). A held step shows its reason in `rimz workflow show` and waits; a hold whose kind needs a fix fires `workflow.waiting`.

## Embedded definitions

`Room::admit`, `Room::launch`, and `Room::book` receive `root: bool` (`step.parent.is_none()`). When `root` is true and the run's `Origin` is `Origin::Name(workflow)`, `WorkflowRoom` qualifies a root-body `agent` step's `profile` and `agent` identically in `crates/rimz/src/launcher/workflow_host.rs::seats` and `crates/rimz/src/launcher/workflow_host.rs::layout_launch` via `crates/rimz/src/config/agents.rs::qualify_embedded_profile` (qualifying claimed bare names, `-fast` forms, and inline `:role` cells while keeping configured `:` commands and `pack:name` rows intact), and passes `EmbeddedAdmission::Workflow(workflow)` to `resolve_launch` and via `LayoutRequest.embedded_workflow` into `prepare_layout`, `resident_leader`, and `supervised::prepare_run_layout`. A `team` call and any nested-body step never qualify and pass `EmbeddedAdmission::None`. Both `crates/rimz/src/harness/workflow_run/files.rs::seal_root` (for `Origin::Path` directories and unsafe `Origin::Name` folder names on start and resume) and `crates/rimz/src/harness/workflow_run/files.rs::seal_call` (for nested directory calls) refuse folders holding `agents/` or `subagents/`. `WorkflowRoom::book` parses root-body `schedule` bookings of name-origin runs, skips effective config loading for non-`agent` tools, and refuses any `agent` booking whose target profile or `--agent` override would qualify.

When an agent whose stored profile or recorded `--agent` (`record.agent`) is embedded (`<workflow>~<name>`) launches a child (`request.subagent`), `crates/rimz/src/launcher/supervised.rs::prepare` qualifies `request.spec` and `request.agent` against that workflow after `resolve_caller` and before `check_supervised_subagent_allowed`, and passes `EmbeddedAdmission::Workflow(workflow)` into `plan_supervised_launch`. `crates/rimz/src/harness/subagent_policy.rs::catalog` reads the same caller workflow from `caller_profile` or `caller_agent`, hides any shared row or command whose bare name that workflow claims via `crates/rimz/src/config/agents.rs::workflow_claims_profile` (either profile table or a failed-definition record), exposes only that workflow's healthy embedded subagent rows under their bare callable names (keeping the stored table key in `SubagentProfile.key` so `crates/rimz/src/cli/profile_report.rs::subagent_report` reads path, origin, tier, allowed-tools, and tuning from the embedded row) alongside unclaimed shared rows, and hides all embedded rows from every other caller. `crates/rimz/src/cli/agents_cmd/validate.rs::capability_errors` validates bare own-workflow `subagent(x)` body references through the same claim rule and catalog.

## Wakes

A wake only spawns the pass process; it carries no workflow state, though the spawned pass inherits its waker's environment until `crates/rimz/src/launcher/workflow_host.rs::WorkflowRoom::start_host` strips room identity from the command host it spawns. From inside a mount view, `workflow run`, `workflow resume`, `workflow advance`, and the MCP `workflow` tool forward through the host relay so step commands run on the host; `workflow cancel` runs where it is called and starts no step unless a concurrent `resume` publishes a live generation before `cancel`'s trailing advance. A run is woken when:

- a lifecycle hook of a launch carrying its pin fires (`RIMZ_WORKFLOW_RUN` in the hook's environment);
- a supervised run it pinned reaches a terminal state (`crates/rimz/src/harness/run.rs::wake_workflow`);
- its command host's command ends (the host advances itself);
- a signal other than an agent's lifecycle one arrives while the run has an open `watch` step (`crates/rimz/src/harness/schedule/signal.rs::wake_workflows`), since a lifecycle signal changes nothing a watch's condition reads;
- the tick finds it due.

### The tick

`crates/rimz/src/harness/schedule/fire.rs::tick_workflows` reads every run record of the room and keeps its pace in the runtime cache `workflow-tick.json`. A run is due when a step's expiry, a `workflow` call's `give_up`, the run's timeout, or its `give_up` has passed since its last tick advance, and once a minute while it has not ended, whatever its open work, since the wake a settlement, a signal, or a process sends may be lost. An ended run is due once a minute while it owes a stop or a report, and never after. The tick only reads records.

## Cancel and resume

`cancel` publishes the ending `canceled`, which owes the stop of every open step's work, and advances so the stops are carried out. `resume` refuses a run that has not ended, that ended `done`, or that still has a launch or command alive. It seals a fresh copy of the script into the next files generation, replays it over the recorded answers to find the first call that must run, and keeps the answers below it in the next log generation, less the timeout line of each `workflow` call it runs under. The publish happens only if the record is as the resume read it; then every file the new record does not name is removed.

## The report

A top-level run started by an agent without `detach`, or by a loop task, owes its starter its ending (`record.report`). A nested run started by a step command (`record.parent_run.is_some()`) copies the calling run's starter for standing but sets `record.report` to `false` on both creation and resume, so it reports its ending to nobody and neither settles nor double-reports a task fire. After every inline advance, cancel, resume, and host, the facade delivers an owed report: an agent's `WORKFLOW_REPORT` message while the agent lives, under a message id derived from the run and its ending (`crates/rimz/src/launcher/workflow_host.rs::report_message`), so the queue takes it once however many passes deliver it, or the task's history row through `crates/rimz/src/harness/schedule/run_log.rs::collect_script_run`, then strikes the debt under the lock. A delivery that fails leaves the debt, and the tick wakes the run until it lands. A resume owes a top-level agent starter the resumed run's ending again, while a task starter's fire keeps the one ending it first collected.

## Accounting

`WorkflowRoom::published` records the assists of each publish ([the assist log](./loops.md#the-assist-log)): `workflow_start` for a task-started run, each settled step as `workflow_step`, and the ending as `workflow_end`. A task-started run that has launched nothing records none: it records its start when it first launches, or when it ends other than done, and its assists follow from there, so a quiet loop fire leaves no trace in `rimz stats`. It then fires the publish's `workflow.*` signals ([run signals](../../reference/cli/workflow.md#run-signals)).

## The command environment

Every command host spawned by `crates/rimz/src/launcher/workflow_host.rs::WorkflowRoom::start_host` calls `crates/rimz/src/harness/check_run.rs::drop_room_identity`, removing `RIMZ_CHANNEL`, `RIMZ_WORKTREE_PATH`, every `RIMZ_AGENT_*` and `RIMZ_LOOP_*` variable, `RIMZ_RUN_ID`, `RIMZ_TEAM`, `RIMZ_LAUNCH_GROUP`, `RIMZ_LAUNCH_ORDINAL`, `RIMZ_WORKFLOW_RUN`, `RIMZ_WORKFLOW_STEP`, the mount-view markers (`RIMZ_ISOLATION`, `RIMZ_SANDBOX_HOST_PATHS`, `RIMZ_HOST_MNT_NS`, `RIMZ_HOST_RELAY`), and the mux pane variables (`crates/rimz/src/mux/mod.rs::PANE_ENV_KEYS`) for every starter on every start and wake, then sets `RIMZ_WORKFLOW_RUN` for the host itself. The step command then runs pinned to the room, on the `PATH` the room's terminal saved, with `RIMZ_WORKTREE_PATH` set to the run's checkout for every starter, whichever process starts or wakes the run, since a hook's or the timer's process need not have it. A task-started run's commands also get that fire's own variables ([environment](../../reference/cli/workflow.md#environment)). Non-step children spawned under `RIMZ_WORKFLOW_RUN` (`crates/rimz/src/harness/throttle.rs::SystemHost::check` from a command host through `run_command`, and `crates/rimz/src/harness/schedule/launch.rs::spawn` for a loop launch child) also pass through `drop_room_identity`, so they carry no `RIMZ_WORKFLOW_RUN`; room birth blanks `RIMZ_WORKFLOW_RUN` in `crates/rimz/src/room/mod.rs::RoomContext::new` beside the loop keys so a room born from a step command does not make its panes read as that step.

When `crates/rimz/src/harness/ancestry.rs::workflow_run_env` sees non-empty `RIMZ_WORKFLOW_RUN` with no non-empty `RIMZ_AGENT_KIND`, `crates/rimz/src/harness/ancestry.rs::resolve_caller` and `crates/rimz/src/launcher/context.rs::resolve_caller_from` return no calling agent without walking process ancestry, so a step command descending from a live agent's owner process never acts as that agent while a step agent (which carries both variables) resolves as itself. Under the same predicate, `crates/rimz/src/harness/ancestry.rs::LaunchFocus::resolve` returns `Keep`, `crates/rimz/src/launcher/context.rs::sender_for` returns `MessageSender::System`, `crates/rimz/src/launcher/context.rs::launch_automation` stamps fresh agent, team, and fork launches with `Automation::Workflow` (`workflow: record.origin.label()`, `step: "shell"`, `depth: Some(record.depth)`) read through `crates/rimz/src/launcher/workflow_start.rs::calling_run` (skipping a shell loop task's built-in command wrapper where `crates/rimz/src/store/workflow_run.rs::Record::runs_task_command` holds so it keeps loop standing, and failing fast if `RIMZ_WORKFLOW_RUN` is malformed or names no readable run), and `crates/rimz/src/cli/workflow.rs::caller` routes `rimz workflow run` through `StartBy::Run` (failing fast on the same condition). This standing guard is for honest workflows, not containment: a step command is a host shell command and can set its own environment.
