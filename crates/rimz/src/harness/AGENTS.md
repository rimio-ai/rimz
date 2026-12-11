# Agent harness

Local contract for `crates/rimz/src/harness/`, the spawn, drive, and reclaim machinery for agent sessions. Extends [crates/rimz/AGENTS.md](../../AGENTS.md).

Read the matching page under `docs/internals/harness/` before changing a topic: [fleet.md](../../../../docs/internals/harness/fleet.md) (launch, address, resume, reclaim), [scripting.md](../../../../docs/internals/harness/scripting.md) (supervised runs), [subagents.md](../../../../docs/internals/harness/subagents.md), [workflow.md](../../../../docs/internals/harness/workflow.md), [loops.md](../../../../docs/internals/harness/loops.md) (scheduling, signals, waits, the start throttle, host-fired helpers, the assist log), [teams.md](../../../../docs/internals/harness/teams.md), [budget.md](../../../../docs/internals/harness/budget.md), [hibernate.md](../../../../docs/internals/harness/hibernate.md), and [messaging.md](../../../../docs/internals/harness/messaging.md) (the delivery substrate).

## Boundaries

- Harness modules own domain rules, durable records, helper argv shape, and side-effect boundaries, and leave argument parsing and presentation to `cli/`.
- Harness delivery rides `message`; it never reimplements queues, gates, retries, or transcript audit.
- `harness` never reaches `sidebar`: a helper returns what the sidebar needs, and its CLI entry publishes it through `sidebar::refresh`.
- **Invariant.** `plan` never imports `resume` (`cargo xtask invariants`), `harness::block` and `harness::workflow_script` import nothing from `harness::schedule`, and `harness::workflow_run` imports nothing from `harness::schedule`, `harness::throttle`, `launcher`, `mux`, or `mcp` (each one's `[[module]]` entry in `refactor-target.toml`).

## The sidebar import graph

- **Invariant.** The store-write gate in `cargo xtask invariants` searches every harness file the sidebar's production code imports, directly or through other harness files. A file joins that set by being imported, not by a list, so a new import from a sidebar-reached file can fail the gate in a file the change never edited.
- A sidebar-reached file keeps its evaluation side read-only: it selects, decides, and paces, while durable writes (assists included), provider transport, and stops run in a [detached helper](../../../../docs/internals/harness/loops.md#recovery-the-host-runs) outside the graph. Its only writes are runtime caches through `disk::atomic::write_temp_then_rename_cache`, and its reads take no blocking lock and run no migration.
