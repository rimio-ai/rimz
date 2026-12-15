# Sidebar data plane

Local contract for `crates/rimz/src/sidebar/`, the view-model the renderer draws. Extends [crates/rimz/AGENTS.md](../../AGENTS.md). Behaviour lives in [sidebar.md](../../../../docs/internals/sidebar/sidebar.md) (presence, binding, ranking, cards, reload) and [state.md](../../../../docs/internals/sidebar/state.md) (fetch cycle, lanes, events, fusion, focus intent, cadences): read the matching section before changing one.

## Invariants

`cargo xtask invariants` enforces each of these.

- **Read-only on the store.** No store-writer, run-wake, or broker import anywhere under this tree, tests included, nor in `wakeup/` or a harness file this graph reaches. [`store/`](../store/AGENTS.md) owns every write.
- **Event-log history enters through a `RollupCursor` fold.** A whole-log or offset read is rejected here and in [`sidebar_pane/`](../sidebar_pane/AGENTS.md), so snapshot cost follows the log tail and not its length.
- **Enrichment is projection only.** [`enrich.rs`](./enrich.rs) and its submodules spawn no subprocess and write no cache. Subprocess lanes live in [`refresh/`](./refresh/mod.rs).
- **The fold order is fixed.** The project root, worktree roots, root class, agent and subagent context, agent activity, and session-liveness folds land before live panes, because pane projection and grouping read them.
- **The fold takes the room's state paths from its caller.** Enrichment and agent projection resolve no ambient room path, which keeps each tick out of the machine-wide workspace listing.
- **Only [`produce/`](./produce/mod.rs) writes the published pane frame.** A realtime event never patches it.
- **No spending walker is constructed here.** Spend comes from the elected spending service. A unit test may construct a walker only in a module's sibling `tests.rs`.
- **No agent-kind decisions live here.** Non-test, non-testkit code under this tree and [`sidebar_pane/`](../sidebar_pane/AGENTS.md) decides through adapter capabilities and normalized values from `agents/`, never on built-in kind literals, provider-named identifiers, or direct model-series lookups outside the named remote-control and art allowlists in `xtask/src/invariants.rs` (whose entries fail when stale).

## Tests

Fold, fusion, cadence, and launch-orchestration tests stay in-module beside the file they cover. As a scoped exception to the repository unit-test default, launch tests may use isolated tempdirs for heartbeat files, but they spawn no process and contact no live mux.
