# Workflow commands

Local contract for `crates/rimz/src/cli/workflow/`. Extends [cli/AGENTS.md](../AGENTS.md).

- `harness::workflow_run` decides how a run advances: what settles a step, when a step restarts, and when the run ends. The room (`launcher::workflow_host`) only reads facts for the engine and carries out its answers, and these commands reach both only through `launcher::workflow_start` and `launcher::workflow_wait`, so a new decision goes in the engine, not the room or a command.
