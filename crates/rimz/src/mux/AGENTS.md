# Multiplexer backends

Local contract for `crates/rimz/src/mux/`, the Zellij/tmux seam. Extends [crates/rimz/AGENTS.md](../../AGENTS.md). [multiplexers.md](../../../../docs/internals/multiplexers.md) owns backend behaviour; read the three rules under [The division of labour](../../../../docs/internals/multiplexers.md#the-division-of-labour) before any code here. [tmux/AGENTS.md](./tmux/AGENTS.md) extends this one for tmux work, `tmux.rs` included.

- **Invariant.** Every tmux command is built through [`tmux::managed_cmd`](./tmux.rs) or the backend's own `cmd`; `cargo xtask invariants` rejects a bare `tmux` argv.
- **Invariant.** Every Zellij action is built by `ZellijBackend::zellij_action`, which names its session; `cargo xtask invariants` rejects the action argv word on a line without the session flag.
- A `zellij` or `tmux` spec is built only in `tmux::tmux_cmd` and `ZellijBackend::cmd`. A command that can birth a server follows [the identity pin](../../../../docs/internals/multiplexers.md#the-identity-pin), and every control command follows [command discipline](../../../../docs/internals/multiplexers.md#command-discipline).
