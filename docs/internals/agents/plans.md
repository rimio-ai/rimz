# Subscription plans and capacity

`rimz accounts --json`, `accounts list --json`, and `accounts show … --json` expose each login's plan identity and effective weekly capacity. These fields are exposure only: no launch, routing, default switch, or score reads them, and RimZ never derives remaining units from them. The [JSON reference](../../reference/cli/accounts.md#json-output) defines the row contract. The [provider model](./providers.md) owns reading freshness, entitlement, and window fusion.

## One reading

`crates/rimz/src/store/snapshot/view/model.rs::ProviderPlan` carries a raw tier and an optional provider display name. The sidebar panel stores this reading in `SidebarProviderPanel::plan`, never a formatted label. `crates/rimz/src/store/snapshot/view/model.rs::SidebarProviderPanel::plan_label` formats it through the adapter's `PlanLabel` vocabulary (`crates/rimz/src/agents/definition.rs::PlanLabel::format`) when a reader needs text. Adapters that omit a brand prefix declare `crates/rimz/src/agents/definition.rs::PlanLabel::TitleCaseOnly` (Amp, Antigravity, Droid, OMP, OpenCode, Pi, Qoder, Qwen, and process plugins, covering multi-provider harnesses where no single brand prefix fits across accounts and providers whose raw tiers already name their own product); Claude, Copilot, DeepSeek, Grok, Hermes, Kimi, Kiro, MiniMax, and Muse declare `crates/rimz/src/agents/definition.rs::PlanLabel::Prefixed`, and Codex declares `crates/rimz/src/agents/definition.rs::PlanLabel::NamedTiers`.

`crates/rimz/src/sidebar/enrich/accounts.rs::build_report` takes one reading per login and derives all four JSON fields from it:

- `plan` is the raw tier.
- `plan_label` is `PlanLabel::format` over the tier and display name.
- `plan_key` and `capacity` come from `crates/rimz/src/agents/definition.rs::resolve_plan_capacity`.

The reading is the panel's `plan` when the panel carries one, else the probed account's `plan` and `plan_name` from the accounts cache. There is no reading, and all four fields are null, when the panel or the cached account is undecided, when the panel's entitlement is `Lapsed`, or when neither source has a tier. A tier the table does not list still has a `plan` and a `plan_label`, but its `plan_key` and `capacity` are null. A display name never decides the key: `max_20x` is `ultra` whether or not the name `Ultra` is present.

## Capacity tables

Declared capacity tables live on `crates/rimz/src/agents/definition.rs::AgentSpec::plan_capacities` (Claude, Codex, and Antigravity); every other built-in adapter and every process plugin declares `None` and resolves nothing. The upstream readers trim the tier before it is stored. A new adapter adds its own unit and entries to its spec; machine config can override a declared key's weekly `units` through `[accounts.capacity.<kind>]` ([Machine-config overrides](#machine-config-overrides)) without introducing new keys.

One unit is 1% of the week of that provider's base plan. Units with different names never compare. The sizes are the plan lineup the user reported as settled on 2026-11-01. They are neither estimates nor a measurement of remaining capacity. Upstream plan lineups and tier-spelling provenance live in [Claude plans](../../externals/agent-adapter/claude-reference.md#plans) and [Codex plans](../../externals/agent-adapter/codex-reference.md#plans); the attested Antigravity spellings are in the `plan_tier` row of [adapter_antigravity.md](./adapter_antigravity.md).

Claude's auth status reports Max as bare `max` and Team as bare `team`, and two later reads refine the tier. For `max`, the stored OAuth credentials' `rateLimitTier` gives `max_5x` or `max_20x` (`crates/rimz/src/agents/adapters/claude/account.rs::apply_credentials_metadata`). The live profile read then overrides the cached plan while its owner fingerprint and the plan it was read against both still match. That read maps a Team organization to its `organization.seat_tier` ([Account and balance](./adapter_claude.md#account-and-balance) owns the rules).

For Antigravity, `Google AI Pro` is user-reported and has no local statusline capture yet. Both 5x and 20x Google AI Ultra accounts share the raw tier `Google AI Ultra`, so both resolve to `ultra` at 2000 units; a 5x account sizes through a `[accounts.capacity.antigravity]` override.

## Machine-config overrides

`crates/rimz/src/config/accounts.rs::AccountCapacityOverrides` holds optional `[accounts.capacity.<kind>]` entries in machine `config.toml` (never project config, and outside the trust hash). Each entry targets a `plan_key` from that provider's built-in table with a positive integer `units` and an optional inclusive `until` calendar date (`YYYY-MM-DD`, quoted string or bare TOML date). `crates/rimz/src/agents/definition.rs::resolve_plan_capacity` checks the adapter table first and replaces `units` when an override for that `(kind, plan_key)` is active through the end of its `until` day in `crates/rimz/src/config.rs::MachineConfig::time_zone`.

Invalid override entries (unknown or alias provider kind, provider without a capacity table, unknown plan key, missing or non-positive `units`, unparseable or timestamp `until`, unknown keys, or wrong value types) are recorded in `crates/rimz/src/config/accounts.rs::AccountCapacityOverrides::invalid` (surfaced by `crates/rimz/src/config/accounts.rs::AccountsConfig::capacity_warnings`) and ignored so a broken override never fails `config.toml` or alters account selection. Room entry (`crates/rimz/src/room/judgment.rs::judge_with_config_root`) and `rimz accounts` stderr surface those warnings, while `rimz config set` refuses invalid entries at write time (`crates/rimz/src/config/edit.rs`).

## Five-hour windows

Which Claude and Codex plans carry a 5h limit is recorded in [Claude plans](../../externals/agent-adapter/claude-reference.md#plans) and [Codex plans](../../externals/agent-adapter/codex-reference.md#plans). RimZ publishes no derived 5h capacity field: a script reads the reported `windows` instead.

The capacity tables never create windows. Each adapter marks a missing 5h window itself:

- `crates/rimz/src/agents/adapters/claude/oauth_usage.rs::collect_rate_limits` adds a 300-minute window when `five_hour` is absent or null and `seven_day` parses to a window. See the [Claude response-shape caveat](./adapter_claude.md#account-and-balance).
- `crates/rimz/src/agents/adapters/codex/account.rs::normalize_usage` adds one when an unscoped authoritative window with a duration exists and no unscoped 300-minute window does.

Both synthesized windows carry `lifted: true`, an authoritative source, and no usage percentage. The JSON and the text tables print the adapter's windows as stored on the panel, with no inference of their own. `crates/rimz/src/cli/accounts/report_tests.rs::a_plan_without_a_five_hour_limit_reports_the_lifted_window` pins the JSON shape.
