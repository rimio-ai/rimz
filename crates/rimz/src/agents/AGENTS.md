# Agent adapters

Local contract for `crates/rimz/src/agents/`, the integration layer. Extends [crates/rimz/AGENTS.md](../../AGENTS.md). [adapters/](./adapters/AGENTS.md) and [spending/](./spending/AGENTS.md) extend this one.

Behaviour lives in `docs/internals/agents/`: [adapter.md](../../../../docs/internals/agents/adapter.md) for this layer, [model.md](../../../../docs/internals/agents/model.md) for the agent model it feeds, and one `adapter_<kind>.md` per kind. Upstream protocol references are `docs/externals/agent-adapter/<kind>-reference.md`, and [agent-adapters.md](../../../../docs/contributing/agent-adapters.md) is the playbook for a new built-in.

## The boundary

- **Invariant.** An adapter is the single place an agent protocol is normalized, the model id, display name, and effort separated included ([model.md](../../../../docs/internals/agents/model.md#rich-context)). Provider modules stay private below [`adapters/`](./adapters/mod.rs): code outside `agents` resolves an `AgentDefinition` and calls neutral services, and `cargo xtask invariants` rejects a provider module path or a concrete adapter type named there.
- A shared decision keeps one home in the neutral service that owns it: an adapter supplies inputs, and neither the adapter nor a dispatch layer restates the decision.
- Adapters return provider-neutral intent, emit only the normalized outputs generic flows consume, and make no durable write. A provider-only capability stays in its provider module until a second generic consumer proves an adapter seam.
- No production code under `agents` imports `store` (tests may), and (**invariant**) no production code here imports the sidebar: workspace inputs flow in through `agents::spending`.
- **Invariant.** A provider home is an account. Every host-side read of a provider home resolves from the login env map its caller passes through the adapter's `config_home`, and for a mounted-login provider in shared mode, credential readers and mount planning resolve the account's login directory from that same login env map through the adapter's own credential resolution. The gate rejects a process-env read of any provider home or login-home key outside tests, and a whole-process-env snapshot anywhere in this tree but [`login.rs`](./login.rs).
- **Invariant.** Every provider-file write goes through [`provider_file.rs`](./provider_file.rs), which follows a shared-settings symlink before it publishes atomically; the gate rejects the direct atomic write elsewhere in this tree. [`account_links.rs`](./account_links.rs) is the one writer of links between an account home and the provider's own home.
- **Invariant.** Every `spend.rs` is a read-only, sidebar-safe parser: the gate rejects store-write, run-wake, and broker imports there.
- **Invariant.** Built-in support levels and the embedded support report stay confined to reporting code (`cli/coverage.rs`, `support_levels.rs`, and `support_report/`, plus only the module declarations and `pub use` re-export in `agents/mod.rs`). Production runtime code reads typed facts on `Capabilities` / `AgentDefinition`, and `cargo xtask invariants` rejects any other production Rust reference under `crates/rimz/src`.

## Before a change

Before a change of one of these kinds, read the section named beside it and do what it asks. No gate catches a skipped one.

- A provider's launch surface (argv, `--settings` JSON, permission arguments, `process_names`, `bin_names`) or a routine `rimz` verb an agent runs from its pane: [Launch surface and routine verbs](../../../../docs/contributing/agent-adapters.md#launch-surface-and-routine-verbs).
- A hook's decoder, reply, catalog, install, or installed timeout: [Hook wire and install](../../../../docs/contributing/agent-adapters.md#step-5--implement-the-hook-wire-and-install).
- A context refresh or a hook-path sidecar or store read: [Context refresh and the hook path](../../../../docs/contributing/agent-adapters.md#context-refresh-and-the-hook-path).
- A decoder, reader, or replay-projection change (`cargo xtask support-report` and `cargo xtask sample-trim --check`): [Coverage and conformance](../../../../docs/contributing/agent-adapters.md#coverage-and-conformance).
- A reading of a login's plan, metering, account id, or version, or a surface that shows one: [The account record](../../../../docs/internals/agents/providers.md#the-account-record).
- A new write to a provider cache, each of which has one writer: [The shared caches](../../../../docs/internals/agents/providers.md#the-shared-caches).
