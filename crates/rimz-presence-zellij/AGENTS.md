# Zellij session bridge

Local contract for `crates/rimz-presence-zellij/`, the headless wasm plugin between Zellij's plugin APIs and the RimZ host. Extends the root [AGENTS.md](../../AGENTS.md). The plugin's design is [the Zellij presence plugin](../../docs/internals/multiplexers.md#the-zellij-presence-plugin): read the subsection you are changing.

- Ship observations, never verdicts: the plugin publishes facts from Zellij's server state, each replica only its own client's, and the host derives every meaning, so a product-policy change never requires a plugin release ([the boundary](../../docs/internals/multiplexers.md#the-boundary-observations-never-verdicts)).
- `main.rs` only projects Zellij types and executes effects. Decisions go in `engine.rs`, `policy.rs`, and `wire.rs`, which use no `zellij-tile` type and so test on the host target.
- Never retain or forward keys, pasted text, or any other `UserAction` payload.
- An edit to any tracked file in this crate, tests and this file included, stales the vendored plugin's provenance, and the pre-commit hook rejects the commit: run `cargo xtask plugin-refresh` and commit in the order [build identity](../../docs/internals/multiplexers.md#build-identity-and-embedding) gives.
