# RimZ core

Local contract for `crates/rimz/`. Extends the root [AGENTS.md](../../AGENTS.md); each subsystem under `src/` and `tests/integration/` adds its own.

- **Invariant.** Production code resets a child's environment only through `child_process::clear_env_preserving_coverage` (`cargo xtask invariants` rejects a direct reset anywhere else under `src/`), and library code outside `cli/`, `main.rs`, `bin/`, and `child_process.rs` constructs child commands only through `child_process::command` (`cargo xtask invariants` rejects direct `Command::new`, `tokio::process`, or `async_process` outside it). Outside a hook frame a helper child inherits the process environment and working directory; while a hook frame is active on the current thread, `child_process::command` clears through `clear_env_preserving_coverage` and seeds the frame's environment, the host mount-namespace stamp (`RIMZ_HOST_MNT_NS`), and the frame's working directory while that directory exists, unless the caller overrides them.
- **Invariant.** Library code outside `cli/`, `main.rs`, `bin/`, and `utils/env.rs` reads environment variables, `cwd`, `temp_dir`, `PATH` lookups (`which`), and relative path absolutization through `crate::utils::env` (never direct `std::env`, `which`, `std::path::absolute`, `tempfile`, `dirs`, or `home`); facts about this process rather than the active hook frame route through `crate::utils::env::process` from the callers `cargo xtask invariants` admits.
- **Fail-fast at the point of use.** Room entry warns on a configuration problem and opens as if that setting were absent; at the point of use, a broken setting or configured capability fails with the fix instead of falling back to defaults or another account. Best-effort is for latency and enrichment, never for a precondition the user switched on.
- One agent is one launch id: a match that decides whether two rows are the same agent compares launch ids, never `(kind, session id)`. Stored card references (`AgentCardRef`) also match across rebound launches that share `(kind, session id)` when both carry launch ids.
- Domain modules carry no Zellij, tmux, or agent-specific knowledge: backend knowledge enters through `mux/`, agent knowledge through `agents/`.
- Outside `mux/`, a pane ID is always the normalized form (`zellij:terminal_3`, `tmux:%3`); raw IDs stay inside the backend adapters.

## Before a change

Read the linked section before:

- Adding a `pub` item, widening visibility, or adding a cross-module call: [The surface ratchet](../../docs/contributing/running-gates.md#the-surface-ratchet).
- Touching `nix`, `libc`, `rustix`, or platform-gated code: [Cross-target checks](../../docs/contributing/running-gates.md#cross-target-checks).
- Stamping, comparing, or waiting on a time: [Timestamps and clocks](../../docs/contributing/rust-conventions.md#timestamps-and-clocks).
- Comparing timings: [Timing comparisons](../../docs/contributing/running-gates.md#timing-comparisons).
- Writing a sentence or `console` block in rustdoc or help text: [Sentences about the code](../../docs/AGENTS.md#sentences-about-the-code).
