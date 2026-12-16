# Configuration

Local contract for `crates/rimz/src/config/`: machine settings, profile and team definitions, and [`rimz config` editing](./edit.rs). Extends [crates/rimz/AGENTS.md](../../AGENTS.md). [config.md](../../../../docs/internals/config.md) documents the config tiers, loaders, memo, and validation rules. [templates/AGENTS.md](./templates/AGENTS.md) extends this one for the config templates.

## Before a change

Read the linked section before:

- Reading a setting that decides whether RimZ acts (a launch, a press, a deletion): [Loaders and health checks](../../../../docs/internals/config.md#loaders-and-health-checks). A lenient reader is for display and enrichment.
- Adding or changing a `rimz config set` or `unset` rule: [CLI shape](../../../../docs/contributing/rust-conventions.md#cli-shape).
