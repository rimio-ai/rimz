# Workflows

A [loop task](./loops.md) runs one command when its trigger fires, and [`rimz agents -p --verify`](./scripting.md#verify-and-retry) re-prompts one agent until a check passes. Those two cover "sweep the PRs every morning" and "fix until the tests pass". They do not cover work in stages that waits on the world between them: keep this PR alive until it merges, launch a fixer each time CI fails, stop after five tries, and hand the failure back to whoever asked. Written as a prompt, that plan lives in one agent's context, and a crashed or compacted agent loses it. Written as a shell `while` loop, it dies with the terminal and cannot wait on a PR for two days.

A workflow writes the plan down as a short JavaScript file, `workflow.js`, in a repository's `.rimz/workflows/<name>/` (granted per `workflow:<name>` trust item), in `~/.rimz/workflows/<name>/`, or in an installed [pack](../reference/cli/packs.md) as `workflows/<name>/`, optionally beside its own `agents/` and `subagents/` [embedded definitions](../reference/definitions.md#workflow-embedded-definitions). Its calls are the same tools an agent holds (`agent` and `team` launch agents, `shell` runs a command, `watch` waits for a condition on the PR, CI, or a usage window, `workflow` runs another workflow inside this one, and `schedule` books a loop task) plus `now` for the recorded clock and `sleep` for a durable wait. RimZ records the answer each call gets. When anything changes, it replays the script from its top over those answers, so a run picks up where it was after an agent dies, the terminal closes, or the machine reboots: nothing about the run lives in a process.

This page covers running workflows and the shape of a workflow script. `rimz workflow types` prints the full TypeScript declarations for every global a script calls.

## Write a workflow script

A workflow's `workflow.js` is an ES module. It starts with `export const meta = { name, description }` (with an optional `args` schema) and exports its flow as its default function:

```js
export const meta = { name: 'check', description: 'Run checks and report' }

import { runGate } from './lib/gate.js'

export default async function () {
  const result = await runGate()
  return result
}
```

To check inputs before anything runs, add an optional `args` [type string](../reference/cli/workflow.md#type-strings) to `meta` (a string literal or a backtick template literal without `${...}` substitution), the same notation an `agent({ schema })` call and `rimz agents --schema` take. Object shapes with listed fields refuse unknown keys (`{}` refuses every key), while `object` stays open. Omitted start args are checked as `{}`, so a workflow whose fields are all optional starts without `--args` while the script sees `args` as `undefined`; an explicit top-level or booked value (`null` included) is checked as passed (in a nested `workflow` call, `args: null` reaches the callee as `undefined` and checks as `{}`). RimZ parses `meta.args` whenever the script loads, and checks start args on `rimz workflow run`, the MCP `workflow` tool, nested `workflow` calls, and workflow bookings (`schedule` and `rimz loop add --workflow`).

Any file inside the workflow directory can import sibling or subfolder helpers with static relative `import` statements (`./` or `../`). Helpers reach the same globals as `workflow.js` (`agent`, `team`, `shell`, `watch`, `workflow`, `schedule`, `now`, `sleep`, `cases`, `poll`, `check`, `file`, `brief`, `phase`, `args`, `pipeline`, `parallel`, `onCause`, `pool`, `dag`, `ms`, `reads`, `log`, and `describe`). Imports that leave the workflow directory, bare package specifiers, and dynamic `import()` are refused.

Built-in helpers cover the plumbing repeated across workflow scripts. `brief(path, data)` reads a prompt file from the workflow directory as `file(path)` does and appends `data` as indented JSON (`file(path) + '\n\n' + JSON.stringify(data, null, 2)`), or returns `file(path)` alone when `data` is omitted. `check(path, words, options)` runs an executable file inside the workflow directory as a `shell` call (`"$RIMZ_WORKFLOW_FILES"/<path>` followed by each word, shell-quoted (a plain word stays bare); RimZ names no runner, so the file carries its executable bit and names its own runner on its first line), parses the last 64 KiB of stdout as one JSON object whose `outcome` is among the required `options.outcomes` list, and fails the call with cause `invalid` and the log path otherwise (refusing one-file workflows, paths outside the workflow directory, non-text or non-finite words, malformed `outcomes`, or `command` in `options` before numbering a call). `describe(failure)` returns a plain object of a failure's own enumerable fields without `stdout` while keeping `output` and filling `reason` from `message` when absent, so a prompt or log carries the failure without dumping command output (non-objects, including `null`, become `{ reason: String(failure) }`). `onCause(causes, handler)` returns a `.catch(...)` handler that passes a block failure matching one of the catchable causes (`exit`, `died`, `timeout`, `capacity`, or `invalid`) to `handler(failure)`, rethrows everything else (plain script errors included), and throws if `handler` returns or resolves to the failure itself. `pool(slots)` bounds concurrency over a positive slot count or a list of distinct slot names, returning `withSlot(fn)` which hands a released slot straight to the longest waiter (including when `fn` throws). `dag(items, lane, { id, after })` fans work out in dependency order, passing each item's settled dependency results to `lane(item, deps)` in `after` order, failing dependents without running them when a dependency throws, and waiting for every item to settle before throwing the first failure in item order. `poll(probe, { until, every, timeout })` calls `probe()` until `until(result)` is true, sleeping `every` between misses, and with an optional `timeout` sets one deadline from `now()` at entry, cuts the last sleep to what is left (rounded up to whole seconds), and throws a `timeout` failure `onCause('timeout', ...)` catches (leaving each probe, `now`, and `sleep` visible as recorded steps, and propagating a probe failure untouched).

A run's step commands share one folder, named by `$RIMZ_WORKFLOW_SHARED`, for files a later step, a nested `workflow` call, or the run after a `resume` reads again, such as notes a check gathers across fix attempts. An agent the run launches does not get the variable, so a step that wants an agent to write there prints a path in the folder and the script passes it in the prompt. The folder lives in the run's home and goes when the home does.

## Check a workflow before you run it

```sh
rimz workflow catalog
rimz workflow validate review-change
rimz workflow try ~/.rimz/workflows/review-change --args '{"base":"origin/main"}'
```

`catalog` lists every installed workflow (from the project's `.rimz/workflows/`, `~/.rimz/workflows/`, and installed packs) with its origin, description, and `args` schema without running any script; held (`new`, `changed`, or `unreadable`) repository copies are marked without reading their scripts. `validate` loads the script, running it up to its first call without starting anything, and prints its name and description. `try` runs the script with nothing behind its calls: no agent launches, no command runs, and no room is needed. It prints each call the script makes, numbered, and stops at the first one without an answer, printing two answer lines you can copy into a file. Write one JSON line per call (`{"result": ...}`, or `{"failure": {"cause": "exit"}}` for a failure) and pass the file with `--answers` to walk the script down the path those answers take:

```sh
rimz workflow try ./review-change --args '{"base":"origin/main"}' --answers ./review-change/tries/clean.jsonl
```

A workflow that ships `tries/` files beside its script has walks written for you. A `workflow` call inside the script is walked too, read as a run would read it.

## Start a run

```sh
rimz workflow run review-change --args '{"base":"origin/main"}'
rimz workflow run review-change --args - < job.json
rimz workflow run review-change --args - <<'EOF'
{"base": "origin/main"}
EOF
rimz workflow run land -w feat-x --timeout 3d
```

`rimz workflow run <name>` looks in `<project_root>/.rimz/workflows/<name>/` first, then your home copy in `~/.rimz/workflows/<name>/`, then installed packs; a directory you name by path (`./review-change`) runs from wherever it is. Inside a home or pack workflow (including its `workflow({ path })` and `workflow({ script })` helpers), nested `workflow({ name })`, `agent()`, `team()`, and `schedule()` calls (both when booked and when the booking fires, using shared home and pack definitions only and keeping that tier across `workflow resume`) resolve home and pack definitions only and never see `.rimz/`; in `rimz workflow try` on a home or pack workflow directory, nested `workflow({ name })` calls follow the same home-and-pack-only rule. A repository workflow, a hand-started path or inline script, an agent's own MCP `schedule` call, and CLI launches run inside a workflow `shell` step (such as `rimz agents`, `rimz teams`, `rimz workflow run`, or `rimz loop add`) stay at the doorway and resolve repository-first. Repository workflows are read from the main checkout (the room's project root, never from a linked worktree or a `cwd` argument), symlinks at `.rimz/workflows` or `.rimz/workflows/<name>` must stay inside canonical `.rimz/` and entry symlinks (`workflow.js`, `workflow.toml`) must stay inside their workflow folder (escaping or dangling links are refused without reading their target), and each claiming `.rimz/workflows/<name>/` folder is its own `workflow:<name>` item in [project trust](./security.md#project-trust): editing any file inside it moves only `workflow:<name>` to `changed` until you run `rimz trust grant workflow:<name>` (or `rimz trust grant`), so a worktree edit runs by path from your own shell until it lands on the main checkout and is granted. Inside a run started by name from a repository workflow (or inside a repository workflow reached via nested `workflow({ name })` during `rimz workflow try`), relative `workflow({ path })` calls within that folder read from the run's sealed copy, while any absolute path or relative path that leaves the folder refuses and advises calling another installed workflow with `workflow({ name })`. While a repository workflow is held (`new`, `changed`, or `unreadable`), starting or validating by name refuses with its grant command without stepping aside to a same-named home or pack copy (a refused symlink refuses by name with the link error). It runs in the current checkout, or with `-w` in a RimZ-owned worktree, created from your configured base when missing. `--args` hands the script its `args` as JSON, or with `--args -` reads that JSON from stdin, as the heredoc and `< job.json` examples show. From an agent or a workflow script, the MCP `workflow` tool and `schedule` bookings with `tool: 'workflow'` also take `cwd` (absolute, or relative to the starter's directory, mutually exclusive with `worktree`) to set the new run's checkout root while keeping the starter's room; a subdirectory below a checkout root is refused naming that root. A `workflow` call inside a script takes `cwd` (absolute, or relative to its caller's base, subdirectories allowed) to set the base directory for every `shell`, `watch`, `agent`, and `schedule` target under that call while keeping the run's room; a missing or non-directory `cwd` fails the call `invalid` before anything under it starts (`rimz workflow try` skips that check).

What it does on your machine, in order:

1. Loads the script and checks `--args` against `meta.args` (when declared), refusing a script that does not load or args that do not fit without creating a run.
2. Copies the workflow's files into `~/.rimz/ws/<workspace-dir>/owned/workflow-runs/<run-id>/files/`. The run reads this copy, so an edit you make to the workflow afterwards does not reach a run already going (`resume` takes it).
3. Writes the run's record beside it and runs the script until it waits: on an agent, a command, a watch, or a sleep.
4. Prints the run id and `→ rimz workflow show <run>`, and exits.

The run goes on without the command. An agent's turn end, a command's exit, a signal, and the room's tick each wake it (every minute for watches, capacity holds, pending starts or stops, owed reports, and teams covered by a timeout; otherwise when a sleep or timeout passes, an observed input moves, or the 5-minute backstop elapses), and it runs the script again, as far as it goes.

Three bounds keep a run from running away. `--timeout` fails the run after that much active time: the run's timeout, a `workflow` call's `timeout`, and an `agent` or `team` call's `timeout` all pause while a covered `agent` or `team` step (including any follower seat of a team) waits on the user, and move forward by the wait once the user answers. `shell`, `watch`, `sleep`, `cases`, and `poll` timers never pause for a user wait. Because a waiting question holds the clock, a timeout does not guarantee an end: a run with an unanswered question lives until it is answered or canceled. `--max-launches` caps the agent and team launches it makes (50 by default), so a loop in the script cannot launch agents forever. At most eight of its agents hold a launch at once. A launch also waits for the machine's [agent start limits](./configuration.md#agent-start-limits) and for each profile's `headroom` on its usage window; `--skip-capacity` launches past them, and `--give-up` fails a launch that waited past a time you give.

## Watch a run

```sh
rimz workflow list
rimz workflow show wf_0190b8172c0070008000000000000009
rimz workflow show wf_0190b8172c0070008000000000000009 3
rimz workflow wait wf_0190b8172c0070008000000000000009 --timeout 30m
```

`list` shows the runs still going in every room (`--all` adds the ones that ended). `show <run>` groups the run's steps under its phase titles with readable values, failed-step counts, full failure reasons, agent timeout states, paused timeout notices while a step waits on you, live room states and sleep wake clocks for open steps, and the next command to run. Pass a step number (`rimz workflow show <run> <step>`, with `--full` to unfold long inputs and older conversation entries) to inspect one step's output, recent conversation, input, files, and session commands (`rimz transcript`, `rimz agents history`, or `rimz agents focus`). `wait` blocks until the runs end, naming the failed step when a run fails at one, and returns early with exit 3 when an agent of a run waits on you, so a script of yours can hand you the pane. Every command after `run` takes the run id, from any directory.

When an agent starts a run, the run tells it how the run ended: one `WORKFLOW_REPORT` message at its next turn boundary, with the run's result or its failure and the `rimz workflow show` command (naming the failed step when the failure carries one). `--detach` drops that report; the agent joins the run with `rimz workflow wait` instead.

## Wait on the outside world

A workflow waits on a PR, CI, or a usage window with `watch` (or `cases`, a list of conditions where the first true one wins) and holds no agent while it waits: the run is a record, and the room looks at the condition again when a [signal](./loops.md) arrives and each minute. A babysitter that waits two days for CI costs nothing until CI answers. To pause for a fixed duration (`await sleep('15m')`), use `sleep`: RimZ records the wake instant in the run record, starts no process, wakes the run when the instant passes, and resolves to `null`, surviving restarts of RimZ and of the machine (unlike a `shell` running `sleep`, which restarts from zero after a reboot).

## Stop a run and clean up

```sh
rimz workflow cancel wf_0190b8172c0070008000000000000009
rimz workflow resume wf_0190b8172c0070008000000000000009 --timeout 1h
```

`cancel` ends the run canceled and stops its work: each agent it launched through the same stop `rimz agents stop` uses, and each command's process group. The run's checkout, commits, and notes stay as they are.

`resume` runs a run that ended failed or canceled again from the first call that must run, keeping every answer before it. It reads the workflow's files again under the same name-lookup and per-item trust rules (so a run started from a repository copy whose `workflow:<name>` item is `changed` or held refuses with its grant command), so the usual loop is: read `show`, fix the script or the cause (and run `rimz trust grant workflow:<name>` if you edited `.rimz/workflows/<name>/`), `resume`. It refuses while an agent or command of the run is still alive.

A run that ended keeps its home under `owned/workflow-runs/` until [`rimz gc`](../reference/cli/maintenance.md) collects it past retention. A live run protects its checkout and the base of every open step from worktree cleanup.

## Start runs from a loop

`rimz loop add <task> --every 1h --workflow land` starts a run of the installed workflow `land` at each fire, as the task's own: the run's ending lands in the task's history, and `rimz loop show` names each run. A script can book such a task itself with its `schedule` call. [Loops](./loops.md) owns triggers and schedules.

## Embedded agent definitions

An installed workflow (a repository's `.rimz/workflows/<name>/` once its `workflow:<name>` item is granted, `~/.rimz/workflows/<name>/`, or a pack's `workflows/<name>/`) can ship private Markdown definitions in its own `agents/` and `subagents/` folders so a workflow's specialized roles do not crowd your machine profile list or collide with your own profile names ([workflow-embedded definitions](../reference/definitions.md#workflow-embedded-definitions)). Whenever a repository workflow claims a name (granted, held, or refused symlink), any same-named home or pack workflow's embedded definitions are dropped from the room's effective tables so a step never falls through to an overridden copy. Once `workflow:<name>` is granted, embedded definitions inside that repository workflow accept the same frontmatter capability as home definitions (`isolation`, `mode: auto-approve`, `mode: yolo`, `allowed-tools`, `tier:`, and `extends:` naming the workflow's own definitions, granted repository `.rimz/` definitions, or home and pack definitions), while still refusing written `env:` and requiring symlinks to stay inside the workflow folder.

For example, a home workflow at `~/.rimz/workflows/triage/` can define `triage/agents/triager.md` and `triage/subagents/lookup.md`:

```markdown
---
description: Classify incoming issues for the triage workflow
extends: reviewer
subagents: [lookup]
---
Use subagent(lookup) to gather context, then return the label as JSON.
```

In `triage/workflow.js`, the script calls `agent({ profile: 'triager', prompt: '...' })`. RimZ resolves `triager` against `triage`'s embedded definitions first, then (for a repository workflow) granted repository definitions under `.rimz/`, then your shared home and pack profiles; an embedded definition whose `extends:` names its own file stem inherits the next lower tier's definition of that name. The launch runs on the harness that profile (or an explicit `model`, which moves non-Pi and non-OpenCode profiles to that model's provider) selects, or you can pin one with `harness` alongside `model` (a registered harness: name, alias, or launch variant, as with `rimz agents --harness`; `harness` requires `model`, refuses harnesses that take no per-launch model such as `droid` and `deepseek`, and never names an embedded or shared profile). When `triager` runs, its subagent catalog and `subagent` tool resolve `lookup` in `triage` first under its bare name, while callers outside `triage` (including peers launched through `agent`, or a shared profile the script launches) see only the subagents visible to their own tier. Embedded definitions are read live from the installed folder at launch and on relaunch. The sidebar card, `rimz agents list`, and `rimz agents show` display the agent as `triager`, while `--json` outputs and `rimz stats` keep the stored name `triage~triager`, which tells it apart from a shared `triager`. `rimz workflow validate triage` reports an embedded definition that fails to load.

Embedded definitions follow the workflow that owns each step:

- A step's owner is its nearest enclosing installed workflow: a `workflow` call with `name` owns its own calls, a `script` call inherits its caller's owner, a `path` call has no owner, and a top-level step is owned by the run's installed name when started by name.
- An `agent` call resolves its owner's embedded definitions first, then your shared profiles, and never another workflow's (a caller cannot use a callee's embedded profiles and a callee cannot use its caller's).
- Starting a folder that holds `agents/` or `subagents/` by path in a run, or calling one by path through `workflow` (in a run or in `rimz workflow try`), is refused; install the folder under `.rimz/workflows/`, `~/.rimz/workflows/`, or in a pack and reference it by name.
- A `team` call binds shared profiles, and a script `schedule` call whose target names an embedded profile of its owning workflow is refused because scheduled launches fire outside the run; a `schedule` call inside a home or pack workflow resolves shared home and pack profiles, teams, and workflows only, whereas one inside a repository workflow or doorway script resolves repository-first.

## See also

- [Workflow CLI reference](../reference/cli/workflow.md): every flag, printed line, file of a run home, type-string schema grammar, and exit code.
- [Workflow engine](../internals/harness/workflow.md): how a run replays, what wakes it, and what the room decides.
- [Loops](./loops.md): triggers, signals, and the timer that keeps a run's tick going with no room open.
