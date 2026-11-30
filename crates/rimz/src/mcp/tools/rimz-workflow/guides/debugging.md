# Debug a workflow run

1. Find it. `rimz workflow list` shows every unfinished run; `--all` adds the finished ones.
2. Read why it stopped. `rimz workflow show <run>` lists each answered step with its result or its failure, each open step with what it waits on (below), and how the run ended. `--json` gives the record and every answer.
3. Recover, with the user's approval:
   - A run that ended `failed` or `canceled`: make the fix its failure names, then `rimz workflow resume <run>`. It keeps every answer before the first call that must run again; `--timeout` and `--max-launches` give it new bounds.
   - A run that ended `done` stays done: start a new run.
   - A script that does not load, or a call its block refuses (`invalid`): fix the script through skill(rimz-workflow-write), check it with `rimz workflow validate`, then resume.

## What an open step waits on

- `its start`: the next pass starts it.
- `the run's parallel cap`: the run's other agent and team steps hold every slot it allows.
- `the room: <reason>`: the room holds the launch, for capacity, a budget, or trust; it starts once the reason clears, and fails `capacity` at its `give_up`.
- `a start in progress`: a pass is starting it.
- `its command`: a `shell` call's command runs.
- `agent <handle>` or `launch <ids>`: an agent or team works. An agent's question waits in its pane: tell the user, and that `rimz agents focus <handle>` takes them there.
- `its watch`: a `watch` call's condition reads false; RimZ looks again on each signal and once a minute.
- `sleep until <time>`: a `sleep` call waits until that instant passes, then resolves to `null`.
- `the called workflow`: a `workflow` call's script runs.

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
