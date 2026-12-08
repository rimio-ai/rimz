# Steer a workflow run

These are `rimz workflow` commands; the `workflow` tool only starts a run. To walk a script over answers written by hand, starting nothing, run `rimz workflow try <dir> --answers <file.jsonl>`.

```sh
rimz workflow list                      # unfinished runs in every room; --all adds the finished ones
rimz workflow catalog                   # installed workflows with their origin, description, and args
rimz workflow show <run>                # steps by phase, readable values, failed count, open live state, next command
rimz workflow show <run> <step>         # one step's output, recent conversation, input, files, and session commands (--full unfolds)
rimz workflow wait <run>                # block until it ends; exits 3 at once when a step waits on the user
rimz workflow cancel <run>              # end it and stop its commands and agents
rimz workflow resume <run>              # run an ended run again from the first call that must run
rimz workflow resume <run> --timeout 4h # the same, with a new timeout (--max-launches sets a new launch cap)
rimz workflow validate <name|dir>       # load the script once and print its name and description
rimz workflow types                     # the globals a script calls
```

Every command here except `list`, `catalog`, `show`, `wait`, `validate`, `try`, and `types` needs the user's approval. `resume` refuses a run that ended done, one that has not ended, and one with a launch or command still alive.

- `cancel` keeps the commits, the uncommitted edits, and the run's home. A workflow a script calls runs inside the same run, so `cancel` ends it too. When a loop task started the run, `rimz loop disable <task>` keeps the task from starting another.
