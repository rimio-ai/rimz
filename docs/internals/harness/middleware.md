# Launch middleware

> Design rationale, module boundaries, and accepted gaps for machine-local JavaScript launch middleware. The [launch middleware reference](../../reference/middleware.md) owns the user-facing contract, field tables, limits, and output formats; [configuration → launch middleware](../../guide/configuration.md#launch-middleware) teaches setup.

## Where the code lives

Paths are under `crates/rimz/src/`.

| Path | Owns |
| --- | --- |
| `config/middleware.rs` | Machine-only `[middleware] launch` parsing and strict stem validation. |
| `harness/seat.rs` | `SeatRequest`, `SeatChoices`, `LaunchKnobs`, and wire serde for requests exchanged with middleware. |
| `harness/middleware/` | QuickJS ES-module loader (`loader.rs`), sandbox prelude (`prelude.js`), and per-seat evaluation engine (`engine.rs`, `mod.rs`), isolated from `launcher`, `store`, `mux`, and `sidebar`. |
| `launcher/middleware.rs` | Chain loading (`load_launch_chain`), `LaunchOrigin`, `SeatCtxBuilder`, `seat_source_context`, `build_plan_fields`, `evaluate_seat`, change notices, `MiddlewareError`, and `is_launch_refusal_error`. |
| `launcher/seat_resolver.rs` | `ResolveFacts`, per-seat layout, refill, supervised, and single-cell (`resolve_single_cell`) resolution, fixed-field checks (`check_fixed_fields`), `routing_fields_equal`, and `route_layout_seat_alone`. |
| `launcher/refill.rs` | Shared off-kernel chain entry (`run_off_kernel_chain`) and per-seat middleware evaluation for `--continue` refills (`resolve_refill_layout`), lane resume fresh seats (`resolve_lane_fresh_seats`), and conversation forks (`evaluate_fork_seat`). |
| `launcher/molt.rs` | Override-molt middleware evaluation (`evaluate_override_molt`) before `swap::reserve_swap`, carrying the replaced agent in `ctx.seat.source`, while plain molt bypasses middleware. |
| `launcher/start_gate.rs` | Unified pre-launch attempt loop (`run_attempts`) across typed, automated, and workflow-step launches. |
| `cli/agents_cmd/resume.rs`, `cli/agents_cmd/fork.rs` | Lane resume fresh-seat evaluation via `launcher::resolve_lane_fresh_seats` and fork seat request/evaluation via `launcher::evaluate_fork_seat`. |
| `config/tiers.rs` | `TierConfig::walk`, keeping durable `TierStamp` history separate from the non-durable `TierWalkPass` trace. |
| `cli/doctor.rs`, `cli/doctor/render.rs` | Per-file middleware load checks via `harness::middleware::check_chain`. |
| `cli/render/harness_refusal.rs`, `cli/render/launch_suggestions.rs`, `mcp_tools/layout.rs` | Preserving request-field wording and `MiddlewareError::Refusal` attribution when a `HarnessRefusal` or `LayoutErr::UnknownSpec` sits beneath `MiddlewareError::Refusal`. |

## Per-seat evaluation and the engine boundary

`crates/rimz/src/harness/middleware/mod.rs::Chain::evaluate` sits behind a generic callback seam (`FnMut(&SeatRequest) -> Result<ResolvedPlan<H>, E>`) so `harness::middleware` never imports `launcher`, `store`, `mux`, `sidebar`, or account caches. Because `rquickjs` runtimes are `!Send` while the caller's resolver closure borrows host state without needing `'static`, `crates/rimz/src/harness/middleware/engine.rs::evaluate_chain` runs QuickJS on a scoped worker thread (`std::thread::scope`) and drives the resolver over synchronous channels. The caller keeps normal borrowed references, and the QuickJS runtime cannot touch room state except through validated `SeatRequest` values.

Loading and evaluation split cleanly across attempts and seats. `crates/rimz/src/launcher/middleware.rs::load_launch_chain` calls `crates/rimz/src/harness/middleware/mod.rs::Chain::load` once per launch attempt so every seat in a multi-seat or team launch reads identical snapshotted bytes even if a user edits a file mid-launch, while a held launch picks up edits on its next retry. Each seat still builds a fresh QuickJS `Runtime` and `Context`: module-level globals cannot leak state between seats, and a seat's heap cannot accumulate across a large team. When `middleware.launch` is empty, `Chain::empty` skips both disk reads and QuickJS startup entirely.

Rather than extracting a sideways shared JS framework, `crates/rimz/src/harness/middleware/loader.rs` and `crates/rimz/src/harness/middleware/engine.rs` reuse the existing `Heap`, `Capped` allocator, relative path resolver, and stack-frame extractor directly from `harness::workflow_script`. Keeping both engines on one allocator and one frame-matching path avoids drift without introducing a speculative abstraction.

Control-flow outcomes (`reject`, `hold`, and resolver `refusal`) latch in host state (`crates/rimz/src/harness/middleware/engine.rs`) rather than relying on JavaScript exceptions alone. A middleware that wraps `next` in a plain `try`/`catch` cannot silently swallow a rejection, hold, or refusal; only `attempt(fn)` calls back to the host to claim the latched outcome. Plan provenance is tracked the same way: every plan returned by `next` or `note` is registered in a prelude-private `Map` paired with host-owned invocation IDs (`WeakMap` and `WeakSet` are deleted from the prelude because of a QuickJS-NG use-after-free bug), preventing forged plain objects or cross-invocation plans from reaching the host handle table.

When a resolver refusal bubbles out of middleware that edited one or more fields of the refused request, `crates/rimz/src/launcher/middleware.rs::refusal_error` wraps the cause in `crates/rimz/src/launcher/middleware.rs::MiddlewareError::Refusal`. `crates/rimz/src/cli/render/harness_refusal.rs::find_refusal`, `crates/rimz/src/cli/render/launch_suggestions.rs::unknown_spec`, and `crates/rimz/src/mcp_tools/layout.rs::unknown_spec` stop at `MiddlewareError::Refusal` so CLI and MCP error rendering do not rewrite a middleware-chosen refusal or unknown spec into misleading CLI-flag or user-typo wording, while an untouched passthrough refusal still surfaces directly and receives normal CLI or MCP rendering.

`crates/rimz/src/launcher/middleware.rs::MiddlewareError` types every chain outcome (`Reject`, `Hold`, `HoldTimeout`, `Chain`, `Refusal`), and `crates/rimz/src/launcher/middleware.rs::is_launch_refusal_error` classifies the four refusal variants plus `crates/rimz/src/config.rs::ConfigErr::UnreadableCore` (excluding `MiddlewareError::Hold`, which is a retryable workflow hold). `crates/rimz/src/main.rs::error_exit_code` maps `is_launch_refusal_error` to `crates/rimz/src/config.rs::LAUNCH_REFUSAL_EXIT_CODE` (`122`), and `crates/rimz/src/cli/agents_cmd/mod.rs` lets `is_launch_refusal_error` propagate out of `-p` / `--stay false` launches instead of exiting `2`. Loop fires treat exit `122`, parent-side core-config refusals, shell `-w` core-config refusals, and workflow runs ending with `Ending::Failed { launch_refused: true, .. }` as strike-neutral `crates/rimz/src/harness/schedule/run_log.rs::LoopRunResult::LaunchRefused`.

## Seat-alone routing

Re-routing an entire layout or team spec whenever one seat calls `next(editedReq)` would couple sibling seats, break per-seat account selection, and repeat resolution work for seats that did not change. `crates/rimz/src/launcher/seat_resolver.rs::resolve_layout_pass_with_chain` avoids that by running the base layout pass once, then evaluating each agent seat independently against `crates/rimz/src/launcher/seat_resolver.rs::ResolveFacts` read once for that attempt.

Inside `crates/rimz/src/launcher/seat_resolver.rs::resolve_layout_seat`, `crates/rimz/src/launcher/seat_resolver.rs::routing_fields_equal` compares only the fields that affect spec routing (`profile`, `harness`, normalized `model`, normalized `effort`, `fast`, and whether `account` is set). When none changed, the seat clones its base-pass cell directly, preserving exact no-middleware behaviour. When any changed, `crates/rimz/src/launcher/seat_resolver.rs::route_layout_seat_alone` resolves only that seat according to its `crates/rimz/src/launcher/seat_resolver.rs::LayoutSeatRouting` variant: a team role or non-role team layout cell resolves in the owning team's lookup scope (home and pack names for a home team, or its already-qualified key with admission for a repo team, preserving `leads_team`), an inline cell re-stamps its inline `:role` handle, and a one-seat launch validates that the new spec still yields a single agent cell and updates the layout's `qualified_spec` and `inferred_lane`.

Ownership rules follow what belongs to one seat versus the whole launch:

- `profile` is fixed on every seat of a multi-seat or team launch because team cohorts and multi-seat layouts carry cross-seat identity, handle, and reconciliation invariants tied to the declared seats.
- `budget` is launch context on layout seats (where layout finalization applies one budget shape across the launch) and seat-owned on standalone supervised seats.
- `timeout` is seat-owned only on subagent supervised seats (where `crates/rimz/src/launcher/supervised.rs::prepare` feeds the accepted request's timeout into the deadline ladder, presentation waiter, verify phase, and worktree recovery), and stays launch context on layout seats and non-subagent supervised runs.
- `account` resolves per seat against that seat's provider kind (under the invariant in [DESIGN.md](../../../DESIGN.md#invariants) that per-seat account selection sits in machine launch middleware), while a typed `--account` on a mixed-provider layout continues to refuse before evaluation.

Resolver warnings, subagent isolation clamps, and permission clamps live on `crates/rimz/src/launcher/seat_resolver.rs::ResolvedSeat` and emit only for the accepted plan of the winning attempt, so exploratory `attempt(() => next(...))` branches leave no stray warnings or notices. Launch history (`crates/rimz/src/launcher/history.rs::compute_candidate`) records the user's typed ask rather than middleware edits, resolving the typed request against its own no-flags baseline for effort and fast canonicalization, unsupported-flag stripping, moved-tier checks, and team eligibility.

## Refill, override molt, and fork paths

Off-kernel paths that choose a seat afresh pass the middleware chain at their caller boundary instead of threading middleware into shared replay planners:

- **`--continue` refills and lane resume fresh seats**: `crates/rimz/src/launcher/mod.rs::launch_resume_layout` calls `crates/rimz/src/launcher/refill.rs::resolve_refill_layout` only when `plan.seeds` carries a `CohortSeed::Fresh` seat, and `crates/rimz/src/cli/agents_cmd/resume.rs::resume_lane` calls `crates/rimz/src/launcher/refill.rs::resolve_lane_fresh_seats` only when `LaneRestorePlan::has_fresh_seats` is true (reading fresh team tabs via `crates/rimz/src/harness/resume.rs::LaneRestorePlan::fresh_team_tabs` and writing back accepted cells and positional `PlannedTeamTab::fresh_logins` via `crates/rimz/src/harness/resume.rs::LaneRestorePlan::apply_fresh_team_seats`). Shared replay planners (`crates/rimz/src/harness/resume.rs::restore_routed_cells`, `crates/rimz/src/harness/resume.rs::plan_team_restore_tabs`, and `crates/rimz/src/harness/rebirth.rs::plan_recovery`) carry no middleware flag or dependency, so room rebirth never evaluates middleware even on fresh team refill seats.
- **Override molt**: `crates/rimz/src/launcher/molt.rs::launch_replacement` routes the `!overrides.is_empty()` arm through `crates/rimz/src/launcher/molt.rs::evaluate_override_molt` before `crates/rimz/src/launcher/swap.rs::reserve_swap`, populating `ctx.seat.source` via `crates/rimz/src/launcher/middleware.rs::seat_source_context` and passing the handoff note as `ctx.seat.prompt`. Plain molt (no `--harness`, `--model`, or `--effort` override) skips middleware.
- **Fork**: `crates/rimz/src/cli/agents_cmd/fork.rs::run_fork` builds `SeatRequest` with the forked session's `harness` and `account` and evaluates it through `crates/rimz/src/launcher/refill.rs::evaluate_fork_seat` with the forked agent in `ctx.seat.source`. Inside `crates/rimz/src/launcher/refill.rs::resolve_fork_seat`, any direct or indirect rewrite (`account`, `harness`, `model`, or `profile`) that alters the fork's provider or account refuses as `MiddlewareError::Refusal` naming the field and the middleware.

## One attempt loop

Splitting seat resolution from a blocking throttle loop breaks under middleware because a seat's routed provider kind, account readiness, or middleware hold can change while waiting, and re-resolving after admission could admit one provider kind and launch another.

`crates/rimz/src/launcher/start_gate.rs::run_attempts` collapses resolution, middleware evaluation, and start-throttle admission into one retry loop shared by `crates/rimz/src/launcher/mod.rs::prepare_layout` and `crates/rimz/src/launcher/supervised.rs::prepare` (see also [loops.md § Shared start gates](./loops.md#shared-start-gates)). Each attempt reads fresh `ResolveFacts`, fresh projection and snapshot state (after attempt 1), and a fresh hydrated subagent parent; loads the middleware chain once; evaluates every seat once; checks worktree-name admission and the reconcile-only bypass against that attempt's layout; and admits on that attempt's accepted seat kinds (`crates/rimz/src/launcher/start_gate.rs::group_seat_kinds`). Once admitted, nothing resolves again.

The three `crates/rimz/src/launcher/start_gate.rs::StartClass` paths share the loop while keeping their distinct contracts:

- `Automated` calls single-shot `crates/rimz/src/harness/throttle.rs::try_admit` and retries holds on `POLL_INTERVAL` up to `[throttle] wait-timeout`, returning `MiddlewareError::HoldTimeout` when a middleware hold outlives the budget. Hard throttle errors (`ThrottleError::Oversized`, unreadable readings, lock or I/O faults) propagate immediately rather than folding into retryable holds.
- `Typed` takes no machine throttle turn (`crates/rimz/src/launcher/start_gate.rs::should_gate` is false), while still waiting in the loop up to `wait-timeout` when middleware returns a hold (returning `MiddlewareError::HoldTimeout` on timeout).
- `WorkflowStep` takes one non-blocking pass through `crates/rimz/src/harness/throttle.rs::admit_once` and returns `MiddlewareError::Hold { reason, key }` on a middleware hold so both machine holds and middleware holds persist durably on the workflow run record (`crates/rimz/src/store/workflow_run.rs::Hold::Room`, keyed by `key` for middleware holds) rather than blocking the advance process; `crates/rimz/src/launcher/workflow_host.rs::WorkflowRoom::open` also maps `is_launch_refusal_error` to `Launched::PolicyRefused`, marking `AnswerLine.launch_refused` and (when uncaught) `Ending::Failed.launch_refused`.

Accepted gaps:

- As noted in [loops.md § One admission pass](./loops.md#one-admission-pass), the queue-lock wait inside `try_admit_in` is not clamped to the remaining `wait-timeout` budget.

## Bounds

Every limit in [the launch middleware reference](../../reference/middleware.md#limits) is enforced on the host side so untrusted or buggy scripts cannot evade it from JavaScript:

- **Memory**: QuickJS runs on `Capped(Heap)`, and the host charges `Heap::hold` for tracked host allocations: loaded and evaluated module source bytes, stored plan handles plus note string bytes, and `log(...)` entries plus their formatted text (other Rust-side allocations are not charged). Exception formatting runs inside `Heap::soft` so reporting an OOM fault never double-faults.
- **Wall time**: QuickJS's interrupt handler polls the deadline during bytecode execution, and every host boundary (`enter`, `beforeNext`, `resolve` entry and exit, `adoptPlan`, `addNote`, `checkExit`, and module job pumping) checks the same deadline so time spent inside the Rust resolver counts against the seat's wall-time budget. Module loading runs under the same per-file wall-time and memory bounds so `rimz doctor` and launches fail fast on a looping top-level script.
- **Resolver calls**: `crates/rimz/src/harness/middleware/engine.rs` counts innermost host `resolve` invocations rather than outer `next` wrappers. A ten-file passthrough chain spends one resolver call, while an exploratory loop probing candidate requests cannot starve the launcher.
- **Hold pacing**: Hold retries reuse `crates/rimz/src/harness/throttle.rs::POLL_INTERVAL` and `[throttle] wait-timeout`, keeping one waiting contract and one stderr notice format across capacity and middleware holds.

## Non-durable tier walk trace

Middleware inspecting `plan.passes` needs every model entry that `crates/rimz/src/config/tiers.rs::TierConfig::walk` evaluated and passed over before choosing the seat's model, including when every eligible entry is unavailable and the walk falls back to the first buildable choice.

That trace cannot live on `crates/rimz/src/agents/observation.rs::TierStamp`. `TierStamp::moved` drives durable product behaviour: `tier_fallback` assists in `rimz stats`, fallback notices, move glyphs on agent cards and rosters, and resume replay. When every eligible tier entry is unavailable, launching the first buildable choice is not a move to a fallback model, so `TierStamp::skipped` must stay empty on that branch (retaining only `unbuildable` build failures ahead of the first buildable entry).

`crates/rimz/src/config/tiers.rs::TierPick` therefore separates the durable `skipped` and `unbuildable` lists (which populate `TierStamp`) from the non-durable `passes: Vec<TierWalkPass>` trace (which records every evaluated entry except the picked one in walk order, removing only the picked entry on the all-unavailable branch). `crates/rimz/src/harness/spec.rs::AgentCell` carries `tier_passes` strictly in memory for `crates/rimz/src/launcher/middleware.rs::build_plan_fields`, skips serializing it, and clears it on relaunch paths that clear `launch.tier`.
