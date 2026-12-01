# Debug a workflow run

1. Find it. `rimz workflow list` shows every unfinished run; `--all` adds the finished ones.
2. Read why it stopped. `rimz workflow show <run>` shows each step grouped by phase with readable values, failed-step count, full failure reasons, agent timeout states, live open-step states, and the next command. Run `rimz workflow show <run> <step>` (with `--full` to unfold long inputs and older conversation entries) for one step's output, recent conversation, input, files, and session commands. `--json` gives `{record, run, steps, next}` on the run view and `{run, step, conversation, log, steps, next}` on the step view.
3. Recover, with the user's approval:
   - A run that ended `failed` or `canceled`: make the fix its failure names, then `rimz workflow resume <run>`. It keeps every answer before the first call that must run again; `--timeout` and `--max-launches` give it new bounds.
   - A run that ended `done` stays done: start a new run.
   - A script that does not load, or a call its block refuses (`invalid`): check the script API with `rimz workflow types`, fix the script, check it with `rimz workflow validate` (or `rimz workflow try`), then resume.

## What an open step shows

- `due`: the next pass starts it.
- `held <age> by the run's parallel cap`: the run's other agent and team steps hold every slot it allows; it starts once a slot frees.
- `held <age> by the room: <reason>`: the room holds the launch for capacity, a budget, or trust; it starts once the reason clears, and `gives up <clock>` names when it fails `capacity` at its `give_up`.
- `starting`: a pass is starting it.
- `running`: a command, watch, sleep (`sleeping until <clock>`, resolving to `null` once that instant passes), or called workflow (noting `timeout paused since <clock> (step <n> waits on you)` while a step under it waits on the user) runs, or an agent/team runs with its live state (`at rest`, `mid-turn`, `waits on you`, or `state unknown` when no live room or turn state is available). An agent's question waits in its pane: tell the user, and that `rimz agents focus <target>` takes them there.

## Failure causes

A call that fails throws an error whose `cause` the script can catch; one it does not catch ends the run `failed` with it.

| cause | raised when |
| --- | --- |
| `exit` | a command exited nonzero |
| `died` | an agent or team ended with its task unfinished |
| `timeout` | the call's `timeout`, or the run's, passed (`agent`, `team`, `workflow`, and run timeouts pause during user waits) |
| `capacity` | a launch's wait for headroom passed its `give_up` |
| `invalid` | the room refused a launch, an agent's answers never fit its schema, a call's object does not fit its block, or a script went over a cap |
| `replay` | an edited script made a call other than the one its log answers |
| `stuck` | the script can run no further while only a `workflow` call is open |
| `launches` | a launch would pass the run's launch cap |
| `steps` | a call would pass the run's step cap |
