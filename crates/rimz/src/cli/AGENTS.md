# CLI layer

Local contract for `crates/rimz/src/cli/`: argv to typed requests, the process edge (tty, signals, exit codes, stdout and stderr), and presentation. Extends [crates/rimz/AGENTS.md](../../AGENTS.md).

## What a handler owns

- A handler parses, calls the domain, and presents. Put multi-step workflows (decisions, retries, settlement, recovery) in the owning library module; straight-line library call sequences stay here. Existing handlers that orchestrate are debt, not a shape to copy.
- Domain code returns warnings as values and the handler prints them: the CLI owns every write to stdout and stderr.
- Use concrete typed structs and functions by default; introduce a generic service trait only when a second real caller needs the seam.
- Do not register binary callbacks into the library; pass dependencies from a library caller instead. The one admitted exception is `cli::loop_cmd::register_project_task_auto_approve_check` in `cli::dispatch`, which registers `cli::loop_launch::task_entry_uses_auto_approve` with `config::effective::on_project_task_auto_approve_check` because validating persisted project-task tails requires the binary's clap parser (`cli::try_parse_cli_from`).

## Stores

- Commands that do not create a store open it through `open_existing_store` (directly or through `Ctx`) and refuse when no room exists; only identity-only and read-only maintenance commands may run without one ([The workspace store](../../../../docs/internals/store.md#the-workspace-store)).
- **Invariant.** Only room-choosing commands create stores: `start`, `attach`, `reset`, and `workspace migrate`; the sessions picker and `web` reuse room preparation, and library birth, rebirth, and the launcher's supervised preparation (including a spawning `loop fire`) and checkout creation own their creation. `cargo xtask invariants` (`ensure_room_creators`) rejects a creating store open in any file outside its closed creator list; extending that list is a deliberate decision.

## Command boundaries

- Keep each command module's internals private: one command never imports another command's functions or types. Move shared logic to the owning domain module, or to a shared CLI-layer module when it is pure presentation.
- Cross-command entries are a closed list; add no other. Only `loop_launch.rs`, `supervised` run rendering, and `agents_cmd::draft` are admitted; any other existing cross-command import is migration debt, not a shape to copy.

## Before a CLI change

Read the linked section before making a change of these kinds:

- Writing to stdout or stderr, using color, or rendering agent prose: [Stdout and tracing](../../../../docs/contributing/rust-conventions.md#stdout-and-tracing).
- Changing clap commands, flags, parser shapes, top-level help, or a command that starts refusing or prompting: [CLI shape](../../../../docs/contributing/rust-conventions.md#cli-shape) and [Snapshot tests](../../../../docs/contributing/rust-conventions.md#snapshot-tests).
- Changing human rendering, a history or record listing, or `agents`/`teams`/`subagents` lists, verbs, exit codes, or nouns: [cli-scenes.md](../../../../docs/contributing/cli-scenes.md).
