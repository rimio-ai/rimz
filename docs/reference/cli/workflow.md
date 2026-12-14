# Workflow CLI

`rimz workflow` starts, reads, and steers the runs of workflow scripts: a `workflow.js` in a workflow directory (a granted repository `.rimz/workflows/<name>/` item, `~/.rimz/workflows/<name>/`, an installed [pack](./packs.md)'s `workflows/<name>/`, or any directory or script file a person names; installed directories may also hold embedded `agents/` and `subagents/` definitions), replayed by RimZ over the answers its calls got, so the run lives in its record rather than in any agent's memory. The [workflows guide](../../guide/workflows.md) teaches running one; how the engine decides is [workflow internals](../../internals/harness/workflow.md).

```sh
rimz workflow types                               # TypeScript for a workflow script's globals
rimz workflow catalog                             # installed workflows with origin, description, and args
rimz workflow validate land                       # the script loads; prints its name and description
rimz workflow try ./land --answers ./land/tries/red-gate.jsonl # replay a script, starting nothing
rimz workflow run land                            # in the current checkout
rimz workflow run review-change -w feat-x --args '{"base":"origin/main"}' --timeout 2h
rimz workflow list                                # runs still going, every room
rimz workflow list --all                          # and the runs that ended, newest first
rimz workflow show wf_0190b8172c0070008000000000000009
rimz workflow show wf_0190b8172c0070008000000000000009 3
rimz workflow wait wf_0190b8172c0070008000000000000009 --timeout 30m
rimz workflow cancel wf_0190b8172c0070008000000000000009
rimz workflow resume wf_0190b8172c0070008000000000000009 --timeout 1h
```

The [global flags](../cli.md#global-flags) apply. `show`, `wait`, `cancel`, and `resume` take run ids alone (`wf_` and 32 hexadecimal digits), which `run` prints and `list` shows, and work from any directory: a run id resolves across every room on the machine. A run id found in no room refuses with `unknown workflow run <id>` (exit 2).

A run is `running` until it ends `done` (the script returned), `failed` (the script threw, or the run hit a bound), or `canceled`.

## Targets

`run` and `validate` take `<NAME|DIR>`:

- A single path component is a name: first `<project_root>/.rimz/workflows/<name>/` at the room's project root (or the resolved workspace's project root for roomless verbs, never a linked worktree or a `cwd` argument), else the directory of that name under `~/.rimz/workflows/`, else the `workflows/<name>/` an installed pack ships. A granted repository copy wins over home and packs, and the home copy wins over packs; an excluded pack copy is skipped, and two packs that ship the name refuse with the conflict. Symlinks at `.rimz/workflows` or `.rimz/workflows/<name>` that are dangling or resolve outside the canonical `.rimz/` target are refused without reading their target, naming the link. A claiming repository folder whose `workflow:<name>` item is held (`new`, `changed`, or `unreadable`) refuses without stepping aside to a same-named home or pack copy, printing the grant command (`rimz trust grant workflow:<name>`); a refused `.rimz/workflows/<name>` link also refuses `<name>` with the link refusal. A name nothing claims refuses with `<name>: no workflow of that name in .rimz/workflows/, <home>, or an installed pack`. A folder whose name uses only ASCII letters, digits, `_`, and `-` may hold [workflow-embedded definitions](../definitions.md#workflow-embedded-definitions) under `agents/` and `subagents/`; an installed folder outside that set that holds `agents/` or `subagents/` refuses at seal (start, `resume`, or `validate`) with a rename error.
- Anything else is a directory, read as its `workflow.js`, or one script file. A run records the absolute path. A directory started by path that holds `agents/` or `subagents/` refuses at seal (start or `resume`) with `<dir> holds embedded definition tree(s) ...; install this folder under .rimz/workflows/, <home>, or in a pack and start it by name`.
- A directory that holds `workflow.toml` and no `workflow.js` refuses with `<dir>/workflow.toml is a table-format workflow, a format RimZ no longer runs; write its steps as a script in <dir>/workflow.js (`rimz workflow types` prints the globals a script calls)`. A directory with both runs `workflow.js`.

## Run a workflow

`rimz workflow run <NAME|DIR> [-w <WORKTREE>] [--args <JSON|->] [--timeout <DURATION>] [--max-launches <N>] [--give-up <WHEN>] [--skip-capacity] [--detach]`

| Argument or flag | Meaning |
| --- | --- |
| `<NAME\|DIR>` | The workflow ([targets](#targets)). |
| `-w, --worktree <WORKTREE>` | Run in this RimZ-owned worktree instead of the current checkout, created from the configured base when missing, as an agent launch's `-w` creates one. A linked worktree of that name that RimZ does not manage is entered only on confirmation at a terminal. |
| `--args <JSON\|->` | The script's global `args`, any JSON value, or `-` to read the JSON from stdin (for example `--args - < job.json` or a heredoc; only the exact token `-` reads stdin, so `-1` and `"-"` stay inline values). Without it `args` is `undefined`. A value that is not JSON, empty or whitespace-only stdin, or `-` when stdin is a terminal exits 2 (naming stdin as the source when `-` was given). When the workflow declares `meta.args` (a [type string](#type-strings)), start args are checked against it (strict on unknown keys on object shapes and closed on `{}`, while `object` stays open; absent args check as `{}`, and any passed value including `null` checks as passed), while the script sees `args` as passed. |
| `--timeout <DURATION>` | Fail the run after this much active time (`90m`, `2d`). Pauses while any open `agent` or `team` step waits on the user (so a run with an unanswered question lives until answered or canceled). Without it the run has no timeout. |
| `--max-launches <N>` | The most agent and team launches the run may make, restarts included. The default is 50. A call that would launch past the cap ends the run failed, with `call <n> would launch past the run's launch cap of <cap>`. |
| `--give-up <WHEN>` | When a capacity hold gives up, at a step whose `workflow` call sets no `give_up` of its own: a [workflow time](#workflow-times), resolved when the run is created. |
| `--skip-capacity` | Launch past every capacity hold instead of waiting. `resume` keeps the run's choice. |
| `--detach` | From an agent: the run owes the agent no [report](#the-report) when it ends; join it with [`workflow wait`](#workflow-wait) instead. From a shell it changes nothing. |

A start needs an existing room (`rimz start` creates one). Before it writes anything, it refuses:

- a start from an agent, from a loop task, or from a step command of a run an agent or a loop task started, of anything but an installed workflow by name: `<target>: an agent starts only a workflow in .rimz/workflows/, <home>, or an installed pack, by its name; run this directory from your own shell, or move it there or install its pack` (`a loop task` for a task);
- a start from an agent or from a step command past the depth limit ([starters and depth](#starters-and-depth));
- a start from a step command whose `RIMZ_WORKFLOW_RUN` is malformed or names no readable run record: it exits 1 with the reason and creates no run rather than falling back to a start by hand;
- a RimZ home the detached engine cannot write: it opens the home-wide start lock, `~/.rimz/loops/throttle.lock`, for write without taking it, and exits 1 with `nothing was started` and the cause when the open fails. A read-only home, for example inside a provider's command sandbox, adds `this command cannot write the RimZ home` and the [sandbox remedy](./shell.md#inside-a-providers-command-sandbox). `cancel` and `resume` check the same lock (`nothing was canceled`, `nothing was resumed`).
- a path directory that holds `agents/` or `subagents/`: `<dir> holds embedded definition tree(s) ...; install this folder under .rimz/workflows/, <home>, or in a pack and start it by name` (an unsafe installed folder name holding `agents/` or `subagents/` refuses with a rename error; a `workflow` call by `path` into a folder holding `agents/` or `subagents/` fails its call `invalid` with the same path refusal, and one by `name` with an unsafe folder name fails `invalid` with the rename error);
- a script that does not load (including a malformed `meta.args` schema), with its reason, leaving no run home;
- args that do not fit the workflow's `meta.args` schema (`the workflow's args do not fit its schema: <misfit>`), leaving no run home.

Then it creates the run and advances it in this process as far as it goes before it prints:

1. The run id. This line keeps its scripting format.
2. `→ rimz workflow show <run>`.

The run's agents, commands, and watches go on without the command: whatever ends a step wakes the run ([internals](../../internals/harness/workflow.md#wakes)).

### Starters and depth

A start from a living agent is started by that agent, recorded by its kind and launch id. A start by hand from a user shell has no starter (`hand`, depth 0). A loop task's fire is the task's (`task`, depth 0). A start from a `shell` step command (non-empty `RIMZ_WORKFLOW_RUN` with no non-empty `RIMZ_AGENT_KIND`) carries the calling run's starter, records the calling run id in `parent_run`, sits at the calling run's `depth + 1`, and reports its ending to nobody (even after `resume`). Because it carries the calling run's starter, a path or directory target is allowed only when a person started the calling run's chain, and a task-started chain keeps carrying the fire's variables in its step commands.

A run started by an agent sits one deeper than the run whose `agent`, `team`, or `shell` step launched that agent (or launched the agent that launched it), or at depth 0 when no run did. A run started by a step command sits one deeper than the calling run, whoever started the chain. Any start deeper than `[agents] max-workflow-depth` (default 3, [configuration](../../guide/configuration.md#agent-launch-chains)) refuses with exit 1: `this run would sit <N> deep, past [agents] max-workflow-depth = <limit>; nothing was started`. A script's own `workflow` call runs inside its run and adds no depth.

### Workflow times

`--give-up` and a `workflow` call's `give_up` take one spelling, and refuse any other value with `"<value>" is not a workflow time; give a duration (8h), HH:MM, <weekday> HH:MM, a date (2026-11-14), a date-time (2026-11-14 09:00), or a timestamp (2026-11-13T21:00:00Z)`.

| Form | Example | Instant |
| --- | --- | --- |
| Duration | `8h`, `90m`, `2d` | That long after the time resolves. Units `s`, `m`, `h`, `d`, at most `365d`. |
| `HH:MM` | `18:00` | The first such time strictly after the time resolves. |
| `<weekday> HH:MM` | `fri 18:00` | The first such day and time strictly after the time resolves. |
| `YYYY-MM-DD HH:MM`, `YYYY-MM-DDTHH:MM[:SS]` | `2026-11-14 09:00` | As written. |
| `YYYY-MM-DD` | `2026-11-14` | Midnight at the start of that date. |
| RFC 3339 timestamp | `2026-11-13T21:00:00Z` | As written, in its own offset. |

Every form but a duration and a timestamp reads in the system time zone. A time resolves once, when the run (or the call) starts.

### The report

A run an agent started without `--detach` owes that agent its outcome. When the run ends, the agent gets one `WORKFLOW_REPORT` message from `@rimz`, parked for its next turn boundary:

```text
workflow run <run> (<workflow>) ended <done|canceled|failed>
result <json>
checkout <path> on branch <branch>
history: rimz workflow show <run>
```

The `result` line appears for a run that returned a value other than `null`, a `reason <reason>` line in its place for a failed run, and the branch when the checkout is on one. When a failed run's ending carries a step number, the history line names that step (`history: rimz workflow show <run> <n>`). An agent that ended before the run did is sent nothing. A report that did not land stays owed, and the tick wakes the run to deliver it again. A resumed run that ends again sends the agent a second report. A loop task's run reports to its task's history instead ([loop tasks](#loop-tasks)).

### The run home

A run lives under `~/.rimz/ws/<workspace-dir>/owned/workflow-runs/<run-id>/`:

| Entry | Holds |
| --- | --- |
| `record.json` | The run's state, the one truth the engine reads: its origin, checkout, `args`, bounds, open steps, starter, optional `parent_run`, depth, and ending. |
| `answers.<generation>.jsonl` | One line per answered call, in call order: the call's number, block, summary, time (`at`), parent call, open time, input, generation attempt count, settled step facts (`agent`, `seats`, `board`, `at_timeout`, `last_look`, `dropped`), and its result or failure. A result or input over 64 KiB is kept in its own file under `results/`; a missing input sidecar never blocks replay. On `resume`, kept `dropped` lists are filtered to calls that replay's engine dropped when the call closed with the same `block` (refreshing surviving summaries). |
| `calls.<generation>.jsonl` | Display log for returned nested `workflow` calls, written in the same commit as the pass that closes the call, kept by `resume` only for calls whose `digest` still settles from the kept answers (with `dropped` filtered to calls that replay's engine dropped when the call closed with the same `block`, refreshing surviving summaries), and never fed to the script as an answer (`workflow show`, each pass, and `resume` read it; malformed lines are skipped with a warning). |
| `journal.jsonl` | The run's history beside its answers: each `phase` and `log`, each start of a step's work and each stop, and the ending. |
| `files/<generation>/` | The sealed copies of the scripts the run reads: its own, sealed at the start and at each resume, and each workflow a `workflow` call runs. An edit to the workflow directory reaches a run only through `resume`. |
| `steps/<n>/` | A command step's directory: `context.json` and `output.log`. |
| `shared/` | The run's shared folder (`RIMZ_WORKFLOW_SHARED`), created at mode `0700` before a command step starts, kept across `resume`, and removed with the run's home. |

### Environment

A `shell` call's command runs through `sh -c` in its body's base (the run's checkout joined with any enclosing `workflow` calls' `cwd`), joined with the step's own `cwd`, with:

| Variable | Value |
| --- | --- |
| `RIMZ_WORKFLOW_RUN` | The run id. |
| `RIMZ_WORKFLOW_DIR` | The step's directory. Its `context.json` holds `{run, step, args, input}`: the run (or the calling workflow's) `args` and the call's `input`. |
| `RIMZ_WORKFLOW_FILES` | The sealed copy of the calling script's directory, so a script reads the files beside it as `"$RIMZ_WORKFLOW_FILES"/checks/notes.py`. |
| `RIMZ_WORKFLOW_SHARED` | The run's `shared/` folder, shared by step commands (nested `workflow` calls included). Agents and teams the run launches do not receive this variable; a step may hand a path in the folder to an agent the run launches (through its output and the prompt), and the agent writes there as it writes under RimZ's state root ([provider sandbox isolation](../../guide/security.md#provider-sandbox-isolation), [sandbox internals](../../internals/sandbox.md#provider-command-sandboxes)), subject to the provider's own write mode. |

Whichever process starts or wakes the run, a `shell` step command runs on the host outside any caller's mount view and drops inherited `RIMZ_CHANNEL`, `RIMZ_WORKTREE_PATH`, every `RIMZ_AGENT_*` and `RIMZ_LOOP_*` variable, `RIMZ_RUN_ID`, `RIMZ_TEAM`, `RIMZ_LAUNCH_GROUP`, `RIMZ_LAUNCH_ORDINAL`, `RIMZ_WORKFLOW_RUN`, `RIMZ_WORKFLOW_STEP`, `RIMZ_ISOLATION`, `RIMZ_SANDBOX_HOST_PATHS`, `RIMZ_HOST_MNT_NS`, `RIMZ_HOST_RELAY`, `ZELLIJ_PANE_ID`, and `TMUX_PANE` for every starter before adding the room pin, the `PATH` the room's terminal saved, `RIMZ_WORKTREE_PATH` set to the run's checkout, and `RIMZ_WORKFLOW_RUN`. A task-started run's commands also get that fire's own `RIMZ_LOOP_TASK`, `RIMZ_LOOP_FIRE`, `RIMZ_LOOP_TRIGGER`, `RIMZ_LOOP_BOOKED_BY`, and `RIMZ_LOOP_ON` ([loop](./loop.md)). Inside a step command (non-empty `RIMZ_WORKFLOW_RUN` without non-empty `RIMZ_AGENT_KIND`), RimZ resolves no calling agent even if the process descends from a live agent's owner: `rimz message` sends as system (`rimz`), agent, team, and fork launches keep the user's focus, open with no launching pane, and carry the calling run's workflow automation stamp (`step: "shell"` and the run's `depth`, failing fast when `RIMZ_WORKFLOW_RUN` is malformed or names no readable run), and `rimz workflow run` starts a nested run under the calling run's standing. This guards honest workflows rather than containing a command that alters its own environment. A launch an `agent` or `team` call makes carries both `RIMZ_AGENT_*` and the run's pin (run, step, attempt) in its supervised run record and its environment, so a step agent resolves as itself.

## `workflow list`

`rimz workflow list [--all] [--json]` lists the runs still going across every room, and with `--all` the runs that ended too: the runs that wait on the user first, then the rest newest first. The table has `RUN`, `WORKFLOW`, `STATE`, `OPEN` (the count of open steps), `STARTED` (the run's age, as `4m ago`), and `CHECKOUT`. A workflow started by name shows its name, by path its path. `--json` prints the run records.

## `workflow catalog`

`rimz workflow catalog [--json]` lists every workflow name in the installed set (claiming `<project_root>/.rimz/workflows/<name>/` folders and refused `.rimz/workflows/<name>` symlinks at the resolved workspace's project root, directories under `~/.rimz/workflows/`, and non-excluded installed [pack](./packs.md) `workflows/<name>/` entries whose name does not start with `.` and that carry `workflow.js` or `workflow.toml`, the same claims `rimz workflow run` resolves), in name order and keyed by folder name rather than `meta.name`. It reads each runnable script's leading `meta` statement as data without running the script, never reads a held (`new`, `changed`, or `unreadable`) repository workflow's script or a refused symlink target, and needs no room. Excluded pack items and unreadable pack `workflows/` directories are not in the installed set (`rimz packs` reports them).

Human output prints one block per workflow: a header `<name> [<origin>]` (where `<origin>` is `repo`, `repo, overrides home[, <pack>, ...]`, `repo, overrides <pack>[, ...]`, `home`, `pack: <pack>`, `home, overrides <pack>[, ...]`, or `conflict: <pack>, ...`; a held repository copy appends `, held: <new|changed|unreadable>` without stepping aside to a machine namesake), the description indented below it, and `args:` showing the `meta.args` [type string](#type-strings) verbatim with its line breaks preserved (or `no args declared` when `meta` has no `args`). A held repository workflow, a refused `.rimz/workflows/<name>` symlink (shown with `origin: repo`), a directory with no `workflow.js`, a table-format `workflow.toml`, an unreadable script, a `meta` that does not parse, or a pack conflict still gets a row showing `error: <reason>` in place of the description and args. Terminal output escapes control, line-separator, and bidirectional characters per line so multi-line `args` keep their lines safely. An empty installed set prints a one-line empty state (`No workflows installed.` followed by `.rimz/workflows/<name>/workflow.js`, the RimZ home's `workflows/` folder, and `rimz packs install crew`). The command exits `0` whenever the installed set loads (error and held rows included), and exits `1` only when project trust inspection or reading `~/.rimz/workflows/` fails.

`--json` prints a JSON array in name order with raw (unescaped) strings (`[]` when empty). Each object carries `name` (the installed folder name) and `origin` (`"repo"`, `"home"`, `"pack"`, or `"conflict"`): `"repo"` adds `overrides_home: true` when it overrides a home copy (omitted when false) and `overrides` (array of overridden pack names, omitted when empty), `"home"` adds `overrides` (array of overridden pack names, omitted when empty), `"pack"` adds `pack`, and `"conflict"` adds `packs` (claiming pack names). A row with a held repository copy adds `repo_held` (`"new"`, `"changed"`, or `"unreadable"`, omitted otherwise). A readable entry carries `description` and optional `args` (omitted when `meta` declares no `args`); an error entry (including a conflict or held repository copy) carries `error` instead.

## `workflow show`

`rimz workflow show <RUN> [STEP] [--full] [--json]` prints a run overview or one step's details. Every human timestamp resolves in the configured `timezone` (`machine_config().time_zone()`); `--json` keeps RFC 3339 UTC timestamps. Neither human view prints raw JSON.

The run view (`rimz workflow show <RUN>`) opens with a four-line header: the run id, `<workflow> · <state> <duration>` (plus `· N of M steps failed` when any step failed), `checkout  <path>`, and `started   <timestamp> · launches <n> of <cap>` (plus `· timeout <duration>` when stored, else `· gives up <clock>` when an expiry is set; while an open run's timeout is paused by a waiting step, this prints `· timeout <duration> paused since <clock> (step <n> waits on you)` or `· timeout paused since <clock> (step <n> waits on you)` instead of a stale expiry). Steps print in call order under `── <phase> ───` rules on a fixed grid showing the run-wide step number, state glyph (`✓` done, `✗` failed, `▸` running, `○` held, due, or starting), block (`agent`, `team`, `shell`, `watch`, `workflow`, `schedule`, `now`, `sleep`), what ran (`label` names `shell` and `watch` rows when set; `sleep` rows print their `for` duration; `agent` and `team` rows add handle and provider; nested steps indent under their `workflow` call; `now` rows print faint with no result), start clock (`HH:MM`), and duration. Step rows never fold under the human history list rule: each row is one script call addressed by its run-wide step number, and that number is part of its key.

Each step's value uses the readable value form: strings print as text, numbers and booleans as written, `null` as faint `—`, objects as aligned `key  value` lines (collapsing nested objects and arrays in the run view to `<N> fields` or `<N> items`), watch readings as `key=value` pairs (run view) or `key  value` lines (step view), plain agent and team reports as lightly rendered Markdown (keeping code-span backticks and omitting link targets), and non-JSON shell stdout as text. A succeeded step shows at most two wrapped result lines (appending `+N more lines` or `+N more fields`), and an exit-0 shell step with empty stdout or a succeeded `sleep` step prints none. A failed step prints its reason whole and wrapped, adding the last non-empty log line for a shell failure, the agent's timeout state and stopped children for a timed-out launched agent or team step, and the newest false look's time and readings for a timed-out watch. An open step reads live agent state from the room projection (`at rest`, `mid-turn`, `waits on you`, or `state unknown` when no live room or turn state is available; on a team step, an asking seat supplies the state and focus target while the leader stays the step's identity); an open `sleep` step prints `sleeping until <clock>`; an open `workflow` call whose timeout is paused prints `running · timeout paused since <clock> (step <n> waits on you)`; a held step prints its hold age and reason, and a room hold adds its give-up clock when set. When the run has ended, an ending block (`✓ returned`, `✗ failed at step <n>`, `✗ failed`, or `○ canceled`) follows, then `→` next commands: the step view of the first failed step (else the first open step), plus `→ rimz workflow resume <run>` on a failed or canceled run while resume's liveness check passes.

On narrow terminals, widths from 80 to 99 columns shrink the name column; under 80 columns `START` and agent providers drop and commands cut from the left; under 50 columns what ran moves to the first result line. When stdout is not a terminal, output uses the 100-column layout with no color.

The step view (`rimz workflow show <RUN> <STEP> [--full]`) prints the run id, `<workflow> · step N of M[ · <phase>]`, the step title and timing (noting `paused since <time>`, plus `(step <n> waits on you)` on an enclosing `workflow` call, while an open step's timeout is paused), and the applicable sections under `── <Title> ───` rules: `Why it ended` (failure reason, timeout agent and child states, printing a team step's asking seat beside its question, team board stage, or watch last look), `Now` (live state of an open step, or `sleeping until <timestamp>` for an open `sleep`), `Output` (always whole; omitted for a succeeded `sleep`; shell steps add `log  last 20 of N lines` when the log differs from stdout, marking lines cut at 64 KiB with `…`), `Steps` (a `workflow` call's child steps, including steps `stopped with the call`), `Conversation` (up to the last 6 entries from the RimZ transcript across all origins, bounded to `[opened, settled]` on a settled step, omitting the step's prompt and report in human output and never folding the newest entry), `Input` (fields in stored order, folding values past 20 lines to the first 12 unless `--full`, keeping paths such as `cwd` and single-line `command` unwrapped), and `Agent`, `Seats`, or `Files` (paths and commands stay unwrapped). It also resolves steps dropped by a closing `workflow` call (naming the closing call without inventing a phase or parent) and steps in `ended.open` (`stopped with the run`, or the run-ending failure such as the launch cap). Next commands print last: `→ rimz agents focus <target>` for a live bound open step, `→ rimz transcript @<session> --all -n 0` and `→ rimz agents history @<session>` for settled agent and team steps when they resolve, or `→ rimz workflow show <run> <child>` for nested calls, adding `--root <room>` when the run lives in another room. `--full` requires `STEP` and unfolds long input fields and older conversation entries; `--full` has no effect under `--json`. A non-positive-integer `STEP` or `--full` without `STEP` exits 2; a step number absent from the run exits 1 with `run <id> has no step <n>; its steps are <a> to <b>` (or `run <id> has no step <n>; it has no steps yet`).

`--json` prints every field whole. The run view prints `{record, run, steps, next}`: `record` as stored, `run` (`id`, `workflow`, `state`, `checkout`, `started`, `ended`, `took_ms`, `launches`, `timeout`, optional `timeout_paused`, `failed_steps`, `ending`), `steps` (every answered, display-log, and open step in number order, with `settled` for the wire `at`, stored step facts including `at_timeout.agent`'s classified `handle` and `provider` when present, view-time fields `state`, `took_ms`, `label`, `hold`, `live`, `until` on open `sleep` steps, `timeout_paused` on open steps with a paused timeout, `view`, and `last_message` on failed agent or team steps), and `next` (`[{command, reads}]`). The step view prints `{run, step, conversation?, log?, steps?, next}`, where `step` includes `last_message` on every agent or team step, `conversation` holds the last 6 unfiltered transcript entries with `origin`, `log` holds `{path, lines, tail}`, and `steps` holds a `workflow` call's own steps.

## `workflow wait`

`rimz workflow wait <RUN>... [--any] [--timeout <DURATION>] [--json]` blocks until the named runs end. It reads the run records every half second, changes nothing durable, and holds nothing open. Without `--any` it returns once every run has ended, and with `--any` once the first has. It also returns as soon as a step of any run waits on the user (an open agent or team step whose agent asks or awaits the user). From an agent, it returns when a prompt for that agent is queued, printing the stop line `rimz teams wait` prints. `--timeout` bounds the wait, and the runs still going are left running.

It prints one line per run: `<run> (<workflow>): done → <result>`, `failed at step <n>: <reason>` (or `failed: <reason>` when no step carries the failure), `canceled`, `step <n> waits on you`, or `still running`. `--json` prints an array of `{id, outcome, step, ended, exit}`, `outcome` one of `ended`, `waits_on_user`, or `running`.

| Exit | When |
| --- | --- |
| `0` | Every awaited run ended `done` (with `--any`, the first to end did). |
| `1` | An awaited run ended `failed` or `canceled`. |
| `2` | An unknown run id. |
| `3` | A step of an awaited run waits on the user. |
| `75` | A prompt for the calling agent is queued. |
| `124` | `--timeout` passed. |

## `workflow cancel`

`rimz workflow cancel <RUN>` ends the run `canceled` and stops its work: its launches through the agent tree stop, and its commands' process groups. A run that already ended stays as it ended. It prints `canceled workflow run <run>`.

## `workflow resume`

`rimz workflow resume <RUN> [--timeout <DURATION>] [--max-launches <N>]` runs an ended run again from the first call that must run, keeping the answers of the calls before it. It seals a fresh copy of the run's script under the same name-lookup and trust rules at the room's project root (so an edit made since reaches the resumed run once re-granted, while a held repository copy refuses with its grant command without stepping aside to a home or pack copy). `--timeout` sets a new timeout counted from now (without it the resumed run has none), clearing any paused timeout mark, and `--max-launches` sets a new launch cap. It refuses a run that has not ended, one that ended `done`, and one with a launch or a command still alive. It prints `resumed workflow run <run>` and `→ rimz workflow show <run>`.

## `workflow validate`

`rimz workflow validate <NAME|DIR>` checks that the [target](#targets)'s script loads as an ES module (its `meta` first, parsing any `meta.args` [type string](#type-strings), a default-exported function, and any static relative helper imports resolved inside the directory) and prints `<name>: <description>` (without printing `meta.args`; use [`rimz workflow catalog`](#workflow-catalog) to list installed workflows and their `args`). A held (`new`, `changed`, or `unreadable`) repository workflow refuses with its grant command without falling through to a same-named home or pack copy. A script that does not load or a held repository workflow exits 1 with `<path>: <reason>` or the held refusal. For an installed name it also checks the resolved workflow's [embedded definitions](../definitions.md#workflow-embedded-definitions): any failing definition, embedded definition reaching a held repository item (refusing with its grant command), unreadable embedded tree, or unsafe folder name holding `agents/` or `subagents/` exits 1 with `<path>: <error>` or the held refusal (matching launch refusals, and `rimz agents validate` for home and pack copies, or the seal rename refusal when the tree holds no files). A directory named by path that holds `agents/` or `subagents/` exits 1 with the refusal a start by that path meets.

## `workflow types`

`rimz workflow types` takes no argument and prints the script form and TypeScript declarations for the globals of a workflow script: `args`, `file`, `brief`, `pipeline`, `parallel`, `onCause` with `CallCause`, `pool`, `dag`, `check`, `ms`, `reads`, `phase`, `log`, `describe`, `cases` with its `Case` and `CasesResult`, `poll`, the eight blocks (`agent`, `team`, `shell`, `watch`, `workflow`, `schedule`, `now`, `sleep`) with the object each takes and the result each gives, and the `Failure` an awaited call throws. Each block's object and result, and the failure, are printed from that type's own schema, so every field a script may pass is declared; each MCP tool's own argument schema and field wording live separately in the MCP catalog ([MCP tools](./mcp.md)). The fields a script may not pass, which tell RimZ when to wake a calling agent or belong to a script's own run, are left out: `report` of `agent` and `team`, `on` and `check_in` of `shell`, `check_in` of `watch`, and `worktree`, `max_launches`, and `detach` of `workflow`. A script's `schedule` of a `workflow` carries an installed `name` (without `path` or `script`, keeping `cwd`, `give_up`, and `skip_capacity`; `cwd` on a booking names a checkout root and is mutually exclusive with top-level `worktree`) as its `arguments`, where the MCP `schedule` tool carries the `workflow` tool's arguments. It reads no workflow and needs no room.

## `workflow try`

`rimz workflow try <DIR|FILE> [--args <JSON|->] [--answers <FILE>]` replays a workflow script over answers written by hand and starts nothing: no agent, command, watch, or run, and no room is needed. A directory is read as its `workflow.js`, and `file()`, `check()`, and static relative imports read inside that directory. A single file has no directory, so its `file()` and `check()` calls throw and its static imports fail to load. A `workflow` call reads the script it names as a run does: an installed name's (resolving granted `.rimz/workflows/` at the resolved workspace's project root before home and packs, and refusing a held repository copy with its grant command without stepping aside to a home or pack copy), or a path's against the directory of the script that makes the call (a single file's parent), refusing a table-format directory with the sentence of [Targets](#targets) and refusing a path call (or unsafe installed name) to a folder holding `agents/` or `subagents/` with the refusal of [Run a workflow](#run-a-workflow). Inside a repository workflow reached through a nested `workflow({ name })` call, a `workflow({ path })` call that leaves the workflow folder (or passes an absolute path, or follows a symlink outside the folder) refuses and advises calling another workflow by `name`; a top-level `rimz workflow try <DIR|FILE>` stays a live by-path replay. Because `try` runs with no checkout, it does not check a `workflow` call's `cwd`.

| Argument or flag | Meaning |
| --- | --- |
| `<DIR\|FILE>` | The workflow directory, or one script file. |
| `--args <JSON\|->` | Any JSON value, the script's `args` (`-1` and `"-"` included), or `-` to read the JSON from stdin (only the exact token `-` reads stdin). Without it `args` is `undefined`. An inline value that is not JSON exits 2 with `` `--args` is not JSON: <error> ``; `-` with a terminal stdin, empty or whitespace-only stdin, or non-JSON stdin exits 2 naming stdin as the source. |
| `--answers <FILE>` | JSON Lines: the n-th line answers the script's n-th call, as `{"result": <value>}` or `{"failure": {"cause": <cause>, ...}}` with the fields of a `Failure`, its cause one a call can carry (`exit`, `died`, `timeout`, `capacity`, or `invalid`). A failure without `reason` gets one naming its cause; the call's `block` and `step` are filled in. Blank lines are skipped. Without the flag every call is left unanswered. |

A workflow script is an ES module. Its entry file starts with `export const meta = { name, description }` (plus an optional `args` [type string](#type-strings) as a string literal or a backtick template literal without `${...}` substitution, strict on unknown keys on listed-field shapes and closed on `{}` while `object` stays open; omitted start args check as `{}`, and explicit top-level or booked values including `null` check as passed, while a nested `workflow` call treats `args: null` as omitted), a plain literal read without running anything, nested at most 64 deep, and ended by `;`, the end of the file, or a line break before a line that does not continue it (one that starts with `(`, `[`, a backtick, `.`, `?`, `,`, `=`, a binary operator, `in`, or `instanceof` is refused with its line). A script passed inline through `workflow({ script })` may omit `meta`; when it carries one with `args`, nested calls check against it too. The entry file exports its flow as `export default async function () { ... }` (any function, sync or async; the engine calls it with no arguments and takes its return value as the run's result). Other `export` statements are allowed in any file. Any file in a directory workflow may import helper files inside that directory with static relative `import` statements (`./` or `../`, resolved lexically against the importing file's path; non-relative specifiers, paths or symlinks that leave the workflow directory, missing files, directories, and import attributes fail to load, and dynamic `import()` rejects when run). Every file of a workflow body reaches the same globals as the entry file (the eight blocks, `cases`, `poll`, `check`, `file`, `brief`, `phase`, `args`, `pipeline`, `parallel`, `onCause`, `pool`, `dag`, `ms`, `reads`, `log`, and `describe`); redeclaring a per-body name at module top level does not load, and each `workflow` call gets its own module instances. The script has no clock but the `now` block (`Date.now()` and `new Date()` throw; `await now()` is a call whose answer is Unix epoch milliseconds, as `{"result":1764268800000}`), no time zone (a date reads and writes in UTC alone: the local getters and setters, the text forms but `toISOString`, `toUTCString`, and `toJSON`, a date built from its parts, a date from an object other than a date, and every date string but an ISO date alone, an ISO date and time with `Z` or an offset such as `+02:00`, and the `toUTCString` form throw), no randomness, and no timers outside the `sleep` block (`await sleep('15m')` takes one duration in the `timeout` grammar, records `{ "for": "<duration>" }` as its call object, survives restarts, wakes when the recorded instant passes, and resolves to `null`; a value outside the grammar fails `invalid`). Its calls are numbered in the order it makes them; a call whose object its block refuses throws a failure with cause `invalid` and takes no number. A property set to `undefined` is the same as leaving it out, in a block's call object, any object nested in it, and the options of `check`, `cases` (and each case), `poll`, and `dag`: the call records the same object and digest, and a required one reads as missing. `null` is a value, not an omission, and an `undefined` list item becomes `null`. Every block's failure reaches the script this one way: the awaited call throws a `Failure`, an `Error` whose own fields are the failure's, so a script tells one failure from another by `cause` (a `watch` that runs out its `timeout` throws one with `cause` `timeout`). A pass is capped at 30 seconds and 256 MiB, and a script past either ends `invalid`, whatever it caught after. The 256 MiB counts each call's object as well, once per call, and the bytes read from imported helper files.

`brief(path, data)` returns `file(path) + '\n\n' + JSON.stringify(data, null, 2)`, or `file(path)` alone when `data` is `undefined`. It takes `path` as `file` does without adding an extension, reads the calling body's directory, and throws a script `Error` naming `brief` when `data` is given and `JSON.stringify` yields no text. `check(path, words, options)` runs an executable file inside the calling body's workflow directory as one numbered `shell` call whose command is `"$RIMZ_WORKFLOW_FILES"/<path>` followed by each word in `words`, the path and each word shell-quoted (a plain word stays bare) and joined by single spaces; RimZ names no runner, so the file must carry its executable bit and name its own runner on its first line (for example `#!/usr/bin/env -S uv run --script`). `options` requires `outcomes` (a non-empty list of text names) and accepts the `shell` fields other than `command` (`input`, `timeout`, `label`, `cwd`); `outcomes` stays off the `shell` object and its digest. Before any call is numbered, `check` throws an `Error` in a one-file workflow, for a non-text `path`, for a `path` that is empty, absolute, or leaves the workflow directory on the path text alone (without reading the directory), for a `words` argument that is not a list of text and finite numbers, for a NUL or an unpaired surrogate in `path` or `words`, for missing or malformed `outcomes`, or for `command` in `options`; any other bad field receives the `shell` block's refusal. On exit 0, `check` parses the stdout the result carries (the last 64 KiB of stdout) as one JSON object whose own `outcome` is text and among `outcomes`; otherwise it rejects with a `Failure` carrying `block: 'shell'`, `cause: 'invalid'`, `step`, `code`, `stdout`, `output`, and a `reason` naming the broken rule (not JSON, not an object, no text `outcome`, or an `outcome` outside the list, naming it and the list) and the log path, leaving the answer line as the command's result. A failed command (`exit`, `timeout`, and the rest) rejects as `shell` does. `describe(failure)` is pure (makes no call) and returns a plain object of `failure`'s own enumerable fields without `stdout`, keeping `output`, and setting `reason` from `message` when absent; a non-object value (`null` included) gives `{ reason: String(failure) }`.

`onCause(causes, handler)` is pure (makes no call) and returns a function for `.catch(...)`. `causes` is one catchable cause (`exit`, `died`, `timeout`, `capacity`, or `invalid`) or a non-empty list of them, copied at the call; any name outside those five, an empty list, or a non-function `handler` throws an `Error` at the call. When called with a value the engine would end a run on as a block's failure (own `block`, `cause`, and `reason` fields that read as a `Failure`) whose `cause` is in `causes`, the returned function gives `handler(failure)`; anything else (a failure of another cause, a plain script error, or `new Error('x', { cause: 'timeout' })`) is rethrown as the same value. A handler that returns or resolves to the failure itself throws an `Error`.

`pool(slots)` is pure (makes no call) and returns `withSlot(fn)`. `slots` is a positive whole number of anonymous zero-based slots (`0` to `slots - 1`) or a non-empty list of distinct non-empty text slot names, copied at the call; anything else throws an `Error` at the call. Each `withSlot(fn)` takes the first free slot in list order (or waits until one frees), calls `fn(slot)`, and returns what `fn` gives; when `fn` settles (a synchronous or asynchronous throw included), the slot passes straight to the longest waiter so a caller arriving in between cannot run past the cap, and a throw from `fn` rejects that `withSlot` call alone.

`parallel(tasks)` calls every task and gives their results in list order, and `pipeline(items, ...stages)` runs each item through the stages in turn and gives one result per item in item order. `dag(items, lane, { id, after })` runs each item's `lane(item, deps)` once every item named in its `after` list has settled (`deps` being their results in `after` order) and gives the results in item order; the third argument is optional, with `id` defaulting to `item => item.id` and `after` to `item => item.after ?? []`. Before any lane starts, `dag` takes `items` whole, reads each item's `id` and `after` once, and throws an `Error` for a non-list `items`, a non-function `lane`, unknown options, a non-text or duplicate `id`, a non-list `after`, an unknown dependency `id`, or a cycle (self-dependencies included). Lanes with no dependencies start in item order; a lane that throws fails its dependents with the same thrown value (the first failed dependency in `after` order when several failed) without calling them. All three (`parallel`, `pipeline`, and `dag`) wait for every task or lane to settle, then throw the first failure in list or item order (block failures and a script's own throw, `undefined` included), and a script that catches that throw goes on.

`ms(duration)` gives the milliseconds of a duration in the grammar `timeout` takes (`ms('30m')` is `1800000`). `reads(when, readings)` gives whether a condition reads true over readings such as a `watch` result's, decided on the walk a watch fires on: `true`, `false`, or `null` for unknown. Both are pure: they make no call and take no number, and each throws an `Error` for a duration, a condition, or readings that do not parse. A condition in a script is three-valued like the `watch` tool's: a key absent or `null` is not read, `unread || true` is true, `false && unread` is false, and `!unread` is unknown.

`phase(title)` names the run's stage from there until the next `phase`, and every call made after it carries the title. `log(message)` is one narrator line. Both are display alone: they make no call, take no number, need no answer, and give back `undefined`. Each throws an `Error` for an argument that is not a string: `` `phase` takes its title as text `` or `` `log` takes its line as text ``. The text a pass keeps of them counts toward its 256 MiB cap.

`cases(list, options)` watches until a case of `list` wins and gives `{ outcome, readings }`: the `outcome` of the winner and the readings of the look it won on. A case is `{ when, outcome, for }`. The winner is the first case, in list order, whose `when` reads true, so an outcome case not read yet is passed over. A case with no `outcome` waits: while it reads true, or is not read yet, no case after it wins. A case with `for`, a duration, wins only once that long passes without it reading false or a case before it reading true: `cases` watches for either, with `for` as the watch's `timeout`, and a timeout means it held, so a stretch with those keys unread counts toward the hold. The look after a kept hold returns the case when it still wins and goes on with the case that does when not, and a hold that breaks (a case before it reads true, such as a PR merged mid-hold) looks again from the top. `options` takes `label` and `cwd`, which go to each watch, and `timeout`, one deadline for the whole call: each watch is given the time left (a hold its `for` when that is shorter), read by a `now` call before it and rounded up to whole seconds, and a watch that runs out the deadline throws its `timeout` failure from `cases` (a `cases` timeout is script arithmetic over `now` and never pauses for a user wait). Without `timeout` it makes no `now` call and a look has no `timeout`. Its calls are those `watch` and `now` calls, and it decides on their answers with `reads` alone. It throws an `Error` before any call for a `list` that is not an array or is empty, a case with no `when`, a key a case or `options` does not take, a `when`, `for`, or `timeout` that does not parse, a `for` on a waiting case, and a list with no `outcome`. It throws one too after a look whose readings no outcome case reads true on, which only a hand-written answer can give.

`poll(probe, options)` calls `probe()` until `until(result)` is true and returns that result. `options` takes required `until` (a function of the probe's result), required `every` (a duration in the `timeout` grammar, such as `5m`), and optional `timeout` (a duration in the same grammar), with no other key. Without `timeout`, it makes no `now` call and sleeps `every` after each miss. With `timeout`, one deadline for the whole call is set from a `now` call before the first probe (a `poll` timeout is script arithmetic over `now` and never pauses for a user wait); each miss reads `now`, throws a `Failure` with `block: null`, `cause: 'timeout'`, `reason` naming the timeout, and `step` set to that first `now` call's number when nothing is left (so `onCause('timeout', ...)` catches it and `rimz workflow resume` re-runs the whole `poll` with a fresh deadline), and otherwise sleeps `every` or what is left rounded up to whole seconds when shorter. Each probe's calls, each `now`, and each `sleep` stay visible as recorded steps; a failure or throw from `probe` propagates untouched. It throws an `Error` before any call for a non-function `probe`, a non-object `options`, an unknown key in `options`, a non-function `until`, or an `every` or `timeout` that does not parse.

It prints `<name>: <description>`, then each call as `<n> <block> <summary>` followed by its answer (`  answer <json>`, `  fails <cause>: <reason>`, or `  no answer`), then how the replay ended: `returns <json>`, `fails[ at call <n> (<block>)]: <cause>: <reason>`, `throws: <message> (<file>:<line>)`, or `waits on call <n>, the first with no answer; answer it with a line like one of these:` followed by two answer lines to copy: the call's result with a placeholder in each value (`""`, `0`, `false`, `null`, a literal or a union's first member, an empty list, `{}` for `object` or `any`, or an object with its required fields), read from its block's result schema, from the call's own `schema` [type string](#type-strings) for an agent (`schema: null` gives the default agent result), and naming each key of its condition as `null` for a watch, then `{"failure":{"cause":"..."}}`. A watch with a `timeout` prints it after its condition, as `<n> watch <when> (timeout <timeout>)`. A call with nothing to tell it from another, `now`, prints as `<n> now`. A `phase` that changes the title prints as `phase <title>` and a `log` as `log <message>`, the prefix repeated on each line of a text with line breaks. Each prints before the first call the script made after it, or before how the replay ended when it made none. Answers past the script's last call add `answers <a> to <b> went unused: the script ran no further`. Any replay that ran exits 0, whatever its end. A script that cannot load (no `meta`, no default-exported function, a bad import, a syntax error, or a top-level redeclaration of a per-body workflow global) exits 1 with `<path>: <reason>`, as does an answers file that cannot be read or parsed.

## Type strings

RimZ uses compact TypeScript-style type strings as its one schema notation across every surface: a workflow's `meta.args` (as a string literal or a backtick template literal without `${...}` substitution, read without running the script), a workflow script's `agent({ schema })` (and an `agent` call carried by a script's `schedule`, where `schema: null` means no schema), and [`rimz agents --schema`](./agents.md#stay-schema-and-timeout).

| Form | Meaning |
| --- | --- |
| `string`, `number`, `integer`, `boolean`, `null`, `any` | Primitive JSON kinds and `any` (every JSON value). `integer` accepts any finite JSON number with zero fractional part (`1.0` fits). |
| `'a'`, `"a"`, `42`, `-1.5`, `true`, `false` | Literal values. String literals take single or double quotes with escapes `\\`, `\'`, and `\"`. Number literals compare numerically (`1` matches `1.0`). |
| `object` | Any JSON object, open to any keys. |
| `{}` | A closed empty object (strict checks refuse every key). |
| `{ a: T, b?: U }` | Object shape with required fields (`a: T`) and optional fields (`b?: U`, allowing absence rather than `null`; write `U \| null` to accept `null`). Field names are ASCII identifiers (`[A-Za-z_$][A-Za-z0-9_$]*`) or single- or double-quoted strings; duplicate field names are refused. Fields separate by `,`, `;`, or a newline, with an optional trailing separator. |
| `T[]`, `(A \| B)[]` | Array whose elements each fit the inner type. `[]` binds tighter than `\|`, so wrap a union in parentheses before `[]`. |
| `A \| B` | Union that fits when any member fits; mixed and overlapping members (`'a' \| null`, `'a' \| string`, `integer \| number`, `any \| T`, `'auto' \| { host: string }`) are accepted. A union cannot contain more than one object type (`object`, `{}`, or `{ ... }`) or more than one array type (`T[]`), so a misfit on an object or array descends into the single matching member and names the wrong field or element. |
| `// ...` | Line comment skipped by the parser and preserved verbatim in the answering agent's launch reminder (rendered in a fenced Markdown block with `&`, `<`, `>`, and non-whitespace control characters escaped), so comments serve as field hints. |

Nesting across `(...)`, `{...}`, and `[]` is capped at 64 levels. Parse errors carry 1-based positions (`line <L>, column <C>: <reason>`). JSON Schema objects (in `meta.args` or `agent({ schema })`) are refused with `` JSON Schema is no longer accepted; write a type string such as `{ verdict: 'pass' | 'fail' }` ``. Any string that parses as a non-empty JSON object is refused as JSON Schema with the same example and a pointer to use unquoted keys (such as `{ kind: 'ping' }`) for an object type of literals; the string `"{}"` parses as the closed empty object type. In `meta.args`, `null` is refused; in a script's `schedule` carrying an `agent`, a raw NUL byte in `arguments.schema` is refused at booking because each fire passes `--schema=<type>`.

Checking runs in two modes, both reporting the first failing path (such as `` `args.units[0].id` `` or `` `answer.verdict` ``):

- **Strict (`meta.args`)** refuses unknown keys on object shapes with listed fields and on `{}` (checked before missing required fields, naming the allowed keys or `expected no keys`), while `object` stays open. Omitted start args check as `{}`; an explicit top-level or booked value (`null` included) checks as passed, while a nested `workflow` call treats `args: null` as omitted.
- **Lenient (`agent` answers and `--schema`)** ignores unknown keys on object shapes.

```js
export const meta = {
  name: 'sweep',
  description: 'Sweep units in dependency order',
  args: `string | {
    config?: string,
    deliver?: 'branch' | 'pr' | 'land' | 'none',
    runner?: string | { agent?: string, team?: string },
    runners?: object, // open map of runner overrides
    concurrency?: integer,
    units?: string | (string | { id: string, after?: string[] })[],
  }`,
}

export default async function () {
  const claim = await agent({
    profile: 'reviewer',
    prompt: 'Review this diff',
    schema: "{ status: 'done' | 'skipped' | 'blocked', summary?: string, reason?: string }",
  })
  return claim
}
```

```sh
rimz agents launch claude --schema "{ verdict: 'pass' | 'fail', reason: string }" "Review this diff"
```

## Run signals

Each published change of a run fires `workflow.*` [signals](./loop.md) with `run`, `workflow`, `checkout`, and `node` (`step <n>`, the newest open step): `workflow.moved` when its newest open step changes and it goes on (with `from`), `workflow.ended` when it ends (with `outcome`), `workflow.failed` beside it when it failed, and `workflow.waiting` when the room starts holding a step for a cause that needs a fix. A shell loop task's own command run fires none.

## Loop tasks

A [loop task](./loop.md) with `--workflow` starts a run of the installed workflow its tail names, by name, at each fire, as the task's own: the run reports its ending to the task's history. `rimz loop add --workflow` and `schedule` check `args` against `meta.args` at booking time, and each fire checks again when its run starts. A shell loop task's fire is a run too, of a one-line script built into RimZ that runs the task's command under its timeout. `rimz loop list` and `rimz loop show` name each run a task started.

## Exit codes

| Code | When |
| --- | --- |
| `0` | Success, including a `try` whose replay ran, whatever its end, and a `wait` whose runs ended `done`. |
| `1` | A refusal or failure: a target nothing claims, a table-format directory, a script that does not load, a start refused by its starter or its depth, a `resume` refused, a `show` step number absent from the run, and a `wait` on a run that ended `failed` or `canceled`. |
| `2` | A usage error: a clap parse error (including a non-positive-integer `STEP` or `--full` without `STEP`), `--args` that is not JSON, `--args -` with a terminal, empty, or non-JSON stdin, and an unknown run id. |
| `3` | A `wait` whose run has a step waiting on the user. |
| `75` | A `wait` from an agent with a prompt queued for it. |
| `124` | A `wait` past its `--timeout`. |
