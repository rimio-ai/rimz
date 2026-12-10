# Workflow commands

Local contract for `crates/rimz/src/cli/workflow/`. Extends [cli/AGENTS.md](../AGENTS.md).

- Put workflow advancement decisions in `harness::workflow_run`, not in `launcher::workflow_host` or a command, and reach the engine and room from here only through `launcher::workflow_start` and `launcher::workflow_wait`.
