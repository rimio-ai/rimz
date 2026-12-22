# Model upgrades

What to change when a provider ships a new model. The work splits by who resolves the alias a definition names: Claude Code resolves its own, and RimZ resolves Codex's and Antigravity's. Pi's per-route fast lists need an explicit entry. Pricing follows on its own, with two narrow exceptions.

## Claude: fable, opus, sonnet, haiku

Nothing is required for a new version of an existing family. The Claude adapter's `DEFINITIONS.models` in [`adapters/claude/mod.rs`](../../crates/rimz/src/agents/adapters/claude/mod.rs) maps each alias to itself (`opus` → `opus`), so Claude Code picks the current model at launch. Display names are derived from the model id (`agents/model_display.rs`), and the 1M context window is read from the `[1m]` marker on the id, never from a model list.

A new family name, one that is not already an alias, needs an entry in that table. Without one, a definition naming the bare alias cannot infer its kind and has to set `harness:` explicitly. Give the entry an `effort` only when the family needs a default other than the kind's `xhigh`, as `fable` does with `high`, and set `display_tier` when the family does not sit in a `TierConfig::default()` row (models in default `[tiers]` rows keep `display_tier: None` and fall back to their default row). A new family name is also a line name: declare it as [Line names](#line-names-for-every-provider) describes.

## Codex: astra, sol, luna, terra

An existing family's new release needs no RimZ change. The exec wrapper resolves aliases from the selected account's Codex catalog at fresh launch, with a one-hour cache. The baked `DEFINITIONS.models` table in [`adapters/codex/mod.rs`](../../crates/rimz/src/agents/adapters/codex/mod.rs) is the offline fallback. See [catalog resolution](../internals/agents/adapter_codex.md#model-catalog-resolution) for version ordering and effort checks.

1. Add an entry in `DEFINITIONS.models` for a new family name, or update an existing family's offline fallback deliberately. Set `display_tier` when the family is outside `TierConfig::default()` (as `terra` sets `Some(ModelTier::Junior)`), or leave it `None` when a default `[tiers]` row carries it. A new family name is also a line name: declare it as [Line names](#line-names-for-every-provider) describes.
2. Confirm the new model accepts `xhigh`, the Codex kind's default effort (`DEFINITIONS.effort`). If it does not, set `effort` on the entry. A seat whose effort the model rejects fails at every launch, so this is the step that breaks users when missed. The levels a Codex model accepts are its `supported_reasoning_levels` in the per-account `$CODEX_HOME/models_cache.json`, or `supportedReasoningEfforts` in the app-server [`model/list`](../externals/agent-adapter/codex-reference.md) response; the upstream `ReasoningEffort` enum is wider than any single model, so it cannot confirm a level.
3. Update the alias rows in `model_catalog_and_defaults` in [`agents/tools/tests.rs`](../../crates/rimz/src/agents/tools/tests.rs).
4. Update the alias sentence under [Chains and defaults](../reference/definitions.md#chains-and-defaults), the one home for the alias list.

Run `cargo xtask test 'agents::tools'`, `cargo xtask test 'agents::model_catalog'`, `cargo xtask test 'harness::spec'`, and `cargo xtask test 'config::definitions'`, then `cargo xtask docs-links`.

Definitions and tier cells retain the requested alias. With a durable launch record, resume, restart, and fork resolve that requested model through the same pins, catalog, and passthrough path as a fresh launch, ignoring observed `/model` switches. Only legacy sessions without a launch record replay the last observed model for an alias posture, and not when the resume names `--model` or `--tier`; without an observed model they warn and resolve afresh. Full model ids pass through unchanged. Machine [model alias pins](../guide/configuration.md#model-aliases) override catalog resolution. Pi and OpenCode instead restore their native session's model on plain resume or restart, and Pi also does so on fork: without an explicit model override, RimZ emits no model flag and bypasses alias resolution.

## Antigravity: helium, hydrogen, neon, carbon, argon, flash, Orchestrator

agy knows no short names, so RimZ launches each from the `MODELS` table in [`adapters/antigravity/mod.rs`](../../crates/rimz/src/agents/adapters/antigravity/mod.rs). Any `gemini-` ID already runs on Antigravity by its prefix, as written and with no built-in effort.

1. Add an entry for a new short name, or move an existing one to a new base ID deliberately: the short name, the base ID (never an effort-suffixed one), `max_effort` (the highest level the model takes, where `max` launches), and its built-in `display_tier` (Orchestrator entries leave `display_tier: None`, keeping them untiered). A new short name that names a line, never a tier word such as `flash`, is also declared as [Line names](#line-names-for-every-provider) describes.
2. Confirm the model takes `high`, the default effort every `gemini` entry carries. A model that refuses `--effort` (the Orchestrator IDs) is an `orchestrator` entry instead: its ID as its name, no effort, and `takes_effort: false`, so no launch sends one. A seat whose effort the model refuses fails at every launch. The levels a model takes are found by running `agy --model <id> --effort <level>` in a probe home ([probes](./probes.md)).
3. Update the Antigravity rows in `model_catalog_and_defaults` in [`agents/tools/tests.rs`](../../crates/rimz/src/agents/tools/tests.rs), the built-in rows in `default_config_assigns_tiers_sources_and_group_order` and the effort levels in `effort_authority_matches_each_provider_contract` in [`agents/model_catalog/tests.rs`](../../crates/rimz/src/agents/model_catalog/tests.rs), and the alias and pin cases in `antigravity_short_names_launch_their_catalog_id_and_pins_win` in [`harness/launch_plan/tests.rs`](../../crates/rimz/src/harness/launch_plan/tests.rs).
4. Update the roster sentence under [Chains and defaults](../reference/definitions.md#chains-and-defaults).
5. Refresh the palette's model-picker snapshots ([What stays as it is](#what-stays-as-it-is)).

Run `cargo xtask test 'agents::tools'`, `cargo xtask test 'agents::model_catalog'`, `cargo xtask test 'harness::launch_plan'`, `cargo xtask test 'harness::spec'`, and `cargo xtask test 'config::definitions'`, then `cargo xtask docs-links`.

## Pi: fast-capable models

`FAST_ROUTES` in [`agents/adapters/pi/extension.ts`](../../crates/rimz/src/agents/adapters/pi/extension.ts) keeps one exact-id list per OpenAI Responses route, and an id joins a route's list only with that route's evidence. The `openai-codex` list takes an id whose Codex catalog `service_tiers` entry has `id` `priority`. The `openai` list takes an id with a published OpenAI Fast price. One kind of evidence does not admit an id to the other route: Codex advertises `gpt-6-sol` with priority, but OpenAI publishes no Fast price for it, so it is on `openai-codex` alone. Keep the Node test's per-route id lists in `crates/rimz/tests/integration/examples/pi_extension.rs::run_extension_harness` in sync, and run `cargo xtask test -E 'binary(integration) & test(/^examples::pi_extension::/)'`. Existing installations need the refreshed extension; `rimz start` offers it when the managed copy differs.

## Line names, for every provider

A display name puts a line name ahead of the version (`Opus 4.8`, `Sol 6.1`, `Neon 4`) when the adapter that owns the model's series declares that line in its `DefinitionSpec::line_names`, and beside that adapter's own agents the series word hides (`Sol 6.1` on a Codex card, `GPT Sol 6.1` beside a Claude one). An undeclared line trails the version (`GPT 7 Nova`). Claude's list is in `DEFINITIONS` in [`adapters/claude/mod.rs`](../../crates/rimz/src/agents/adapters/claude/mod.rs), Codex's in `DEFINITIONS` in [`adapters/codex/mod.rs`](../../crates/rimz/src/agents/adapters/codex/mod.rs), and Antigravity's in `ANTIGRAVITY_DESCRIPTOR`'s `definitions` in [`adapters/antigravity/mod.rs`](../../crates/rimz/src/agents/adapters/antigravity/mod.rs), not its `MODELS` table. A new line joins that list and its kind's row in `home_series_declarations_match_adapter_ruling` in [`agents/model_display/tests.rs`](../../crates/rimz/src/agents/model_display/tests.rs). A tier or size word (`flash`, `pro`, `mini`) is never declared as a line, so it stays after the version (`Gemini 3.1 Flash Lite`). Run `cargo xtask test model_display`.

## Model tier bindings

For definitions naming `tier:`, edit the ordered model list in machine config; see [model tiers](../guide/configuration.md#model-tiers). A concrete `model:` runs exactly and must be changed in its definition, even when listed in a tier. Each configured entry belongs to only one tier; aliases remain distinct from full model IDs until launch. Effort belongs to the definition or the model's default, not the list; relative effort is not supported. To change RimZ's shipped lists, update the defaults in `crates/rimz/src/config/tiers.rs`, the commented template, and that guide together. Built-in models outside `TierConfig::default()` carry their built-in display tier on `crates/rimz/src/agents/definition.rs::DefinitionModel::display_tier` (while models in default rows fall back to their default row when unrouted), and the model catalog reads both alongside `[tiers.display]`.

## Pricing, for either provider

Usually nothing. An unpriced model resolves to no price, never to its predecessor's: `PriceBook::price` rejects a purely numeric version bump ([Resolving a model](../internals/agents/spending.md#resolving-a-model)). Once the spend walk records the model, the unknown-model chase refetches LiteLLM and models.dev on a 30-minute gate. The embedded snapshot seeds only a missing or unusable shared table; an existing table never layers a binary's snapshot beneath its rows. `cargo xtask dist` refreshes that fresh-install seed before every release build ([The refresh](../internals/agents/spending.md#the-refresh)). Run `cargo xtask pricing-refresh` by hand only to ship a seed price before the next release.

A model priced by its provider in models.dev needs no code edit. The shared projection keeps the eight first-party bare catalogues and adds every provider's priced rows under scoped `provider/model` keys, with provider hyphens replaced by underscores and the model id unchanged. $0 rows are included, and LiteLLM wins per field on collisions. OpenCode tries exact matches before related-model fallbacks, with provider-scoped names before bare names within each pass; Pi and OMP keep their existing lookups, and Hermes has no price lookup.

The snapshot, `crates/rimz/pricing/litellm-pricing.json`, is generated and gitignored, so a fresh worktree has none and its builds embed an empty price book: check a key against the primary checkout's copy, or run `cargo xtask pricing-refresh` first.

Two cases need an edit, both in `crates/rimz/src/agents/pricing/`:

- **Fast mode.** When the model has a fast or priority tier and neither source publishes its list-price multiplier, add the ratio to `fast-multiplier-overrides.json`: `exact` for one id, `normalized_prefix` for a family with dated or namespaced variants. An entry stops applying once upstream publishes the value ([Rates the sources leave unpublished](../internals/agents/spending.md#rates-the-sources-leave-unpublished)). Cached pricing rows mask a new override until the next weekly refresh. Codex plan-burn multipliers live in the Codex adapter, not in this file.
- **Long-context tier.** When the model bills a higher rate past a request-size threshold, add it to `LONG_CONTEXT_CANARIES` in `source.rs`, so `pricing-refresh --check` fails if a later projection drops the tier. Adding a model without such a tier makes that check fail for a false reason.

## What stays as it is

Test fixtures and insta snapshots that name older models (`claude-opus-4-8`, `gpt-5.6-sol`) exercise the mechanism, not the current lineup. Leave them.

The exception is the palette's model-picker snapshots. `fixture_catalog` in [`cli/palette/tests/fixtures.rs`](../../crates/rimz/src/cli/palette/tests/fixtures.rs) builds the live `ModelCatalog`, so adding or removing a built-in `DefinitionSpec::models` entry, for any provider, moves the picker's rows and counts. Refresh them with `INSTA_UPDATE=always cargo xtask test --name cli::palette::tests::snapshots::fixture_buffer_snapshots` and read the diff.
