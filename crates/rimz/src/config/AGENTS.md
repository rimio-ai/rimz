# Configuration

Local contract for `crates/rimz/src/config/`: machine settings, profile and team definitions, and [`rimz config` editing](./edit.rs). Extends [crates/rimz/AGENTS.md](../../AGENTS.md). The `//!` header of [`config.rs`](../config.rs) describes the config tiers and load modes. [templates/AGENTS.md](./templates/AGENTS.md) extends this one for the config templates.

Tests for `rimz config set` and `unset` rules follow the config-edit rules in [Writing a test](../../../../docs/contributing/rust-conventions.md#writing-a-test).
