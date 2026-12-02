# Snapshot

Local contract for `crates/rimz/src/store/snapshot/`: the event-log fold, its lifecycle reducer, and the view model. Extends [store/AGENTS.md](../AGENTS.md).

- Reducers stay pure over the event log plus caller-supplied inputs: nothing here calls the mux.
- Before you change a persisted shape or what a reducer computes, read the doc comment of each thing it reaches: `SNAPSHOT_VERSION` in [`view.rs`](./view.rs) for the published snapshot, and `ROLLUP_CACHE_VERSION`, `RollupCache`, and `EventCarryover` in [`fold.rs`](./fold.rs) for the fold.
- A rule that changes how a lifecycle record folds is one function that the reducer and [`follow.rs`](../follow.rs) both call, since the follower folds apart from the rollup.
- Hydrate carryover rows that depend on reduced placement or claim handles inside the reducer at the event that reaches them (restoring handle and ordinal claims through `CardIdentityAllocator::restore_carried_row` and skipping `launch_consumed` and `is_side_session` rows), never up front across a whole `fold_delta` slice, since a cold fold runs one slice over the log while a warm fold runs one slice per append.
- A change to the fold or its reducer times the fold benches, base against head, before hand-off: [Timing comparisons](../../../../../docs/contributing/running-gates.md#timing-comparisons).
