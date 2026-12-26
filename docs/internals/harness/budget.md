# Dollar budgets

> Design rules, durability boundaries, and accepted gaps of the dollar-budget engine. The code is [`harness/budget.rs`](../../../crates/rimz/src/harness/budget.rs). [fleet.md](./fleet.md) is the map for this area. For users, the guide is [budget.md](../../guide/budget.md) and the commands are [cli/budget.md](../../reference/cli/budget.md).

## Boundaries and vocabulary

Whether an agent is parked is answered by its ledger, never by its pane. The interrupt keypress stops the turn but decides nothing: if it fails, the ledger still says parked and a later tick interrupts again.

`crates/rimz/src/harness/budget.rs::enforce` never writes to the store. It runs in the sidebar producer, and the [sidebar is read-only on the store](../sidebar/state.md#the-shape-of-the-problem), so the producer's path writes cache-class lane and ledger files only. It hands every durable effect to the hidden `rimz agents budget-park` helper, which owns the pane keypress and the supervised-run transition. The module's one durable write, the fleet record in `crates/rimz/src/harness/budget.rs::DailyBudgetScope::write_ledger`, runs only from `rimz budget`. `cargo xtask invariants` (`xtask/src/invariants.rs::ensure_sidebar_library_boundaries`) fails when `budget.rs`, which the producer imports, names a store writer, the run-wake sender, or the broker.

The window, scope, and park vocabulary (`BudgetWindow`, `BudgetScope`, `BudgetPark`) lives in [`agents/state.rs`](../../../crates/rimz/src/agents/state.rs), so the read side can use it without the engine. The enrich-only `reset_window` field on `crates/rimz/src/agents/state.rs::BudgetPark` identifies a later binding window when it differs from the displayed park. It is not serialized: producer projection rebuilds it before auto-continue chooses the day or month reset reason.

An account scope is keyed by history pool (a kind's `default` with its shared accounts, or one standalone account), so production code builds one only with `crates/rimz/src/harness/budget.rs::DailyBudgetScope::account`, which maps the login through `LoginCatalog::pool`.

A leading `+` is rejected by `crates/rimz/src/harness/budget.rs::BudgetSpec`, because a raise is a CLI verb and not a value. Machine config parses through it into types in `config/harness.rs` and `config/accounts.rs` that store the amount as whole cents, rounded, so config values compare exactly; those whole-cent types reject positive amounts that round down to zero cents as well as amounts whose cent count does not fit in `u64`.

In `crates/rimz/src/harness/budget.rs::enforce_agent`, each due agent check stats the ledger and reuses its parse while the full file stamp matches, then copies the current launch spec onto it when it differs (`crates/rimz/src/harness/budget.rs::ledger_for_projection`), so relaunching with a different `--budget` takes effect. A check that would write the ledger or interrupt the agent rereads fresh bytes and evaluates again first. A runtime change through `rimz agents tune … budget` (an absolute cap, a raise, or `clear`) sets `raised_cap_usd` or `disabled`, and `clear` leaves the spec in the ledger. Either field pins the ledger and stops that refresh, so the next check does not undo a CLI adjustment.

Both host and one-shot CLI refresh passes compute the workspace spending cache's local-day total plus the live overlay over the borrowed base snapshot in `crates/rimz/src/sidebar/refresh/mod.rs::refresh_heavy_lanes` via `crates/rimz/src/sidebar/refresh/live_spend.rs::live_day_spend` and pass it to `enforce`, to count live costs the walk has not flushed yet. When that figure is absent or stamped for another day, `crates/rimz/src/harness/budget.rs::evaluate_scopes` reads the newest current-version workspace cache for today, without the overlay. The fleet read and an account's `/day` read compare the cache's `day_cutoff_secs` with the local-day start computed from `now`, and a cache stamped for another day contributes nothing to them. A stale cache therefore never parks an agent on yesterday's daily total. For an account month cap, there is no reading between a UTC month turn and the next spending walk: enforcement drops the park stamped last month and reads zero instead of carrying last month's spend forward. For display, `crates/rimz/src/harness/budget.rs::project_budget_views` reads `snapshot.fleet_day_spend_usd` to build `snapshot.fleet_budget`, so `crates/rimz/src/sidebar/enrich.rs::enrich_core` calls it after `crates/rimz/src/sidebar/refresh/live_spend.rs::apply_live_day_spend` (`crates/rimz/src/sidebar/enrich.rs::provider_panels_from_caches` skips `apply_live_day_spend` and returns only `snapshot.providers`).

## The ledgers on disk

| File | Location | Holds | Writers |
| --- | --- | --- | --- |
| `budget.<digest>.json` | room runtime `lanes/` | one agent: the spec, a runtime raise or disable, the day baseline, the park stamp, the interrupt throttle, the waiver | producer, `rimz agents tune … budget` |
| `budget.scopes.json` | room runtime `lanes/` | `BudgetScopeState`: per-agent turn entries (baseline, park, throttle), plus each agent's fleet and account waiver, park threshold, and interrupt throttle | producer |
| `budget.fleet.json` | room state `records/` | the standing fleet override, raise, or disable | `rimz budget` |
| `budget.fleet-park.json` | room runtime `lanes/` | the fleet park stamp | producer, cleared by `rimz budget` |
| `budget.account.<pool key>.json` | `~/.rimz/cache/providers/` (`RuntimePaths::persistent_shared_root`) | one pool: a runtime override, raise, or disable, and the park stamp | producer, `rimz budget --account` |

The agent digest comes from [`store/sidecar.rs`](../../../crates/rimz/src/store/sidecar.rs): the first 32 hex characters of a SHA-256 over the kind and session id, which keeps session ids out of filenames.

Fleet and account choices survive reboot and soft reset. The fleet record sits in room state and is written with `write_temp_then_rename`. The account ledger sits in the machine's persistent cache. The agent and turn ledgers, and the fleet park lane, are disposable session state written through `write_temp_then_rename_cache`.

Each ledger has its own locking rule, set by who writes it:

- The fleet's choices and its park live in separate files with separate steady writers, so no park merge needs a lock. `DailyBudgetScope::write_ledger` writes the record under the room state's `locks/budget.fleet.lock` and then clears the park lane. A CLI clear raced by a producer tick is corrected on the next `Under` verdict.
- The account ledger holds both choices and park in one file that the producer and `rimz budget` share, so every write takes its lock, `budget.account.<pool key>.lock` under the runtime `shared/` root (`RuntimePaths::shared_account_budget_lock`). `enforce` changes only the park: `crates/rimz/src/harness/budget.rs::DailyBudgetScope::merge_park` re-reads the file under the lock and writes it back with a new `parked`, so a tick cannot overwrite a cap change the CLI just made. The CLI reads without the lock and writes the whole ledger under it, and the park it might overwrite is one it clears anyway.
- The agent ledger and `budget.scopes.json` take no lock. `budget.scopes.json` has one writer, the producer. The agent ledger has two, and the producer rewrites it whole before each helper spawn and on any tick that changed it, so a tick that read the ledger before a `rimz agents tune … budget` write and writes after it can undo that change.

The account ledger is the only machine-shared ledger. Every room with an agent on the pool evaluates the same account spend against the same ledger, but each room interrupts only its own panes, and interrupt and waiver state stay in each room's `budget.scopes.json`. A raise from one room clears the shared park. Unless the pool's spend still meets the new cap, every room's next tick then stops projecting the account park onto its agents. Only the room that ran the command queues continue prompts, and only to the agents it interrupted. Agents another room interrupted stay at rest. With auto-continue enabled, a window turn instead fires the due continue for every room's interrupted agents, even when another room's tick at that turn has already cleared the shared park. A raise above the pool's spend withdraws the pending continue instead, in each room that runs a tick between the raise and the turn. Because one room's `crates/rimz/src/harness/budget.rs::enforce` can rewrite the shared park every room projects, test any change to when an account park fires or clears with two rooms on one ledger, one room's `enforce` running between the other room's passes (as in `crates/rimz/src/harness/auto_continue/tests.rs::account_budget_reset_reaches_every_room_but_an_early_raise_does_not`).

When the accounts config loads, `DailyBudgetScope::account` maps every shared account to its kind's `default` pool, so a shared account's own-key ledger is not read, and no `LoginKey` ever reads a kind-only `budget.account.<kind>.json`; when any kind's accounts fail to load, `crates/rimz/src/harness/budget.rs::account_catalog` gives every login its own pool. Known gap: tier routing (`crates/rimz/src/harness/plan.rs::daily_cap_for`) takes its pools from `LoginCatalog::room_view`, which still pools the kinds that load, so routing and enforcement can then read different ledgers for one shared account. `rimz gc`, in both its room and machine scopes, removes shared accounts' own ledgers and kind-only ones through `crates/rimz/src/harness/budget.rs::sweep_orphan_account_ledgers` ([store.md → Maintenance](../store.md#maintenance)). It builds the set of pooled filenames forward from `LoginCatalog`, so a hashed kind (`crates/rimz/src/harness/budget.rs::account_ledger_component`) needs no filename decoder. The sweep skips a ledger whose lock another process holds, and when the accounts config does not load it keeps every named-account ledger, since it cannot tell which ones a pool reads.

## The verdict

`crates/rimz/src/harness/budget.rs::evaluate` folds one agent's spend and its ledger into a `crates/rimz/src/harness/budget.rs::Verdict`. It is pure: it updates the ledger in memory and returns a decision, and its caller owns every write and side effect.

```text
                    ┌── no effective cap ──────────────► Under      (clears the park)
                    │
spend vs cap  ──────┼── under cap ─────────────────────► Under      (clears the park and interrupt throttle)
                    │
                    └── at or over cap
                          └─ waiver check
                               ├─ a human delivery landed after the park,
                               │  and the current turn started at or after it
                               │     ├─ agent still Running ─────────► Waived
                               │     └─ agent not Running ───────────► Park (waiver consumed,
                               │                                        park re-stamped at now)
                               └─ otherwise ─────────────────────────► Park
```

`Under` is restorative. Clearing the park stamp and throttle means that raising a cap above current spend un-parks the agent on the next tick, with no separate reset path.

`evaluate_scopes` first drops a park stamped before the current window (local day or UTC month), so an already-exhausted new window gets a fresh stamp instead of inheriting an expired reset. The pre-enforcement projection may fire one continue at that turn before this re-stamp, but never every retry interval while the new window is exhausted. Scope waivers are per agent, kept in `budget.scopes.json` by `crates/rimz/src/harness/budget.rs::evaluate_scope_waiver`, so one person answering one agent does not un-park the whole fleet.

A message qualifies as a human waiver only when it was delivered, its sender is `MessageSender::Human`, it is not marked `automated`, and its gate is not `Resume` (`crates/rimz/src/harness/budget.rs::is_budget_waiving_delivery`). Auto-continue, the budget continue prompt, supervised verification prompts, and `rimz message --no-from` send as `MessageSender::System`, so none of them qualifies and internal control text cannot spend through a human's cap. The `automated` and `Resume` checks keep the same boundary for records built by hand.

## The park

In `crates/rimz/src/harness/budget.rs::interrupt_parked_agent`, the agent's ledger, when it has one, is written before the spawn, so the helper can read its park stamp, and the throttle stamps are set only when the helper spawns, so a failed spawn is retried on the next tick. The cost the helper records (`crates/rimz/src/cli/agents_cmd/budget_park.rs::run_budget_park`) is the agent's own (`total_cost_usd`, falling back to the agent ledger's park stamp), never the fleet or account figure. A run record describes its own spend, and the broader figure only explains why the pane stopped. A failed pane lock or keypress still settles non-terminal turn runs; a hibernated pane, wrong session, or any other pane lookup failure returns without pressing or settling so the producer's next due interrupt retries.

`crates/rimz/src/harness/budget.rs::pause_applies` decides which agents a park can show as paused: one that is `Running`, or one already interrupted that is not `Waiting`. A waiting agent therefore keeps its ask visible until the answered turn runs again. A cap interrupts spending, not conversation.

The sidebar's enrich fold calls `crates/rimz/src/harness/budget.rs::project_parks` (`crates/rimz/src/sidebar/enrich.rs::enrich_core`), while message delivery (`crates/rimz/src/message.rs::attach_delivery_judgments`) and manual hibernation (`crates/rimz/src/harness/hibernate/execute.rs::hibernate_agent`) stamp the same per-row rule through `crates/rimz/src/harness/budget.rs::project_park`, reading ledgers straight from disk without consulting or pruning `PROJECTED_LEDGERS` or the sidebar's parse caches. Neither writes a ledger. The per-agent ledger read in `project_parks` obeys the [hibernated hold](../sidebar/state.md#cadences): for a deferred agent, `projected_ledger` returns the raw record from its last read, and projection recomputes the park from that record and the current agent, account, and fleet inputs. `enforce` never consumes that memo. A time-windowed park's `resets_at` is the latest reset among its binding time-windowed caps: an account month cap cannot be resumed by a fleet day reset. In `crates/rimz/src/harness/budget.rs::daily_scope_park`, an account park whose reset is still ahead is omitted when known spend is below the effective cap. Unknown spend keeps it, and a due park stays projected so its continue can fire. This skip is account-only because projection runs before live fleet spend is applied, and enforcement clears a lifted fleet park in the same pass. That projection is what makes [`effective_status()`](../agents/model.md#displayed-status) report `Paused`, which message delivery gates read ([messaging.md](./messaging.md#status-lifecycle)).

## The fail-fast gate

Interactive work gets a park and a waiver. Automation gets a refusal before it starts.

`crates/rimz/src/harness/budget.rs::scope_gate` consults no waiver, spawns nothing, and touches no pane. One extra rule covers cache lag in `crates/rimz/src/harness/budget.rs::DailyBudgetScope::exhausted`: when a scope's park stamp is from the current window, the gate takes the greater of the cached spend and the spend at the park. Tier routing (`crates/rimz/src/harness/plan.rs::daily_cap_for`) calls `exhausted` on each candidate kind's account pool, without the fleet, and records a `TierSkipReason::DailyCap` whose `window` field is `"month"` for a month cap and omitted for a day cap, so event readers written before month caps still parse it.

The launcher (`crates/rimz/src/launcher/execute.rs::budget_gate`) runs the gate for every launch that opens a leader run, which covers the supervised run and the workflow step. It runs after room birth and before the agent pane opens. Supervised runs launch once per attempt, so a retry ladder stops as soon as a cap closes mid-sequence.

## Accepted CLI gaps

`crates/rimz/src/harness/tune.rs::budget_report` prints source `override` for both absolute and relative edits, since the ledger does not record which one it was. Neither `crates/rimz/src/cli/budget.rs::run` nor `crates/rimz/src/cli/agents_cmd/tune/budget.rs::run_budget` checks who calls it, so an agent shell can raise or clear a cap the same way a person can.

## See also

- [budget.md](../../guide/budget.md): the user-facing model, the four scopes, and what a park means in practice.
- [spending.md](../agents/spending.md): the spend caches and cost coverage.
- [providers.md](../agents/providers.md): [account cap eligibility](../agents/providers.md#account-dollar-caps) and the budget [auto-continue](../agents/providers.md#auto-continue) class.
- [messaging.md](./messaging.md): delivery gates, the `automated` flag, and the message sender kinds.
