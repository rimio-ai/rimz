# RimZ core

Local contract for `crates/rimz/`. Extends the root [AGENTS.md](../../AGENTS.md); each subsystem under `src/` and `tests/integration/` adds its own.

- **Invariant.** Production code resets a child's environment only through `child_process::clear_env_preserving_coverage`; `cargo xtask invariants` rejects a direct reset anywhere else under `src/`. The rule covers how a reset is done, not whether one is needed: a `rimz` helper child inherits the process environment.
- **Fail-fast at the point of use.** The room always opens: a configuration problem warns at entry, and the room runs as if that setting were absent. A configured capability that cannot work fails with the fix at the command that uses it, never reading a broken setting as absent where that would change the account it runs on. Best-effort is for latency and enrichment, never for a precondition the user switched on.
- One agent is one launch id: a match that decides whether two rows are the same agent compares launch ids, never `(kind, session id)`.
- Domain modules carry no Zellij, tmux, or agent-specific knowledge: backend knowledge enters through `mux/`, agent knowledge through `agents/`.
- Outside `mux/`, a pane ID is always the normalized form (`zellij:terminal_3`, `tmux:%3`); raw IDs stay inside the backend adapters.
- Read [The surface ratchet](../../docs/contributing/running-gates.md#the-surface-ratchet) before you add a `pub` item, widen an item's visibility, or add a cross-module call, [Cross-target checks](../../docs/contributing/running-gates.md#cross-target-checks) before you touch `nix`, `libc`, `rustix`, or platform-gated code, [Timestamps and clocks](../../docs/contributing/rust-conventions.md#timestamps-and-clocks) before you stamp, compare, or wait on a time, and [Timing comparisons](../../docs/contributing/running-gates.md#timing-comparisons) before you compare timings.
- A sentence or `console` block in rustdoc or help text follows [Sentences about the code](../../docs/AGENTS.md#sentences-about-the-code).
