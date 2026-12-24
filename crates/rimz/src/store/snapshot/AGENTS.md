# Snapshot

Local contract for `crates/rimz/src/store/snapshot/`: the event-log fold, its lifecycle reducer, and the view model. Extends [store/AGENTS.md](../AGENTS.md).

- Reducers stay pure over the event log plus caller-supplied inputs: nothing here calls the mux.
- Before you change a persisted shape or what a reducer computes, read the `SNAPSHOT_VERSION` bump and lifecycle-fold rules in [store.md](../../../../../docs/internals/store.md#fields-the-fold-carries-forward), and the rollup cache and carryover rules in its [Persisted fold shapes](../../../../../docs/internals/store.md#persisted-fold-shapes).
- Before you hand off a change to the fold or its reducer, time the fold benches: [Timing comparisons](../../../../../docs/contributing/running-gates.md#timing-comparisons).
