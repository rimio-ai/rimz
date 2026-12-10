# Agent harness

Local contract for `crates/rimz/src/harness/`, the spawn, drive, and reclaim machinery for agent sessions. Extends [crates/rimz/AGENTS.md](../../AGENTS.md).

Behaviour is documented per topic under `docs/internals/harness/`: [fleet.md](../../../../docs/internals/harness/fleet.md) (launch, address, resume, reclaim), [scripting.md](../../../../docs/internals/harness/scripting.md) (supervised runs), [subagents.md](../../../../docs/internals/harness/subagents.md), [workflow.md](../../../../docs/internals/harness/workflow.md), [loops.md](../../../../docs/internals/harness/loops.md) (scheduling, signals, waits, the start throttle, the assist log), [teams.md](../../../../docs/internals/harness/teams.md), [budget.md](../../../../docs/internals/harness/budget.md), [hibernate.md](../../../../docs/internals/harness/hibernate.md), and [messaging.md](../../../../docs/internals/harness/messaging.md) (the delivery substrate). Read the matching page before changing a topic; a new launch-time check, refusal, or stamp holds on every path in [Every path that builds a launch layout](../../../../docs/internals/harness/fleet.md#every-path-that-builds-a-launch-layout).

## Boundaries

- Harness modules own domain rules, durable records, helper argv shape, and side-effect boundaries, and leave argument parsing and presentation to `cli/`.
- Harness delivery rides `message`; it never reimplements queues, gates, retries, or transcript audit.
- `harness` never reaches `sidebar`: a helper returns what the sidebar needs, and its CLI entry publishes it through `sidebar::refresh`.
- **Invariant.** `plan` never imports `resume` (`cargo xtask invariants`), `harness::block` and `harness::workflow_script` import nothing from `harness::schedule`, and `harness::workflow_run` imports nothing from `harness::schedule`, `harness::throttle`, `launcher`, `mux`, or `mcp` (each one's `[[module]]` entry in `refactor-target.toml`).

## The sidebar import graph

- **Invariant.** The store-write gate in `cargo xtask invariants` searches every harness file the sidebar's production code imports, directly or through other harness files. A file joins that set by being imported, not by a list, so a new import from a sidebar-reached file can fail the gate in a file the change never edited.
- A sidebar-reached file keeps its evaluation side read-only: it selects, decides, and paces, and a detached helper outside the graph does the durable mutation (an assist record included), the provider transport, and the stop. Its only writes are runtime caches through `disk::atomic::write_temp_then_rename_cache`, and its reads take no lock and run no migration. Exception: the fire pass (`crates/rimz/src/harness/schedule/fire.rs::fire_tasks`) writes the durable condition fired latch in `~/.rimz/loops/tasks.json` through `crates/rimz/src/harness/schedule/task_record_store.rs::mutate` under the `loops/tasks.lock` leaf lock (beside `record_start_failed` in the same file, which already reaches `mutate` on spawn failure).

## Host-fired helpers

- A host pass spawns its helper as a hidden CLI subprocess with fresh null stdio.
- A helper takes config-derived values from its host-resolved request or loads config from the room's project root, never from the request's checkout path, since project trust is keyed on the project root and a linked worktree reads as untrusted.
