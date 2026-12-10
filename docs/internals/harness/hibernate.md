# Agent hibernation

Hibernation frees memory from resting agents across platforms in two stages. On Linux with delegated cgroup v2 controls and swap, the swap stage freezes an idle agent's provider process with the cgroup v2 freezer and asks the kernel to move its anonymous memory to swap in steps. On every platform (including swapless Linux and macOS), the unloaded stage stops the provider process in place while the thin `rimz agents exec` wrapper holds the pane and resumes the session by exact ID on the next wake or keypress. Every RimZ path that writes to the pane or closes it wakes or thaws the agent first, so the provider never acts on a frozen or unloaded pane. Hibernation is on by default and stays enrichment under the root contract's fail-fast rule: a host that lacks swap capability or has an invalid duration starts its room as usual and skips only the affected stage.

The settings are `[agents.hibernate]` `enabled` (unset reads as on; `false` switches off every stage, manual and automatic alike), `after` (default `30m`, the rest time before swap freeze), `deep_after` (default `120m`, the rest time at which swap reclaim reaches zero), and `unload_after` (default `6h`, `"off"` or `0s` through `30d`, with no ordering rule against `after` and `deep_after`). The [configuration guide](../../guide/configuration.md#agent-hibernation) owns them for users.

Live checks: [Live check](#live-check) covers freeze, deepen, and wake in a [sandbox room](../../contributing/sandbox-rooms.md) with a stub agent. A check against a real provider's turns needs a host room the user starts ([recipe](../../contributing/sandbox-rooms.md#check-against-a-real-provider)).

## Where the code lives

| Path | Owns |
| --- | --- |
| `crates/rimz/src/harness/hibernate.rs` | Admission and doctor checks, the producer pass (`plan_agent_action`, `plan_swap_action`), the swap holds (`swap_holds`), the runtime caches, record projection, `scope_argv`. It is in the sidebar import graph. |
| `crates/rimz/src/harness/hibernate/execute.rs` | `hibernate_agent` (shared swap/unload transaction for manual and automatic callers), the helper `run_request` (freeze, deepen, and automatic unload), the freeze and deepen transactions, and hold assists. |
| `crates/rimz/src/harness/hibernate/wake.rs` | Synchronous wake (`wake_pane` returning `#[must_use]` `Woken::Thawed` or `Woken::Resuming`), swap-only wake (`wake_swap_pane`), thaw-only close/replace withdrawal (`thaw_pane`), the focus-wake helper and its dwell, lock-timeout recovery, the refault sampler, and start reconciliation. |
| `crates/rimz/src/proc/cgroup.rs` | `ScopePath`, `scope_prefix`, freeze, thaw, reclaim, `memory_stat`, workspace scope listing. |
| `crates/rimz/src/config/agents.rs` | `HibernateConfig` and the validated `Schedule`. |
| `crates/rimz/src/store/hibernate.rs` | The durable record `records/hibernation.json`, whose schema [store.md](../store.md) owns. |
| `crates/rimz/src/diag/hibernate.rs` | The wake diagnostics in `audit/hibernate.log.jsonl`. |
| `crates/rimz/src/child_process.rs` | The helper-scope escape in `spawn_detached_reaped` and the weighted drainer scope in `spawn_hook_drainer`. |
| `crates/rimz/src/cli/agents_cmd/hibernate.rs` | Public `rimz agents hibernate <target> [--unload]` plus the hidden `--request`, `agents wake`, and `agents wake-refault` helper commands. |

## Rules a change keeps

- Every function that opens a `PaneWriter` wakes the pane earlier in the same function. `cargo xtask invariants` enforces it ([Synchronous wake](#synchronous-wake)).
- One per-workspace lock, `hibernate.lock`, serializes the final freeze decision, the freeze, each reclaim, unload entry publication, wake, and start reconciliation. Wake bypasses it only after a timeout ([Lock-timeout recovery](#lock-timeout-recovery)).
- The record is published only after a confirmed freeze and a successful first reclaim. A failure between the freeze and publication thaws the scope. A deepen step never recreates an entry that a wake withdrew.
- Hibernation never changes an agent's lifecycle or displayed status ([What a frozen row shows](#what-a-frozen-row-shows)).
- A scope holds only the provider, its descendants, and its in-scope ancestor chain. Any other process vetoes the freeze.
- The producer in `harness/hibernate.rs` writes only runtime caches and spawns helpers. Cgroup writes and durable writes stay in the helper modules (`hibernate/execute.rs`, `hibernate/wake.rs`), outside the producer's path. The sidebar graph reaches their files through `hibernate.rs`'s re-exports, so the store-write gate searches them too.
- Hibernation stays enrichment even under an explicit `enabled = true`, a settled exception to the root fail-fast rule: a missing swap capability or invalid duration warns at `rimz start` and skips only the affected stage, and never fails the room.
- The scopes are resource management, not a security boundary: any process of the same user can write the delegated cgroup files.

## Configuration and admission

`crates/rimz/src/config/agents.rs::HibernateConfig` validates swap durations (`swap_schedule`) and automatic unload (`unload_after`) independently at use; `schedule` validates all three together. `after` and `deep_after` take `s`, `m`, `h`, or `d`, may not exceed 24 hours, and require `deep_after >= after`. `unload_after` takes `"off"` or a duration from `0s` through `30d`, with no ordering rule against `after` and `deep_after`. An invalid swap schedule disables only swap hibernation and an invalid `unload_after` disables only automatic unloading; RimZ never substitutes default durations. `rimz start` warns on each invalid setting (`agents.hibernate` for swap, `agents.hibernate.unload_after` for unload), and `rimz doctor` shows each as an error row, the only errors hibernation reports. `rimz config set` keeps bare numbers as strings for `agents.hibernate.unload_after` and validates it at write time (`crates/rimz/src/config/edit.rs`).

`crates/rimz/src/harness/hibernate.rs::inspect_with` populates both stages in `PreflightReport` (`skipped` for swap, `unload_after`, `unload_active`, and `unload_skipped` for automatic unload). Unloading is active on every platform whenever `enabled` is true and `unload_after` parses to a duration (`unload_skipped` is `"off"` under `unload_after = "off"`, `"disabled"` under `enabled = false`, or the validation error). Off Linux, swap reports `Linux cgroup freezing is unavailable` without probing capabilities, producing no room warning and appearing as uncounted information in doctor's `HIBERNATE` section beside the active unload row. On Linux with `enabled = false`, swap skips probes and reports `disabled`. Otherwise each failed swap check is a warning row, and the first failure becomes `skipped`:

| Doctor check | Passes when |
| --- | --- |
| `systemd-run` | `systemd-run` is on `PATH`. |
| `user manager` | `systemctl --user show-environment` succeeds within 3 seconds. |
| `memory controller` | The user manager's `app.slice` is writable and lists `memory` in `cgroup.controllers`. |
| `cgroup.freeze` | `app.slice/cgroup.freeze` is writable. |
| `memory.reclaim` | `app.slice/memory.reclaim` is writable (Linux 5.19 or newer). |
| `swap` | `/proc/meminfo` reports a positive `SwapTotal`. |
| `swap limit` | Neither `app.slice` nor any of its ancestors up to `/sys/fs/cgroup` has a `memory.swap.max` that reads `0`, is malformed, or cannot be read. A value of `max`, a positive limit, or a missing file passes. |
| `free swap` | Advisory only: a warning when `SwapFree` is 0. It does not skip hibernation. |

The `app.slice` path is `user.slice/user-<uid>.slice/user@<uid>.service/app.slice`, built from the uid. The caller's own cgroup does not matter, so a login shell in `session-N.scope` can use it. A passing `swap limit` does not prove swap is available: a container's cgroup namespace can hide a tighter ancestor limit, and inside a container the virtualized `/proc/meminfo` is the authority on swap.

`crates/rimz/src/harness/hibernate.rs::admit` derives `Admission { available, reason, unload_available, unload_reason }` from `inspect_with` without publishing it (`available` is swap admission, `unload_available` is automatic-unload admission, and `any_available` checks either). `crates/rimz/src/room/birth.rs::RoomContext::birth` publishes it through `Admission::publish` to the runtime cache `live/hibernate/admission.json`, in normal and supervised rooms alike. It publishes twice: before session creation and resume seeding, and again after the health gate and any recovery reset. GC keeps this file regardless of age ([store.md](../store.md)).

Launch planning (`crates/rimz/src/harness/launch_plan.rs`) and `rimz agents explain` require `enabled` and `admission.available` because scopes are Linux swap-only. The producer and helper require `enabled` and `admission.any_available()`. An absent or unreadable cache reads as both unavailable with the reason `admission unavailable; run rimz start`. A fix to the host or schedule takes effect at the next room birth or reattach, even though `rimz doctor` probes live and reports it at once. On Linux, `rimz start` warns about an unavailable swap verdict only when `enabled = true` is explicit (`crates/rimz/src/room/judgment.rs::hibernate_notice`), stating whether automatic unloading still applies after `unload_after` or is off.

## Scopes

### Provider scopes

The launch compiler (`crates/rimz/src/harness/launch_plan.rs`) wraps a ready provider argv on Linux when admission is available, through `crates/rimz/src/harness/hibernate.rs::scope_argv`. It wraps after the bubblewrap view is applied, so `systemd-run` is the outermost command:

```sh
systemd-run --user --scope --quiet --collect -p MemoryAccounting=yes \
  --unit rimz-agent-<workspace_id>-<uuid>.scope --description "RimZ agent <kind>" -- <argv>
```

Each compilation mints a fresh UUIDv7. `crates/rimz/src/proc/cgroup.rs::scope_prefix` replaces each workspace id character outside `[A-Za-z0-9_-]` with `_`, and the launch compiler, discovery, and reconciliation all use that one prefix. The exec wrapper stays outside the scope, so its supervision and leases keep running while the provider is frozen. A provider launched while admission was unavailable has no scope and holds as `NoScope` until it is relaunched.

Qwen's login-shell reentry (`AgentProcessStage::LoginShellReentry`, for a pending provider-account binding) stays unwrapped. The reentry launches a second exec wrapper, which compiles the finalized provider and wraps that. Wrapping the reentry itself would put an exec wrapper inside an agent scope.

### Helper scopes

A detached helper started from inside an agent scope, such as a hook or a `rimz` command the agent runs, would freeze with the agent and count as a foreign process. `crates/rimz/src/child_process.rs::spawn_detached_reaped` prevents this. When `/proc/self/cgroup` names a `rimz-agent-*.scope`, it prefixes the command with `systemd-run --user --scope --quiet --collect --unit rimz-helper-<uuid>.scope --`.

On Linux `crates/rimz/src/child_process.rs::spawn_hook_drainer` requests its own helper scope with `CPUWeight=1000` from every spawner, including a session or an existing helper scope. Apply children inherit that scope, and their ordinary detached helpers stay in it because they escape only agent scopes. It shares command construction with `spawn_detached_reaped`.

The caller supplies the program and a `configure` callback instead of a built `Command`. The callback can run twice, so a plain retry keeps the arguments, environment, working directory, and log descriptors. The parent holds the child for at most two seconds, until `/proc/<pid>/cgroup` shows the exact requested `rimz-helper-*.scope`, never accepting an inherited helper scope as the move. A successful early exit needs no retry. A failed exit or an unconfirmed move kills and reaps the wrapper, then retries without the scope and logs a debug line. Only a confirmed child passes to the shared reaper. Agent-owned background commands (`spawn_detached_reaped_as_agent`) keep the inherited agent scope.

A helper started inside a scoped agent runs `systemd-run` inside the bubblewrap view. The view binds the host root and keeps `XDG_RUNTIME_DIR`, so the user bus at `/run/user/<uid>/bus` stays reachable without an extra bind. The user manager must still be reachable on the host, which the `user manager` check covers.

### Scope identity and discovery

`crates/rimz/src/proc/cgroup.rs::ScopePath` is the validated scope identity that every cgroup operation takes. It is built only from a `0::` membership line that names a direct child of this uid's `app.slice` called `rimz-agent-*.scope`. Recorded paths are validated again before a thaw (`crates/rimz/src/harness/hibernate/wake.rs::recorded_scope`).

`crates/rimz/src/harness/hibernate.rs::ScopeView::probe` finds the scope from the pane's root pid. It resolves the provider process and takes its scope when the name carries this workspace's prefix. Outside that scope it follows the one child that could host an agent through `crates/rimz/src/proc/command.rs::sole_agent_child`, the step shared with resume-id recovery. That step skips RimZ helpers (every `rimz` process except a nested exec wrapper) and children with no command line, such as an unreaped zombie. It stops when no candidate or more than one remains, so a sibling agent cannot lend its process to the probe. The walk passes the exec wrapper, which is either unscoped or in another room's agent scope that it inherited from a multiplexer server started in that agent's pane. The probe then reads the scope's `cgroup.procs` (an unreadable file yields an empty list, as the process readers do elsewhere) and each member's parent chain. The provider lookup's Linux liveness check treats a frozen process in the sleeping or uninterruptible-sleep state as alive and excludes only zombie and dead states, so a probe of a frozen agent still finds its provider.

## Selection

### The producer pass

`crates/rimz/src/harness/hibernate.rs::hibernate_idle_agents` is the `hibernate` step of the sidebar's heavy refresh (`crates/rimz/src/sidebar/refresh/mod.rs::refresh_heavy_lanes`). It does not read read receipts and runs on every platform. Each pass:

1. Updates the focus trail ([Grace stamps](#grace-stamps)).
2. Spawns a paced focus wake when the focused pane has a record ([Focus wakes](#focus-wakes)). Steps 1 and 2 run even when hibernation is disabled or unavailable, so an agent hibernated before a setting change still wakes.
3. Stops unless hibernation is enabled, `admission.any_available()` is true, and `Policy::lenient` has at least one valid configured stage (`swap_schedule` or `unload_after`).
4. For each agent with a pane and a pane pid, calls `crates/rimz/src/harness/hibernate.rs::plan_agent_action` to pick the deepest due `ProducerAction` (`Unload`, or `Swap` carrying `SwapAction::Deepen { step }` or `SwapAction::Freeze`): entries already in `Stage::Unloading` or `Stage::Unloaded`, entries an older binary stripped (`crates/rimz/src/store/hibernate.rs::Entry::is_stripped_unload`), and panes carrying an active `UnloadWakePending` marker are skipped; when `admission.unload_available` is true, `unload_after` is configured, `unload_cheap_eligible` passes (non-provisional resumable session, completed turn, parentless), the helper has not refused an unload since the agent last came to rest (`unload_refused_this_rest` reads the fire record's `unload_refused_at`), and the cheap holds and wake grace clear for `unload_after`, `Unload` wins over freeze or deepen (including for an existing `Stage::Swap` entry); otherwise `plan_swap_action` applies: when `admission.available` and `swap_schedule` hold, a recorded `Stage::Swap` entry selects `Deepen` when its next step is due and an unrecorded agent selects `Freeze` when cheap holds and wake grace clear for `after`.
5. Skips the agent when its fire record shows a spawn in the last 30 seconds. An unrecorded agent whose focus stamp is newer than that fire is not skipped, so the first pass after focus grace can act at once.
6. Writes the fire record, then spawns `rimz agents hibernate --request`. The record is written first because the helper may write its hold reason into the same record at once. A failed spawn clears the fire time.

### The decision

An agent that already has a `Stage::Swap` entry skips every rest and debt check: `plan_swap_action` selects `Deepen` for its next due step and nothing otherwise, including after the final step. The freeze transaction (`crates/rimz/src/harness/hibernate/execute.rs::check_swap_holds`) refuses an agent with any entry as `Hold::AlreadyHibernating`, then takes the first hold `crates/rimz/src/harness/hibernate.rs::swap_holds` gives, which also returns `Hold::WakeClock` right after the resting check while an active `UnloadWakePending` marker stands for the pane:

| Order | Hold | Cause |
| --- | --- | --- |
| 1 | `Ended`, `ProviderSubagent`, `AwaitingInput`, `BudgetPark`, `Compacting`, `Busy` | `idle_stop::resting` refuses the agent: the session ended, it is a provider subagent, a native prompt is open, a budget park holds it, or it is compacting. `Busy` covers an effective status other than idle or success, a parked turn phase, and a running background shell. |
| 2 | `Clock` | The rest clock (`idle_stop::rested_since`) is younger than `after`. |
| 3 | `Focused` | The pane is focused (via `ScopeView::focused` or an active `mux::focus_anchor`). |
| 4 | `RemoteControl` | Remote control is on for the provider. |
| 5 | `KeepWarm` | A keep-warm hold applies, with the same horizon and ping eligibility as cache keepalive (`SeatPolicy::holding`). |
| 6 | `WakeClock` | A wake stamp's grace has not run out ([Grace stamps](#grace-stamps)). |
| 7 | `NoScope` | No scope with this workspace's prefix was found, or the provider is not in it. |
| 8 | `ForeignProcess { pid, comm }` | A member is neither on the provider's in-scope ancestor chain (such as `bwrap` and `sh`) nor able to reach the provider through its parent chain. Siblings under those ancestors are foreign, and so is a member whose chain breaks on an unreadable parent. `comm` is `unknown` when the member's own command cannot be read. |
| 9 | `Owed`, `Message`, `OpenRun` | `idle_stop::debt`: an owed wake, a queued message, or an open turn-lifecycle run (`RunLifecycle::Session` runs settle as their session closes, so they do not hold swap; they refuse unload as `SupervisedRun`). |

`swap_holds` shares idle-stop's resting, rest-clock, and debt predicates. It does not take idle-stop's board or tree vetoes. `Policy::lenient` resolves `swap_schedule` and `unload_after` independently alongside the keep-warm definitions once, before any decision.

## Freeze and deepen

### The freeze helper

`rimz agents hibernate --request` (`crates/rimz/src/cli/agents_cmd/hibernate.rs::run`) runs on every platform: it reads an event-fresh published snapshot and calls `crates/rimz/src/harness/hibernate/execute.rs::run_request` with the room's project root (falling back only to `WorkspaceRecord` when called without one, never to an agent's linked worktree, and refusing when no room root is available). The helper checks `enabled` and `admission.any_available()`, verifies that the agent's pane and root pid match the request, evaluates `plan_agent_action` with focus including any fresh multiplexer focus anchor (`mux::focus_anchor`), and dispatches the selected stage:

- For `ProducerAction::Unload`, it calls `hibernate_agent(..., RequestedStage::Unload, true, ...)` (applying the `unload_after` clock, thawing any existing `Stage::Swap` scope first, and rechecking under `hibernate.lock`). Before it nudges the wrapper, the automatic transaction writes the unload's count (`live/hibernate/unload-count-<digest>.json`); the helper on success and the wrapper once it publishes `Stage::Unloaded` each call `claim_unload_assist`, and whichever removes the file appends the [hibernate assist](./loops.md#the-assist-log) with `unloaded = true` and the delta `reclaimed_bytes` above any prior swap entry's `reclaimed_bytes`, so an unload that lands after its requester timed out still counts, once. On success the helper also clears the fire record's hold. Structural unload holds (`NoWrapper`, `SessionPersistenceDisabled`, `SupervisedRun`, `ResumePreflight`) append a deduplicated hold assist through the fire record and record `unload_refused_at`, and the helper then runs `plan_swap_action` against the record the refusal left and dispatches any swap action it selects, so a refused unload falls through to the swap stage for the rest of that rest. Unload errors append a deduplicated hold assist; transient holds end without a record.
- For `SwapAction::Freeze`, it calls the same swap transaction (`hibernate_swap_agent` with `apply_clock = true`) that manual `hibernate_agent` uses. A `NoScope` or `ForeignProcess` hold appends a deduplicated hold assist; any other hold ends without a record.
- For `SwapAction::Deepen`, it reads the agent's entry and runs the deepen transaction on its recorded scope.

A `Freeze` action runs the freeze transaction under `hibernate.lock`:

1. Re-read the published snapshot, probe again, and require the same scope, the same provider pid, and no swap hold (`check_swap_holds`). This gives the final decision a fresh rest clock, focus, and message and run debt. The raw store snapshot lacks focus, so the helper uses the enriched view.
2. Freeze: write `1` to `cgroup.freeze` and poll `cgroup.events` every 10 ms for `frozen 1`, for at most two seconds. A failed write returns its error at once. A read error or the timeout thaws the scope and fails, and the timeout's error is `FreezeTimeout`.
3. Read `memory_stat` and keep the anonymous bytes as `anon_at_freeze`.
4. Reclaim step 0, which targets half of `anon_at_freeze`.
5. Publish the entry with step 0, the reclaimed bytes, and `frozen_at` set to the time of publication. The deepen deadlines count from this time, after the first reclaim.

A failure in steps 3 to 5 thaws the scope and publishes nothing. On success the helper clears the fire record's hold and appends a [hibernate assist](./loops.md#the-assist-log) with `frozen = true` and the reclaimed bytes.

Holds that cost a probe (`NoScope`, `ForeignProcess`) and failed freeze or reclaim attempts append an assist only when the reason differs from the one in the fire record. A repeated hold therefore costs nothing in the assist log.

### Reclaim steps

`crates/rimz/src/config/agents.rs::Schedule` owns the step clock, shared by the producer, the helper, and `rimz agents show`. With `span = deep_after - after`, step `k` is due at `frozen_at + min(k * 30m, span)` and targets `anon_at_freeze * (span - min(k * 30m, span)) / (2 * span)` resident anonymous bytes. The final step is `ceil(span / 30m)`. A zero span targets zero at once, so the freeze reclaims everything. The default schedule:

| Step | Rest time | Target resident anonymous memory |
| --- | --- | --- |
| 0 (freeze) | 30 minutes | 50% |
| 1 | 60 minutes | about 33% |
| 2 | 90 minutes | about 17% |
| 3 (final) | 120 minutes | 0 |

Each step requests `max(0, anon_now - target)` bytes, never the original allocation or file-backed memory. A zero request still advances the step, and a partial reclaim does not retry a completed step. An overdue entry advances one step per transaction, so a pass that runs late does not jump to the target for the current rest time. `crates/rimz/src/proc/cgroup.rs::reclaim` measures `memory.current` before and after, writes `<bytes> swappiness=200` to `memory.reclaim`, retries without `swappiness` on `EINVAL`, and accepts `EAGAIN` as a partial reclaim. A zero-byte request skips the kernel write. The cgroup operations take an injected filesystem root, so tests run without a live freezer or swap.

### Deepening

A `Deepen` action runs the deepen transaction under `hibernate.lock`. It re-reads the entry and requires the same scope and `frozen_at`, so a stretch that a wake withdrew or a new freeze replaced is never recreated. It checks that the scope is still frozen, reclaims, and checks again before it publishes. A missing or thawed scope loses its entry at either check. A successful step updates `step` and adds to the cumulative `reclaimed_bytes`, and leaves `frozen_at` unchanged. A failed reclaim keeps the previous step, so the next due pass retries it. Each step appends an assist with that step's byte delta and `frozen = false`.

### Lock hold and wake latency

Each transaction holds `hibernate.lock` for one reclaim. Input that arrives during a reclaim waits for publication, then thaws and withdraws the entry before transport. Wake latency can therefore include the rest of the freeze confirmation (at most two seconds), the reclaim, and publication. Reclaim has no time bound of its own: the kernel decides how long it takes. The lock uses the standard 30-second timeout.

## What a frozen row shows

`crates/rimz/src/harness/hibernate.rs::project_hibernation` attaches a `Hibernation` (`frozen_at`, `step`, `reclaimed_bytes`, `wake_error`, and `unloaded_at` when `stage` is `unloaded`) to each open row that has an entry of the same kind and session id, and marks transient unload transitions (`Stage::Unloading` or an active `UnloadWakePending` marker for the row's pane) so `AgentState::is_unloaded` holds across unloading, unloaded, and resuming states. Read-only folds reuse the atomic record's cached parse; locked record updates remain uncached. The projection drives the [hibernated sidebar cadence](../sidebar/state.md#cadences), not lifecycle: a hibernated row keeps its displayed status and status glyph, ranking, unread episodes, notifications, and turn-completion behaviour. `crates/rimz/src/store/snapshot/row.rs::AgentCard::from_agent` copies `crates/rimz/src/agents/state.rs::Hibernation::is_unloaded` to `AgentCard::unloaded`, which drives only the sidebar card's `card.unloaded` badge while the agent is in the unloaded stage. A pending wait keeps its working or sleeping classification, and idle-stop reads the real state, so an armed wait still holds a frozen agent as sleeping. Cache keepalive skips rows with an entry; idle compaction wakes eligible swap-frozen rows and skips unloaded, unloading, or resuming rows.

`rimz agents list --json` and `show --json` carry `hibernation` whenever the row carries the projection, including `unloaded_at` once the entry reaches the unloaded stage. An entry with no matching live row shows nowhere. `rimz agents show` renders `hibernating since <frozen_at>, step <n> of <final>, <bytes> reclaimed` for swap-frozen rows, or `unloaded since <unloaded_at>, <bytes> reclaimed` for unloaded rows, and appends `, wake failed: <error>` when `wake_error` is set. `<final>` comes from the current machine config's `swap_schedule()` and prints `?` when that swap schedule is invalid. [stats.md](../stats.md) counts freezes and automatic unloads and keeps reclaimed memory apart from GC disk recovery.

## Unload stage

Manual `rimz agents hibernate <target> [--unload]` enters the unloaded stage directly with `--unload`, or when swap hibernation is not admitted on the host; automatic unloading from `run_request` calls the same `crates/rimz/src/harness/hibernate/execute.rs::hibernate_agent` entry point with `apply_clock = true`. `hibernate_agent` enforces the resting, focus, remote-control, keep-warm, and debt holds (skipping rest-duration clocks on manual calls so `--unload` works under `unload_after = "off"`, while automatic calls enforce `unload_after` and refuse under `"off"`), requires a live wrapper control socket (`wrap.<digest>.sock` under `sock/`), and requires a resumable parentless session that has completed a turn, runs without a session-persistence-off flag (`LaunchSpec::no_session_flags` inspected on the live provider process argv after unwrapping `systemd-run`, `bwrap`, and `env` prefixes and stopping at `--`, failing closed at preflight if the live argv is unreadable), supervises no run, and passes the shared resume preflight (`crates/rimz/src/harness/resume_preflight.rs`, shared with `crates/rimz/src/harness/resume.rs`). The manual command (`crates/rimz/src/cli/agents_cmd/hibernate.rs::dispatch`) reads the pane's root pid from the backend's pane listing with the room's runtime paths, since Zellij reports no pane pid natively and `list_panes` merges it from the presence plugin's topology cache ([multiplexers.md](../multiplexers.md#zellij-backend-caveats)), and refuses with the `NoWrapper` reason when none resolves; it counts the pane as focused when the backend's client view cannot be read, and its recheck under the lock drains hooks, re-reads the audit projection, and refuses when the pane's root pid changed. A manual row comes from the store, which never carries a budget park, so `hibernate_agent` projects one onto it and onto each recheck (`crates/rimz/src/harness/budget.rs::project_park`), as the published snapshot does for the producer's rows.

Under `hibernate.lock`, an unload transaction thaws any existing swap-stage scope first, records `Stage::Unloading` with the wrapper PID and start token, nudges the wrapper's control socket, and releases `hibernate.lock` before polling for completion. While `Stage::Unloading` or `Stage::Unloaded` stands, `crates/rimz/src/store/writer/lifecycle.rs::Store::append_agent_lifecycle` fences provider lifecycle observations so a provider's exit hook cannot stamp the card ended or restamp its owner: a fenced observation is neither logged nor applied, and its hook frame (`crates/rimz/src/hook_drain/lifecycle/mod.rs::handle_lifecycle_frame`) returns its reply at once, so a fenced `SessionEnd` runs no session-end side effect. On Unix, the wrapper (`crates/rimz/src/cli/agents_cmd/exec/supervisor.rs::supervise_child`) multiplexes child exit (`SIGCHLD`), termination signals (`SIGHUP`, `SIGTERM`), and the control socket on a single `poll` loop with no extra watcher thread; on an unload nudge, or when its re-read every `PARK_STRAND_POLL` (5 seconds) finds a `Stage::Unloading` entry naming its pane with no nudge (a requester that died between recording the entry and its nudge sends none), it samples the provider's process tree (`crates/rimz/src/harness/hibernate.rs::ProviderTree`), stops its provider with `SIGTERM` then `SIGKILL` after `UNLOAD_KILL_GRACE` (the stop's owner-exit bound, `OWNER_EXIT_BOUND`), attaches wrapper ownership to the row so a stop or restart arriving during the drain still resolves the agent, and drains hook ingress (bounded by `UNLOAD_HOOK_DRAIN_WAIT`). A hangup that arrived meanwhile is a stop or restart closing the pane, whose thaw skips a `Stage::Unloading` entry, so the wrapper withdraws the entry naming its pane and settles as a close. Otherwise it releases its LSP lease, restores termios, acquires `hibernate.lock` to verify its `Stage::Unloading` entry still stands before publishing `Stage::Unloaded` with the resident bytes of the sampled processes that exited added to `reclaimed_bytes` (settling cleanly without overwriting if withdrawn), claims the unload's assist (`claim_unload_assist`), drops its heavy leases, and re-execs at the same PID into `rimz agents exec <kind> --hold-unloaded <path> --control-sock-fd <fd>` (`crates/rimz/src/harness/launch.rs::hold_unloaded_argv`), carrying the card handle from `crates/rimz/src/agents/pane_title.rs::card_handle`. If the requester's wait times out while the wrapper is still live, `Stage::Unloading` stays standing so the lifecycle fence remains up until the wrapper finishes publishing `Stage::Unloaded` or dies (in which case the requester or reconciliation withdraws it).

The thin hold image (`crates/rimz/src/cli/agents_cmd/exec.rs::run_hold_unloaded`, `crates/rimz/src/cli/agents_cmd/exec/hold_screen.rs`, and `crates/rimz/src/cli/agents_cmd/exec/supervisor.rs::hold_loop_with`) resolves the user's theme directly from `$RIMZ_HOME/theme.toml` through `crates/rimz/src/config/theme.rs::ThemeConfig::load_lenient` and the shared theme core (keeping the hold under its 4 MiB memory budget and honoring `NO_COLOR`), resets DEC private modes and the kitty keyboard stack on both screens by writing `crates/rimz/src/remote/tty.rs::EMULATOR_RESET`, leaving the alternate screen (`ESC[?1049l`), and writing `EMULATOR_RESET` again, then enters the alternate screen with the cursor hidden and draws the centered rest screen (waiting for a real size at `0x0`). `crates/rimz/src/main.rs::log_filter_for` routes `agents exec ... --hold-unloaded` through `RENDERED_PANE_LOG_FILTER` (`"off"`) on the stderr layer so library `tracing` warnings stay off the screen. The hold loop polls its cleanup signal pipe (`SIGHUP`/`SIGTERM` at index 0), its control socket, its terminal in raw mode with `ISIG` cleared, and a dedicated `SIGWINCH` pipe so resize events redraw immediately while the 1 s poll pass rewrites the screen only when the pane size or rounded `age_short` value changes. On any keypress (including Ctrl-C), wake nudge, or stripped entry (`Entry::is_stripped_unload`), the loop consumes buffered input, restores termios to cooked mode on return, withdraws the entry, and returns `HoldExit::Resume`. `crates/rimz/src/cli/agents_cmd/exec/hold_screen.rs::write_waking_frame` then leaves the alternate screen, pushes the prior main-screen frame into scrollback with one newline per row without erasing history, draws the waking block at the resting block's rows, parks the cursor at column 1 of the last row, and shows the cursor before `exec` of the exact-ID resume at the same PID. A resume failure on any of the three return paths (in-hold build or exec failure, `run_exec_inner` fallback, or `crates/rimz/src/cli/agents_cmd/exec.rs::resume_failed` when the provider never reported after the resume stamp or exited within `CARD_EVIDENCE_WINDOW` of it) returns to the alternate screen with `attach_on_start = true` (on re-exec) and `wake_error` set, replacing the hint lines with one error block (wrapping up to three lines and pointing to `rimz agents show <address>` when cut) while leaving the row unended and queued messages intact. Closing or replacing callers use `crates/rimz/src/harness/hibernate/wake.rs::thaw_pane` (`thaw_pane_at`, `thaw_pane_in`), which writes a closing marker in `StatePaths::cache_dir` and withdraws the unloaded (or stripped) entry without nudging the control socket so the wrapper closes on signal without starting a provider. Restart and molt take that withdrawal through `crates/rimz/src/launcher/agent_pane.rs::find_for_close` as a `ClosingWithdrawal`: unless the caller confirms it once its replacement binds, dropping it records the entry again and then clears the closing marker, so a failed restart or molt leaves the agent held and wakeable. On a hold close (`HoldExit::Close`), the wrapper leaves the alternate screen and shows the cursor best effort, then `crates/rimz/src/cli/agents_cmd/exec.rs::settle_closed_unloaded_hold` withdraws the entry naming its pane when the session is bound to another pane (`session_bound_to_another_pane`: a replacement took over) or the close is deliberate (`close_is_deliberate`), and runs the shared `finish_session_end` tail (end stamp, session settlement, and worktree cleanup) only for a deliberate close of a session no other pane holds, so a superseded hold ends nothing, a deliberate pane close clears the entry, and a multiplexer crash or host reboot leaves the standing `Stage::Unloaded` entry intact for rebirth.

## Wake

### Synchronous wake

`crates/rimz/src/harness/hibernate/wake.rs::wake_pane` thaws a swap-frozen pane (`Woken::Thawed`), returns `Woken::Resuming` without withdrawing or nudging when a `Stage::Unloading` entry or active `UnloadWakePending` marker stands, or withdraws a `Stage::Unloaded` entry, writes a per-pane `UnloadWakePending` marker (`live/hibernate-resuming/<pane digest>.json`), and nudges its wrapper to resume (`Woken::Resuming`) before its caller writes to or focuses it; a stripped entry is withdrawn and its hold nudged the same way, without a marker, since it names no wrapper. `Woken` is `#[must_use]`, so every caller handles `Woken::Resuming` explicitly: message delivery holds at `ProviderStarting` before claiming and lets the `Registered` delivery checkpoint deliver once (preserving the original delivery policy on immediate fallback); raw pane writers wait through `crates/rimz/src/launcher/agent_pane.rs::wait_for_resumed_provider` (holding no store, hibernate, board, or pane locks) and refuse on failure or timeout without typing, the wait ending at its timeout or, for a kind that reports no start on resume, one poll past the prompt delivery window after the marker's resume stamp, whichever is later (`wake_ready_deadline`), since such a kind reads ready only then; focus callers return at once. `wake_pane_at` does the same for a caller that has state paths but no `Store`, and opens or creates none. `wake_swap_pane` runs through the same `wake_with` path with `UnloadedWakePolicy::Decline`, so a swap-only thaw writes `WakeStamp::Sync` and shares lock-timeout recovery while declining unloaded, unloading, or resuming panes without waking them, for idle compaction (`crates/rimz/src/launcher/agent_pane.rs::find_loaded`). Closing and replacing callers use `thaw_pane`, `thaw_pane_at`, and the crate-private `thaw_pane_in`, which thaw swap-frozen panes (`Thawed::Thawed`) and withdraw unloaded or stripped entries marked closing without nudging the wrapper (`Thawed::Withdrawn`). All of them return `NotHibernating` (or `true` for `wake_swap_pane`) at once when the room has neither `hibernate.lock` nor a record and no active `UnloadWakePending` marker, so ordinary pane input in such a room creates no lock or stamp, and none ever withdraws an entry in `Stage::Unloading`. Under the lock, a synchronous wake:

1. Writes the pane's synchronous wake stamp before it reads the record, so a freeze helper that publishes later still sees the grace. A failed stamp write stops the wake before any thaw.
2. Reads the pane's entries. With none it returns `NotHibernating`.
3. For each entry, thaws its scope unless the scope is already gone, and appends a `wake` diagnostic. A recorded scope path that fails validation (`recorded_scope`) returns `InvalidScope` before any thaw or diagnostic, and the entry stays.
4. On a thaw failure, saves the error as the entry's `wake_error`, keeps the entry, and returns the error, so the caller stops before transport.
5. On success, starts the refault sampler when `memory.stat` is readable, withdraws the entry, and returns `Thawed`.

A later successful wake withdraws the entry and its `wake_error` together, so a failed wake from a detached focus helper stays visible in `rimz agents show` without changing the sidebar status.

| Caller | Function | Then |
| --- | --- | --- |
| Message delivery | `crates/rimz/src/message/dispatch.rs::dispatch_targets`, `crates/rimz/src/message/deliver.rs::attempt_delivery`, and `crates/rimz/src/message/send.rs::send_batch_to_live_pane`, after a hosting read answers the receiver in that pane | wakes before claiming; on `Woken::Resuming` or an unloading/resuming pane, holds every urgency at `ProviderStarting` without claiming so the resumed provider's `Registered` checkpoint delivers it once; on swap thaw writes the batch once the read under the pane lock still answers it there, else releases the claim to `Queued` |
| `rimz answer` | `crates/rimz/src/cli/answer.rs::run`, through `crates/rimz/src/launcher/agent_pane.rs::open_writer` | on `Woken::Resuming` waits for readiness through `wait_for_resumed_provider` holding no locks and refuses with exit 2 on failure or timeout without typing; otherwise takes the pane lock, re-reads hosting, and writes the answer keys, or exits 2 when the agent left the pane |
| `rimz pane send` of a pane id | `crates/rimz/src/cli/pane.rs::send` | on `Woken::Resuming` waits for readiness through `wait_for_resumed_provider_at` holding no locks and refuses on failure or timeout without typing; otherwise locks the pane and writes the keys |
| `rimz pane send @agent` | `crates/rimz/src/cli/pane.rs::agent_writer`, through `crates/rimz/src/launcher/agent_pane.rs::open_writer` | on `Woken::Resuming` waits for readiness through `wait_for_resumed_provider` holding no locks and refuses on failure or timeout without typing; otherwise takes the pane lock, re-reads hosting, and writes the keys, or refuses when the agent left the pane |
| Budget park helper | `crates/rimz/src/cli/agents_cmd/budget_park.rs::run_budget_park`, through `crates/rimz/src/launcher/agent_pane.rs::open_writer` | on `Woken::Resuming` waits for readiness through `wait_for_resumed_provider` holding no locks and refuses on failure or timeout without typing; otherwise takes the pane lock, re-reads hosting, and sends Esc, or presses and settles nothing when the agent left the pane. A wake failure ends the helper. |
| Idle compaction helper | `crates/rimz/src/cli/agents_cmd/idle_compact.rs::run_idle_compact`, through `crates/rimz/src/launcher/agent_pane.rs::find_loaded` (`wake_swap_pane`) | skips unloaded or resuming panes without waking them; thaws swap-frozen panes, re-reads hosting, rechecks the cache window, then queues the compact command, or nothing when the agent left the pane. A wake failure ends the helper. |
| `rimz pane focus` of a pane id or the sidebar | `crates/rimz/src/cli/pane.rs::focus` | focuses the pane |
| `rimz pane focus @agent` | `crates/rimz/src/cli/pane.rs::focus_agent`, through `crates/rimz/src/launcher/agent_pane.rs::find` | re-reads hosting after the wake, then focuses the pane, or nothing when the agent left it |
| `rimz agents focus`, `rimz teams focus` | `crates/rimz/src/cli/agents_cmd/show.rs::focus_resolved`, through `crates/rimz/src/launcher/agent_pane.rs::find` | re-reads hosting after the wake, then focuses the pane, or nothing when the agent left it |
| A resume that finds the agent live | `crates/rimz/src/cli/agents_cmd/resume.rs::resume_lane`, `crates/rimz/src/launcher/reconcile.rs::focus_existing`, through `crates/rimz/src/launcher/agent_pane.rs::find` | re-reads hosting after the wake, then focuses the pane, or nothing when the agent left it |
| `rimz agents restart`, `rimz teams restart` | `crates/rimz/src/cli/agents_cmd/restart.rs::restart_resolved`, through `crates/rimz/src/launcher/agent_pane.rs::find_for_close` (`thaw_pane`) after its checks | re-reads hosting after the thaw/withdrawal, then opens the replacement and, once it binds, confirms the withdrawal and closes the old pane, or refuses when the agent left the pane; a refusal or start failure before the bind restores the withdrawn entry |
| `rimz agents molt` | `crates/rimz/src/launcher/molt.rs::MoltSource::launch`, through `crates/rimz/src/launcher/agent_pane.rs::find_for_close` (`thaw_pane`) | re-reads hosting after the thaw/withdrawal, then opens the replacement and, once it binds, confirms the withdrawal and books the caller's pane to close at its turn end, or refuses when the caller left the pane; a refusal or start failure before the bind restores the withdrawn entry |
| `rimz agents stop` | `crates/rimz/src/launcher/stop.rs::Stopper::close` (`thaw_pane`) | re-reads hosting after the thaw/withdrawal, then closes the pane |
| Supervised run cleanup | `crates/rimz/src/cli/supervised/pane.rs::close_run_pane` (`thaw_pane`) | closes the run's pane |
| Orphaned subagent repair | `crates/rimz/src/cli/agents_cmd/orphan_subagent.rs::repair_orphan` | closes the pane |
| Background views | `crates/rimz/src/daemon_view.rs::close_surplus_panes` (`thaw_pane_at`) | closes the pane. A failed thaw ends the pass with `Retry`. |
| Exec wrapper exit | `crates/rimz/src/cli/agents_cmd/exec.rs::close_own_pane` (`thaw_pane_at`) | closes its own pane. A thaw failure is logged and the pane still closes. |
| Session retirement | `crates/rimz/src/harness/schedule/arm.rs::retire_session_in` (`thaw_pane_in`) | retires the session's wait rows. A thaw failure is logged. |

`rimz pane send` outside a managed room is ordinary multiplexer input and wakes nothing. Typed keys that arrive before a thaw stay queued in the pty and reach the provider after it.

`xtask/src/invariants.rs::ensure_pane_writes_wake_first` guards the writers. Outside the multiplexer layer and test sources, each function that contains `PaneWriter::open(` must contain an earlier `hibernate::wake_pane(`, `hibernate::wake_pane_at(`, or `hibernate::wake_pane_in(` in the same function. The multiplexer layer is exempt so it takes no harness dependency. The check has no caller allowlist, and its regression test rejects an open placed before the wake. It does not see pane closes: a new close path must call `hibernate::thaw_pane`, `thaw_pane_at`, or `thaw_pane_in` itself so a swap-frozen pane thaws before closing and an unloaded pane withdraws its entry without resuming its provider.

### Lock-timeout recovery

Only a timeout on `hibernate.lock` lets a wake go on without the lock. Every other lock error and every thaw failure still stops the wake. A focus helper first completes its dwell if it has not run one yet, then samples focus again, and returns `NotHibernating` if the user left. Then `wake_workspace_unlocked`:

1. Writes the workspace-wide wake stamp, without the lock. A failed write stops the wake.
2. Thaws every scope with this workspace's prefix, including scopes the helper froze but has not yet recorded.
3. For each entry in the workspace except `Unloading` entries and the `Unloaded` entries of other panes (every `Unloaded` entry under `UnloadedWakePolicy::Decline`), appends a `wake` diagnostic with trigger `lock_timeout` and withdraws the entry through the store's record update, which takes the workspace lock; for an `Unloaded` entry it first clears any stale closing marker and records the pane's `UnloadWakePending` marker, and it nudges the hold of each withdrawn `Unloaded` or stripped entry. Only the target pane's unloaded agent resumes, so one send never cold-starts every unloaded provider at once. `Unloading` entries are left in place so the provider-stop lifecycle fence stays up until the unload transaction finishes or rolls back.
4. Appends one `wake_lock_timeout` diagnostic.

It returns `Thawed` when the requested pane had a swap entry, `Resuming` when it had an unloading, unloaded, or stripped entry (or active `UnloadWakePending` marker), and `NotHibernating` otherwise, and starts no refault samplers. The room-wide reset is reserved for this case. The workspace stamp holds every pane for the full `after`, so agents that stay idle freeze again only after that grace. If a delayed helper later publishes an entry over a thawed scope, the next wake of that pane, deepen step, or start reconciliation withdraws it.

### Focus wakes

The sidebar import graph cannot write the store, so it never wakes synchronously. It spawns the hidden `rimz agents wake --request` helper (`crates/rimz/src/cli/agents_cmd/hibernate.rs::wake`), which runs `crates/rimz/src/harness/hibernate/wake.rs::wake_request`. Three paths spawn it:

- A room-host focus event from either backend: `crates/rimz/src/sidebar_pane/app/plane.rs` calls `wake_focused` for each `FocusChanged` event.
- A producer pass that sees a focused pane with an entry. This repairs a lost event, or focus that arrived before the entry was published.
- A sidebar card click (`crates/rimz/src/sidebar_pane/app/focus.rs::spawn_pane_focus`), before the focus request.

The first two paths share a per-pane pacing of two seconds in `live/hibernate/wake.json` and spawn only for a pane with an entry. A card click spawns unpaced when it runs on the focus worker (dropping superseded queued clicks before spawning), and the helper returns at once for a pane without an entry. Sidebar toggle and pane zoom are browsing actions: they wake nothing directly, and the focus change reaches the helper through the room host or the producer repair. A command that names its target wakes synchronously instead ([Synchronous wake](#synchronous-wake)).

The helper waits for a dwell so that a passing glance does not thaw an agent. A pane without an entry needs no dwell and writes no stamp. For a pane with an entry, `focus_dwell` measures time from the request's `requested_at_ms`, or from helper start when it is absent:

1. When one second has already passed, it samples focus and thaws only if the pane is focused (`dwell = elapsed`).
2. Otherwise it waits until 250 ms, then samples the pty's input queue as a baseline.
3. It polls the queue every 50 ms. Growth past the baseline samples focus: a focused pane thaws at once (`dwell = input`), and an unfocused pane aborts, because a focus-out report can itself grow the queue.
4. At one second it samples focus and thaws only if the pane is focused (`dwell = elapsed`).

A focus sample calls the backend's `client_view` with a 250 ms command timeout. Some attached client's focused pane must match. Detailed client rows take precedence, and only a view without them falls back to the summarized pane ids. A failed sample counts as focused. The helper samples focus again after it gets the lock, so time spent waiting for another transaction cannot turn a departure into a thaw. An entry published while the helper waited for the lock still gets a dwell. A glance that ends without a thaw writes no stamp, record change, or diagnostic.

The 250 ms settle absorbs a focus-in report that reaches the pty before the baseline sample. It does not cover a report that arrives later. A sidebar click spawns the helper before the click's focus request reaches the multiplexer, and a cross-tab jump can wait up to `PAINT_WAIT` (500 ms, `crates/rimz/src/sidebar_pane/app/focus_push.rs`) before focus moves. A focus-in report that lands after the baseline counts as input, so a focused pane can thaw before the one-second expiry without a key typed.

Keys typed in the first 250 ms can wait until the one-second expiry, and input followed by a departure stays queued until a later wake. Codex can read the Enter of a queued paste-like burst as a newline. Early input waking narrows that window but does not close it.

`crates/rimz/src/proc/mod.rs::input_tty` opens the pty for the queue samples. It reads the provider's controlling terminal from `tty_nr` in `/proc/<pid>/stat` and maps a Unix98 pts device number (majors 136 to 143) to `/dev/pts/N`. This works whatever the provider's dumpability and needs no backend tty lookup. It opens the device read-only with `O_NOCTTY | O_NONBLOCK | O_CLOEXEC`. A zero or non-pts device, an unreadable stat file, a failed open, or a platform other than Linux yields no handle, which removes early waking and keeps the one-second expiry. `FIONREAD` counts queued bytes without reading them, so the probe is not a pane read under the pane I/O invariant.

### Grace stamps

A wake stamp keeps a just-woken agent from hibernating again at the next pass. `plan_agent_action` and `hibernate_agent` share one predicate, `wake_stamp_holds` (through `common_holds`), parameterized by the stage's clock (`after` for swap, `unload_after` for unload). The stamps and the other runtime caches live under the room's runtime `live/hibernate/` directory (except `UnloadWakePending` under `live/hibernate-resuming/`):

| File | Writer | Content | Effect |
| --- | --- | --- | --- |
| `woke-<pane digest>.json`, synchronous | Synchronous wake, under the lock, before it reads the record | a bare timestamp | holds the pane for the full stage clock (`after` for swap, `unload_after` for unload) |
| `woke-<pane digest>.json`, focus | The focus helper, after it wakes a recorded entry (best-effort) | `{"focus": <timestamp>}` | holds the pane for 10 seconds after the later of the wake and the pane's last departure in `focus.json` |
| `woke-workspace.json` | Lock-timeout recovery, without the lock | a bare timestamp | holds every pane for the full stage clock (`after` for swap, `unload_after` for unload) |
| `live/hibernate-resuming/<pane digest>.json` | Synchronous wake, keypress wake, exec wrapper resume stamp, and lifecycle `Registered` reactor | `UnloadWakePending` (`kind`, `agent_id`, `pane_id`, `requested_at`, optional `stamped_at`, wrapper pid and start token) | closes the startup gap between entry withdrawal and provider readiness so writers, repeat wakes, and the producer see `Resuming` until the resumed provider reports or its fallback window passes |
| `focus.json` | The producer only | the focused pane and recent departures | departure times for the focus stamp, pruned to 10 seconds |
| `wake.json` | Focus-wake spawns from host events and the producer | last spawn per pane | two-second focus-wake pacing |
| `<agent digest>.json` | The producer (`fired_at`) and the hibernation helper (`hold`) | the fire record | 30-second spawn pacing and hold-assist deduplication |
| `admission.json` | Room birth | the admission verdict (`available`, `reason`, `unload_available`, `unload_reason`) | [Configuration and admission](#configuration-and-admission) |

These are atomic cache writes without a durable fsync. A missing or unreadable stamp grants no grace. A failed focus-stamp write still withdraws the thawed entry, since the stamp only grants grace. The producer rewrites `focus.json` only when the focused pane changes, recording the previous pane's departure, and never edits a wake stamp, so it cannot shorten a synchronous wake's grace. Without a trail entry, the focus stamp counts from the wake. Focus itself still blocks a new freeze (hold 3). A new turn moves the rest clock and restores the full `after` on its own, and a new freeze starts the reclaim steps again from step 0.

### Shutdown paths

Paths that signal or close agents thaw before they act:

- The process sweep (`crates/rimz/src/mux/recovery.rs::sweep_orphan_processes`) thaws the workspace's scopes before it selects targets, and thaws each target's own scope before its SIGTERM.
- A supervised child (`crates/rimz/src/child_process.rs::SupervisedChild::signal_term`) thaws its own scope before SIGTERM.
- Pane closes wake through the callers in the [synchronous wake table](#synchronous-wake).

## Start reconciliation

Hibernation reconciliation runs on every platform, split between live-room entry and dead-room rebirth so a rebirth can relaunch unloaded roots into `--hold-unloaded` before stale entries are swept:

- When `crates/rimz/src/cli/room/mod.rs::birth_managed_room` enters an already-live session, after the backend is picked, it runs `crates/rimz/src/harness/hibernate/wake.rs::reconcile_at`. A boundary-only birth of a dead room (`crates/rimz/src/harness/rebirth.rs::record_boundary_at`, used when rebirth inspection fails or on a reset) clears dead-wrapper `UnloadWakePending` markers (`crates/rimz/src/harness/hibernate.rs::clear_dead_unload_wake_pending`) and runs `reconcile_at`.
- When a dead room goes through rebirth (`crates/rimz/src/harness/rebirth.rs::RebirthPlan`), inspection snapshots standing `Stage::Unloaded` entries without reconciling yet. Under a recovering disposition (`RecoverKeep` or `RecoverDrop`), materialization rewrites each recovered unloaded root (flat or named-team seat) through `crates/rimz/src/harness/launch.rs::hold_unloaded_argv` with `attach_on_start = true`, the agent's card handle from `crates/rimz/src/agents/pane_title.rs::card_handle`, and any persisted `wake_error`, instead of starting a provider. `RebirthPlan::settle` clears stale `UnloadWakePending` and closing markers for dead unloaded panes (plus all dead-wrapper `UnloadWakePending` markers on a boundary), then runs `crates/rimz/src/harness/hibernate/wake.rs::reconcile_keeping_unloaded_at` shielding only the recovered unloaded keys so every unrecovered dead-wrapper unloaded entry (declined, deferred, skipped, worktree-gone, or orphan), every stranded `Stage::Unloading` entry, and every dead `Stage::Swap` entry is withdrawn.
- When a recovered hold wrapper starts in its new pane, `crates/rimz/src/cli/agents_cmd/exec.rs::attach_and_record_unloaded` binds wrapper ownership through `Store::attach_agent_pane`, clears any marker on that pane without writing `UnloadWakePending`, and re-points the `Stage::Unloaded` entry at the new pane and wrapper PID before resetting terminal modes and drawing the alternate-screen rest screen (or its error block when `wake_error` is set). `crates/rimz/src/harness/rebirth.rs::SeededRecovery::confirm` calls `crates/rimz/src/harness/hibernate/wake.rs::withdraw_dead_unloaded_at` for any recovered unloaded agent whose tab failed to open so its lifecycle hooks are not left fenced. Swap-stage entries are not shielded: dead swap entries are withdrawn and their agents recover through normal provider resume ([fleet.md § Rebirth](./fleet.md#rebirth)).

Reconciliation (`reconcile_at` and `reconcile_keeping_unloaded_at`) returns at once when the room has neither a record nor a scope with its prefix. Otherwise, under `hibernate.lock`, it:

1. Withdraws each `Stage::Swap` entry whose scope is missing or not frozen (or unconditionally off Linux), each `Stage::Unloaded` entry whose wrapper process is not live and is not in the rebirth shield set, any stranded `Stage::Unloading` entry whose wrapper process is not live (or carries no wrapper PID), and each stripped entry, nudging its hold to resume.
2. On Linux, thaws each scope with this workspace's prefix that has no swap entry and is frozen or has a freeze requested (`cgroup.freeze` reads `1`), whether or not `cgroup.events` has confirmed it.

Scopes of other workspaces are untouched. A missing, corrupt, or unknown-version record reads as empty ([store.md](../store.md)), so reconciliation then thaws every frozen scope of the workspace.

## Wake diagnostics

`crates/rimz/src/diag/hibernate.rs` appends best-effort records to the rotating log `audit/hibernate.log.jsonl` in the workspace state directory. They are diagnostic evidence only, never assists or inputs to a decision, and a failed append, counter read, or sampler spawn never delays input. Every record carries `at`, `workspace_id`, and `pane_id`. `wake` and `wake_refault` also carry `kind` and `agent_id`.

| `event` | Written | Fields |
| --- | --- | --- |
| `wake` | Once per entry at each wake exit, before withdrawal, including a failed locked thaw | `frozen_at`, `step`, `anon_at_freeze`, `reclaimed_bytes`, `trigger` (`sync`, `helper`, or `lock_timeout`), `thaw_ms`, `focus_to_thaw_ms`, `dwell`, `error` |
| `wake_refault` | Once by the refault sampler, after a successful locked thaw | `thawed_at`, and `samples`, each with `after_ms`, `refault_anon`, and `refault_file` |
| `wake_lock_timeout` | Once after a lock-timeout recovery | `lock_path`, `withdrawn` (the number of entries withdrawn) |

For a locked wake, `thaw_ms` runs from wake entry to the thaw write, lock acquisition included. For lock-timeout recovery it runs to the end of the workspace-wide thaw and is the same for every entry. `focus_to_thaw_ms` is set on helper wakes whose request carries `requested_at_ms`, includes the dwell, and is null otherwise. `dwell` is `input` or `elapsed` on helper wakes and is omitted from the other triggers. `error` is null on success and carries the thaw failure otherwise, with the latency measured through the failed attempt.

The refault sampler is the hidden `rimz agents wake-refault --request` helper. A locked thaw that reads `memory.stat` passes it the `workingset_refault_anon` and `workingset_refault_file` counters as a baseline. It samples at about 1, 10, and 60 seconds after the thaw and records the cumulative deltas from that baseline. `after_ms` is the measured time since the thaw, and a counter that decreases gives a delta of zero. A missing or unreadable scope ends sampling and writes the samples already taken. A failed wake and lock-timeout recovery start no sampler.

## Live check

A [sandbox room](../../contributing/sandbox-rooms.md) skips hibernation unless you change two things in it first. Both are gaps in the sandbox, not product bugs. The commands use `ROOT`, `BIN`, `MUX`, `SESSION`, and `rz` from [Run a command in the room](../../contributing/sandbox-rooms.md#run-a-command-in-the-room).

1. Link the user bus into the sandbox's runtime directory, since the sandbox's `XDG_RUNTIME_DIR` is `$ROOT/runtime` and `systemctl --user` cannot reach the user manager from there: `ln -s /run/user/$(id -u)/bus /run/user/$(id -u)/systemd "$ROOT/runtime/"`.
2. Start the room again so it publishes a fresh admission: `target/debug/xtask sandbox in "$ROOT" --cwd "$ROOT/home/room" -- "$BIN" "--$MUX" start "$ROOT/home/room" --no-attach`. Read `$ROOT/runtime/rimz/ws/$SESSION/live/hibernate/admission.json`: it must read `"available": true`. Admission also needs cgroup delegation and swap on the host, and `rz doctor` names the first missing piece.
3. Make the stub run under the provider's name. Provider classification reads the stub as `sh`, since it unwraps only interpreters such as node and bun, so it finds no provider pid. In `$ROOT/home/bin/claude`, replace the `#!/bin/sh` line with `#!/bin/bash` followed by `[ -n "$STUB_RENAMED" ] || STUB_RENAMED=1 exec -a claude bash "$0" "$@"`.
4. Restart the agent with `rz agents restart '@coder#probe'`, so its new launch places the provider in a scope under the fresh admission.

Set a short schedule in `$ROOT/home/.rimz/config.toml` (`[agents.hibernate]` with `after = "1m"` and `deep_after = "3m"`). Run the room card's Look on another tab, since a focused pane never freezes. The agent must rest with no message, wait, or run outstanding. Then read `cgroup.freeze` and `memory.stat` in the agent's scope, and `rz agents show '@coder#probe'` for the hibernation line. Wake the agent with `rz message '@coder#probe' <text>`, then check the `wake` and `wake_refault` records in `$ROOT/home/.rimz/ws/$SESSION/audit/hibernate.log.jsonl` and the `Hibernate:` line of `rz stats`.

An unload wake needs no stub patch: when launched with `--resume <id>`, `xtask/assets/sandbox-room/claude` feeds a Claude `SessionStart` (`source: "resume"`) through the room's `rimz` binary.
