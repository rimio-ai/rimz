# Message system

Local contract for `crates/rimz/src/message/`: delivery of durable text into a running agent's pane. Extends [crates/rimz/AGENTS.md](../../AGENTS.md).

[messaging.md](../../../../docs/internals/harness/messaging.md) owns the mechanics and subsystem rules for this module; read its owning section before changing any path it governs.

- Persist a `MessageRecord` before writing any byte to a pane, and route every pane write through `mux::PaneWriter` ([The record](../../../../docs/internals/harness/messaging.md#the-record), [Writing to the pane](../../../../docs/internals/harness/messaging.md#writing-to-the-pane)).
- Keep calls one way: `dispatch` calls `deliver` and `send`, `compact` and `stall_interrupt` call `synthetic`, `synthetic` calls `deliver`, and `deliver` calls `send`. Nothing calls back up ([Module layout](../../../../docs/internals/harness/messaging.md#module-layout)).
- Keep record schema, FIFO/claim/batch selection, and submitted-prompt classification in `store::message`, and status transitions in `store/writer/queue.rs`.
- Resolve targets through `address`; never parse addresses here.
- Keep flag parsing, rendering, and exit codes in `cli/`; keep dispatch conditions, delivery causality, and turn-completion reading here.
