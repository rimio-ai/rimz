# Shared language servers

A room can run one language server per checkout and configured server name, shared by agent queries and attached editors, in place of a private server per client. The feature is off until a server is configured, and it is enrichment: an agent without a server navigates with grep.

This page owns the process model in [`lsp/`](../../crates/rimz/src/lsp/mod.rs) and the CLI glue that drives it. The [CLI reference](../reference/cli/lsp.md) owns commands, flags, output, exit codes, and configuration fields.

| Path under `crates/rimz/src/` | Owns |
| --- | --- |
| `lsp/admission.rs` | Memory accounting, launch and query admission, eviction and victim stops, the required-server queue, lost-row revival |
| `lsp/broker.rs` | The `rimz lsp serve` main thread: server lifetimes, housekeeping, client capabilities, shared settings |
| `lsp/broker/socket.rs` | The newline-JSON socket: one thread per connection, the read-only query vocabulary, query waits, the attach upgrade |
| `lsp/broker/transport.rs` | Content-Length JSON-RPC over the server's stdio, request IDs, server-initiated requests |
| `lsp/broker/router.rs`, `lsp/broker/clients.rs` | Editor traffic: the single writer and the pure routing state machine |
| `lsp/broker/adaptation.rs` | Reply shapes adapted to each editor's capabilities |
| `lsp/broker/lifecycle.rs` | Lease grace, idle and recycle decisions, progress-driven readiness |
| `lsp/broker/watch.rs` | Saved-file watching |
| `lsp/broker/watchdog.rs` | Memory-pressure election and pressure-relief loop |
| `lsp/broker/probe.rs` | `rimz doctor` startup probes |
| `lsp/registry.rs` | Per-key runtime entries, the admission lock, sweeps, stop requests |
| `lsp/history.rs` | Learned peak memory per project, server, and settings |
| `lsp/usage.rs` | Room query counts |
| `lsp/memory.rs`, `lsp/installed.rs`, `lsp/retire.rs`, `lsp/reconcile.rs` | Process-tree memory, installed-build identity, outdated-broker retirement, config and trust reconciliation |
| `lsp/server.rs`, `lsp/protocol.rs` | The server process and its stderr tail, Content-Length framing and shared LSP types |
| `lsp/query.rs`, `lsp/query/client.rs` | Symbol resolution, query composition, compact output |
| `lsp/check.rs`, `lsp/check/` | Notes anchor checks, `--fix`, and `rimz lsp show` |
| `lsp/attach.rs` | The editor stdio bridge and the `rimz lsp shim` script |
| `cli/lsp.rs`, `launcher/lsp_admission.rs` | The `rimz lsp` verbs, and pre-pane admission at launch |

## Why RimZ owns this

A language server is expensive to hold, and a harness-native LSP tool starts one per agent session. One `rust-analyzer` over this repository holds several gigabytes once indexed (the default `memory-estimate` is `8G`). A three-seat team plus its subagents would hold three or more copies of the same index over one checkout, idle or not. RimZ denies the native tool where the provider allows it ([What agents see](#what-agents-see)) and serves one server per checkout instead.

RimZ resolves every launch's checkout before any pane opens ([fleet.md § One launch, end to end](./harness/fleet.md#one-launch-end-to-end)), so it can register the server before the agents exist. Wrapper process leases supply liveness without coupling the machine-level broker to a room's store or multiplexer.

## The rules that shape it

Enrichment is the default, never a precondition. A configuration error or a memory refusal for an optional or warm server, or a server that dies later, leaves agents on grep. `admission::admit_launch` reports each configuration or startup failure once per admitted checkout. Held project `lsp:<name>` items warn (naming `lsp:<name>` and `rimz trust grant lsp:<name>`) and stay inert, even when declared required, while granted project servers and same-named machine entries stay in effect (explicit `rimz lsp --server <name>` refuses a held item). A required server's configuration error refuses the launch. An invalid machine-wide `[lsp]` policy refuses only when a required server's root markers match the checkout, and otherwise warns once and skips every server. Each warning is visible to the human ([Visibility](#visibility)).

A server is registered at launch and started at launch or on demand. A warm launch, the default, starts eagerly when no required launch is queued and one memory check passes, never waiting, and otherwise creates a dormant broker as optional does. An optional launch creates a dormant broker with no server process. The first agent query or editor request to a dormant broker runs memory admission and starts the server. A required launch admits and starts eagerly. Launch reminders name dormant and running servers alike, so an agent's instructions do not change when a server stops or restarts.

There is one server per key, and agents only read. The key is the canonical checkout root plus the server name. Attached editors own buffers ([Editors](#editors)). Disk is the truth for every file no editor holds, and the broker keeps the server's view of saved files current ([Freshness](#freshness)).

Leases, not rooms, bound the broker's life. Agent wrappers and attached editors hold process leases, and the broker exits after the last one goes ([Leases and shutdown](#leases-and-shutdown)). Leases also outlive their broker: a broker that dies while a holder lives leaves its row behind, and the next query, status, launch, or attach there revives it ([Lost rows and revival](#lost-rows-and-revival)).

Memory is the only admission budget. There is no concurrency cap. A server starts only when its estimate fits under free memory with the reserve intact ([Admission](#admission)).

## Lifecycle

### States and stop reasons

`registry::State` is `starting`, `indexing`, `ready`, `dormant` (with an optional `registry::StopReason`), or terminal `stopped`. A dormant entry with no reason has not run since its broker started. Stop reasons serialize as human-readable strings in the registry, socket, and history records.

| Reason | Set by | Ends |
| --- | --- | --- |
| `idle` | Housekeeping: a ready server unused for `idle-timeout` | Server |
| `recycled` | Housekeeping: a ready server over its footprint ceiling ([Recycling](#recycling)) | Server |
| `memory pressure` | The watchdog ([Memory pressure](#memory-pressure)) | Server, alarm |
| `evicted` | Query-time admission making room (`admission::admit_query`) | Server |
| `crashed` | A server exit, a closed transport, or a lifetime or router error in the broker | Server, alarm |
| `stopped by hand` | `rimz lsp stop` (`crates/rimz/src/cli/lsp.rs::stop`) | Server |
| `team done` | `crates/rimz/src/harness/team_stage.rs::deliver_stage` when a board reaches Done, through `registry::stop_checkout` | Server |
| `untrusted` | `crates/rimz/src/lsp/reconcile.rs::run` when a project's `lsp:<name>` item is revoked or changes | Server and broker (keeps row and leases) |
| `released` | Housekeeping: 60 seconds after the last lease went | Broker |
| `never leased` | Housekeeping: five minutes after broker start with no lease ever taken | Broker |
| `checkout removed` | Housekeeping's root check, or `crates/rimz/src/worktree.rs::remove_checkout` through `registry::stop_checkout` | Broker |

A reason that ends the server leaves the broker dormant, and the next agent query or editor request can restart it. `untrusted` is non-terminal (`StopReason::is_terminal` is false) yet forces the broker to exit immediately while keeping its row and leases on disk so revival can restore a machine namesake or bring the project entry back once `lsp:<name>` is re-granted ([Config and trust reconciliation](#config-and-trust-reconciliation)). The last three are terminal (`StopReason::is_terminal`): the broker deletes its directory and exits. `State::is_alarm` marks crashed and memory-pressure dormancy. List shows alarm rows by default and sorts them after running rows, and a hand stop acknowledges them. Memory-pressure dormancy still renders in the neutral role, and only a crash renders as a failure.

### Which launches register a broker

`crates/rimz/src/launcher/lsp_admission.rs::admit` registers brokers for one checkout. Each launch path calls it after the worktree exists (step 5 of the launch) and before the exec wrappers compile (step 7), once per distinct checkout its panes open in. The CLI paths reach it through `crates/rimz/src/cli/launch_interaction.rs::admit_lsp`.

| Caller | Checkouts |
| --- | --- |
| `crates/rimz/src/launcher/mod.rs::settle_layout`, under `crates/rimz/src/launcher/execute.rs::execute` (`rimz agents`, `rimz teams`) | The launch's cwd, which is the prepared empty directory for an empty-dir launch |
| `crates/rimz/src/launcher/mod.rs::launch_resume_layout` (cohort resume, reached from `settle_layout`) | Each resumed empty-dir agent's recorded working directory, then the cohort's cwd |
| `crates/rimz/src/cli/agents_cmd/resume.rs::resume_selected` | The resumed tab's cwd |
| `crates/rimz/src/cli/agents_cmd/resume.rs::resume_lane` | Each distinct target cwd |
| `crates/rimz/src/launcher/supervised.rs::prepare`, under `prepare_supervised` (`-p` runs) and `prepare_run_layout` (run-bearing layouts) | The launch's cwd, after provider preflights, skipped for a subagent |
| `crates/rimz/src/cli/agents_cmd/restart.rs::restart_resolved` (`rimz agents restart`, and `rimz teams restart` per member) | The agent's recorded worktree, else the room's worktree root, before the provider is stopped |
| `crates/rimz/src/launcher/molt.rs::launch_replacement` (`rimz agents molt`, MCP `self_molt`) | The caller's recorded worktree, else the room's worktree root, before the swap is reserved |
| `crates/rimz/src/cli/agents_cmd/fork.rs::run_fork` | The source's recorded directory, before the launch is reserved |
| `crates/rimz/src/launcher/child_resume.rs::prepare_child_resume`, under `reopen_resolved` (`rimz agents resume @child`) and `resume_resolved` (a parent's message to an ended child) | The child's recorded worktree, else the room's worktree root |
| `crates/rimz/src/cli/room/mod.rs::preflight_recovery` (rebirth) | `RebirthPlan::checkout_roots`, warning and continuing on any admission error |

A new subagent never admits. It joins whatever broker its checkout already has, dormant or running, which by default is its parent's ([subagents.md § The child works where its parent works](./harness/subagents.md#the-child-works-where-its-parent-works)). A child sent with `--cwd` into a checkout with no broker gets exit 3 from its queries until a launch there, or a reopen or message-resume of that child, admits the checkout.

An undecided-cwd fallback child starts in an empty directory, so it has no shared language server for the target added directory. Adding file access does not acquire that checkout's broker.

Admission for a live key joins it without starting another server. The wrapper takes its lease separately, after launch-plan application ([Leases and shutdown](#leases-and-shutdown)). Admission reuses the launcher's lenient machine config and skips effective config loading when neither machine nor project declares servers. Recovery is the one caller that never fails on admission: a config, registry, or memory-sampling error only warns there. Every other path keeps its strict effective-config checks.

### Admission

Admission reads free memory and the machine-wide registry under one lock, `admission.lock` in the runtime directory ([State](#state)), so admission decisions are serialized across rooms. An optional launch skips memory admission, and its broker's main thread runs it before every start; `crates/rimz/src/lsp/broker.rs::prepare_start` holds `admission.lock` across both `crates/rimz/src/lsp/admission.rs::admit_query` and the publication of `Starting`, so `admit_query` assumes the lock is already held. A required launch, and a warm launch whose memory check passes, admits its first lifetime before it spawns the eager broker. Within one launch, required servers are admitted before the rest, in name order within each group.

```text
available  = MemAvailable, capped by the cgroup's memory.max headroom when RimZ runs under one
swap       = SwapFree, capped by the cgroup's memory.swap.max headroom (0 when a swap limit cannot be read)
reserve    = max(reserve-percent × MemTotal / 100, reserve-min)
admit when estimate + reserve ≤ available + swap (checked addition, overflow refuses)
```

Query and required admission give running servers no allowance for future growth. Warm admission (`crates/rimz/src/lsp/admission.rs::pending_growth`) adds, for each other starting or indexing server with a live broker, its estimate minus the tree RSS already sampled into `shortfall.holders`, saturating at zero, since MemAvailable already excludes what it has made resident. Several indexing servers can each pass admission and later cross the reserve together, and the watchdog then stops some of them. `estimate` is read again for each lifetime: the learned peak for this project, server, and settings, or the configured `memory-estimate` without one ([Learned cost](#learned-cost)). The free figure that waits, timeouts, and refusals print is available plus swap minus the reserve, saturating at zero. Holders list running servers and their tree RSS.

A refusal depends on the server's `policy`:

| Policy | Refused admission |
| --- | --- |
| `optional` | The launch does not check memory. A query-time refusal leaves the broker dormant, returns exit 4 with the memory figures, and records the shortfall. A later query tries again. |
| `warm` (default) | The launch checks memory once and never waits, retries, queues, or evicts. The server starts eagerly when its estimate plus the warm growth allowance fits and no required-queue ticket is live. Otherwise the broker stays dormant, a `warm_deferred` record says why, and the first query admits it as for `optional`. A configuration error warns and skips the server. |
| `required` | The launch waits in first-come order among required waiters, before panes open. A start that fits still queues while any other live ticket is in `queue/`, and admits only at the head of the queue. Admission polls every five seconds, and the launcher's terminal prints the wait when the queue position changes. No sidebar row exists before launch. At `wait-timeout` the launch fails with the fix, naming the memory needed, the memory free, and the holders. Optional and warm launches do not queue behind required ones. |

`required` gates only a launch that finds no live broker for its checkout and server. Joining a live broker, dormant or not, skips eager admission. While its broker lives, every policy restarts a stopped server lazily, and a query-time refusal returns exit 4. RimZ never stops agents to honour required policy. Editor attachment exits 3 on a queue timeout or any `Admitted::startup_refused` message.

`admission::admit_query` can evict other servers to make room. A candidate must be ready, have a live broker, have been ready for at least five minutes, and have had no request in the last 120 seconds, measured from the later of readiness and last request. Starting servers and the requesting broker are protected. Candidates follow `registry::kill_order`, and each is judged again against a fresh registry read just before its stop. Admission stops one at a time with reason `evicted`, waits up to three seconds for token-guarded server death without a kill fallback, then samples again and stops evicting once the request fits. Warm and required launch admission do not evict.

### Readiness

Launch admission waits up to five seconds, under the admission lock, for the broker to publish its entry. It does not wait for the index. If the entry does not appear, an optional or warm server records a refusal and the launch proceeds, and a required server fails the launch with the server name and a command or configuration fix.

The readiness clock starts once `initialize` has answered and `initialized` plus the router's editor-buffer replay have been flushed to child stdin ([Ownership and replay](#ownership-and-replay)). Until then the entry stays `starting`. After it, an open progress token means `indexing`. The server is `ready` when every token has closed, at least one has ended, and two seconds have passed since the last progress event. Without any progress the fallback is ten seconds after the clock starts. A server whose progress never sends an `end` (only `report` frames) stays `indexing`. The settle window keeps a short initial token from claiming readiness before indexing begins. Later progress can return the server to `indexing`. Each lifetime resets readiness and the start and ready timestamps (`crates/rimz/src/lsp/broker.rs::prepare_start`).

A query request waits at most 110 seconds for startup and readiness. The client's socket timeout is 115 seconds. These are per-request bounds, not a whole-call deadline, since a name target can issue several requests in sequence. At the readiness deadline the broker returns `{"indexing":{"elapsed_ms":N}}`, measuring the current not-ready stretch from the lifetime's start or its last drop out of Ready, never an empty result from an unfinished index. The client-side 600-second ceiling beside `crates/rimz/src/lsp/query.rs::QueryErr` tells agents to `rerun to keep waiting` below the ceiling and to `use grep for this question and retry on the next` at or above it. A dormant broker whose next start has not begun still measures from the previous stretch, or from its own start if it has never run a server.

Once ready, the broker waits at most 60 seconds for an answer (`crates/rimz/src/lsp/broker/socket.rs::query_with_answer_timeout`), sends a best-effort `$/cancelRequest` notification carrying the request's numeric id before dropping its local callback (`crates/rimz/src/lsp/broker/transport.rs::Transport::cancel_request`), and returns `{"unanswered":{"after_ms":60000}}`. The client's own 115-second socket timeout also becomes `Unanswered` in `crates/rimz/src/lsp/query/client.rs::request_with_wait`, covering a server that became ready late in the readiness window. Both paths exit 4, tell the agent to use grep for this question and retry on the next, and are remembered for the rest of the call. Other client I/O and protocol errors remain exit 1.

The first Ready transition in `crates/rimz/src/lsp/broker.rs::run` samples RSS plus swap as the lifetime's ready footprint. It does so under the model lock that stamps `ready_at_ms`, before waiting queries wake. A zero reading leaves the baseline unset and a later Ready transition tries again. `crates/rimz/src/lsp/broker.rs::prepare_start` clears the baseline for each new lifetime.

### Leases and shutdown

`crates/rimz/src/cli/agents_cmd/exec.rs::launch_and_supervise`, under `run_exec_inner`, registers a lease with every live broker at its checkout (`registry::register_lease`) after `launch_plan::apply`, and `settle_after_exit` releases them on resident-wrapper paths. A lease carries an optional launch id, the wrapper pid, and its process start token. The broker refuses a lease whose process is not live, and a second lease with the same launch id and pid replaces the first. A session recovered without a launch id still takes a lease, and the wire accepts absent and null ids. A direct `exec` keeps the wrapper pid. An attached editor holds a lease without a launch id, and a fork takes its own.

Housekeeping (`crates/rimz/src/lsp/broker.rs::housekeeping`) runs every five seconds, dormant or running. It reaps leases whose owner is dead, rejecting pid reuse through the start token, and it never reads store or pane state. It then decides at most one stop, in this order: the checkout root is gone (the backstop for worktree removal, which calls `registry::stop_checkout` best-effort), the lease grace expired, a Ready server is idle, a Ready server is due to recycle. It publishes the entry and finally runs the pressure check ([The watchdog](#the-watchdog)). When the last lease goes, a 60-second grace starts, covering the gap of an agent restart, and a new lease cancels it. A broker that never had a lease exits five minutes after it started.

The idle stop (`crates/rimz/src/lsp/broker/lifecycle.rs::idle_expired`) fires when no agent query is in flight and `idle-timeout` has passed since the later of `ready_at_ms` and `last_request_at_ms`. It does not wait for editor requests the router is forwarding or for outstanding transport requests, as a recycle does.

A query starts a dormant server whether or not the broker holds a lease at that moment, so a query during the release grace or the never-leased window can start one. Required-queue tickets also carry an owner pid and start token: callers keep one `crates/rimz/src/lsp/admission.rs::WaitQueue` across five-second polls so its queue position, wait timer, and refusal deduplication persist, abandoned tickets are removed, dropping `WaitQueue` removes its own ticket, and `crates/rimz/src/lsp/admission.rs::queue_paths_at_ms` expires by age (`FOREIGN_QUEUE_MAX_AGE_MS`) a ticket whose owner in another PID namespace it cannot prove dead.

A hand stop on an alarm entry (`crates/rimz/src/lsp/broker.rs::Model::stop`) only relabels it `stopped by hand`, the user's acknowledgment of the recorded reason. The server is already down, so `since_ms` and the stop epoch stay put and no waiting query fails. The relabel needs the transport empty, and `crates/rimz/src/lsp/broker.rs::serve_inner` empties it under the same lock in which it reads the reason for the history record and the crash diagnostic. A hand stop on an alarm entry whose transport is still set is a no-op, so the record keeps the real cause. A hand stop leaves any other dormant reason as it is. After each successful stop request, `crates/rimz/src/cli/lsp.rs::stop` reads the broker's `status` and fails an entry still in an alarm, with a retry hint.

A terminal stop ends the broker. It publishes `Stopped`, closes editor connections, drains owed replies (giving up after five seconds with a warning), removes its directory, and exits. The drain begins with an admission cutoff: connections enrolled before it finish their replies, with incomplete requests answered as protocol errors, and later connections close unread. A client holding a pre-stop registry entry can therefore report `crashed` instead of `stopped` if its liveness probe arrives during the drain.

`rimz reset --hard` of a scoped-isolation room also ends a broker that one of the room's scoped agents spawned, whatever leases or editors it still has. Such a broker runs inside that agent's view, and the reset ends every process there ([sandbox.md § Temp units](./sandbox.md#temp-units)).

### Lost rows and revival

A row whose broker is dead while any lease holder lives is a lost row. `registry::sweep` leaves its files on disk but does not return it, so `rimz lsp list` does not show it, and `status` shows it only after reviving it. A row with neither a live broker nor a live holder is removed. Holder liveness uses pid plus start token, so pid reuse cannot keep a row.

A query in that checkout from outside a private PID namespace revives it: `crates/rimz/src/lsp/invoke.rs::QueryContext::open` calls `admission::revive`, which spawns a dormant broker for each lost row whose server is still configured with valid settings and whose root markers still match. The new broker adopts the row's leases, and the query then starts it through memory admission like any dormant query. `crates/rimz/src/cli/lsp.rs::status` takes the same step through `crates/rimz/src/lsp/invoke.rs::QueryContext::revive_lost` before it reads the registry, so it reports the revived broker dormant and starts no server. A configuration it cannot read skips that step, as status's other configuration reads do, and status reports the registry as it stands. A registry read that fails there, or a broker process that cannot be spawned, fails status with its cause. Neither spawns a broker for a checkout without a lost row.

A replacement broker takes over in the same way however it was spawned. Before binding, it reads its own key's entry. If the previous broker's pid and start token are dead, it removes the stale socket, adopts the whole lease list, and records `revived`. Housekeeping then reaps adopted owners that have died, with the normal release grace after. Launch and attach admission share this takeover, so neither needs lost-row logic of its own: a restart, molt, fork, or child resume in a lost row's checkout admits it through [the launch callers](#which-launches-register-a-broker), before the replacement's wrapper starts.

### Recycling

The footprint ceiling is `max(recycle-factor × ready footprint, recycle-min)`, in KiB, with saturating arithmetic. `recycle-factor = 0` disables recycling, and `1` is accepted. Housekeeping reuses its one RSS, swap, and peak reading and, for a Ready server only, applies `crates/rimz/src/lsp/broker/lifecycle.rs::recycle_due`. The server recycles when its footprint is strictly above the ceiling, a baseline is present, no agent query is in flight, no editor request is being forwarded, and the transport has no outstanding request. A lifetime with no baseline never recycles.

The request-state reads follow the sample and precede `Model::stop` and `notify_all`, all under the model lock. `crates/rimz/src/lsp/broker/transport.rs::Transport::has_outstanding` reads the pending map that agent and editor requests share. Under the same model lock, the router reserves an editor forward before it releases the lock to write. The reservation lasts until the request is in the pending map, so a recycle cannot land between accepting and forwarding a request. Editor frames that arrive after a recycle wait for the router's lifetime-end event, then enter the inactive client state machine and never reach the old transport.

The broker parses its idle and recycle policy once, at startup. A recycle is neutral: the server stays dormant until a query or editor request restarts it through admission, with a fresh baseline and the usual re-index wait. Attached editors receive the serverStatus warning naming `recycled`, with no cancelled requests and no popup. There is no recycle backoff. Each lifetime has its own baseline, and repeated growth shows in history, diagnostics, and the restart count in `status`.

### Build retirement

`rimz reload` retires brokers whose build differs from the installed one, without interrupting a running server. It reads live registry rows and compares each broker's `/proc/<pid>/exe` build id with the first `rimz` on the reload process's `PATH`, through the installed-build resolver the watchdog also uses ([The watchdog](#the-watchdog)). Current brokers get no operation and no diagnostic, and unreadable broker images are skipped. With live rows but no readable installed build, no broker is checked. Retirement runs once, before room enumeration, even with no live room.

The nonce-checked `{"op":"retire"}` socket operation marks the broker in memory. It replies `{"ok":true,"exiting":true}` when the broker is dormant with no start requested and no editor attached, and `{"ok":true,"exiting":false}` otherwise, each with the nonce. A marked broker exits once it is dormant with no start requested and no editor attached. A query that sets `start_requested` first wins that lifetime, and a dormant broker whose last editor detaches wakes the main thread immediately when `Action::Publish` clears `attached`. Repeated marks are idempotent, and a broker already closing answers `{"ok":true,"exiting":true}`.

A retiring broker closes the router, drains owed replies, and removes its socket, but it keeps its key directory. Its last Dormant entry and leases stay as a lost row, which a query, status, launch, or attach revives while a holder lives ([Lost rows and revival](#lost-rows-and-revival)). Graceful retirement records `broker_exited` with `reason: "retired"` without modifying the row's `StopReason`; forced retirement carries a non-terminal `StopReason` (such as `"untrusted"`), publishes that dormant reason, and records it in `broker_exited`.

A broker that rejects `retire`, answers anything else, or cannot be reached falls back to a guarded kill. Reload takes `registry::lock()` and reads the row again. If the broker has exited or its row is gone, the outcome is `gone`, without a warning. Otherwise it signals only the same live broker (nonce, pid, and start token), Dormant with no server pid, no editor attached, and no child processes. Every dormant start takes that lock, and the child check excludes a server still shutting down after Dormant was published. The token is checked again immediately before SIGKILL to the broker pid, followed by a wait of up to three seconds for death. A broker still alive after it is `kept`. A dead one has its socket file removed and counts as `killed`. A query already at such a broker's socket can fail once, and the next query revives the kept row. A broker that is not safe to kill keeps running, with its own build's rules, until a later reload finds it safe.

Reload appends one `retired` diagnostic per outdated live broker, carrying `broker_pid`, `build` (the broker's), `installed`, and `outcome`: `exiting`, `marked`, `killed`, `kept`, or `gone`. A `gone` outcome counts toward none of the retired, marked, or kept totals in the [reload report](../reference/cli/maintenance.md#reload-running-sidebars).

### Config and trust reconciliation

`crates/rimz/src/lsp/reconcile.rs::run` reconciles live brokers against current effective configuration and per-item trust without ever taking `registry::lock()`. For each matching live row it compares only server-name presence and `settings_hash` (`crates/rimz/src/lsp/history.rs::settings_hash`: command argv, canonical `init-options`, and `editor-check-on-save` when enabled; edits to `extensions`, `kind`, or `root-markers` do not trigger reconciliation). A row absent from effective servers or with a differing `settings_hash` is stale, and is trust-affected when its server name is also in `held_lsp_servers` (held `lsp:<name>` items). A row whose `settings_hash` matches the effective entry stays running even if the project also declares a held namesake, because it is running the machine server.

Reconciliation runs at three checkout sites and one project site, with each `Scope` choosing both which rows match and which dispositions it acts on in a single pass over the registry:

- Launch admission: `crates/rimz/src/launcher/lsp_admission.rs::admit` (once before its empty-config early returns and required-wait poll loop), scoped to `Scope::Checkout { checkout, project }` (acts on stale and untrusted rows at `checkout`, plus untrusted rows across every other checkout of `project`). `crates/rimz/src/lsp/admission.rs::admit_launch` does not reconcile, so required-wait polls do not repeat broker RPCs.
- Editor attach: `crates/rimz/src/lsp/attach.rs::Target::admit`, scoped to `Scope::Server` so `Target`'s narrowed single-server map judges only that server's row and leaves sibling servers alone.
- Query and status: `crates/rimz/src/lsp/invoke.rs::Checkout::reconcile_and_revive` (shared by `QueryContext::open` and `QueryContext::revive_lost`), scoped to `Scope::Checkout { checkout, project }`, running before `admission::revive`. `Checkout::resolve` reads effective config, trust, and `AdmissionRequest.project` from the launch repository root of the resolved checkout `root`, regardless of `--root` (which chooses only the query lookup path and usage room). `Checkout::reconcile_and_revive` drops trust-affected rows and dead unconfigured rows at the checkout from `QueryContext`'s entry list before selection and `validate_server`, so queries never route to a trust-affected or dead removed server while keeping live unconfigured rows selectable.
- Explicit revoke: `crates/rimz/src/cli/trust.rs::run` on `rimz trust revoke`, scoped to `Scope::Project { project, checkout }` (`Entry.project` equal to `launch_repo_root`, plus rows at the current checkout root for legacy `project: None` entries). `Scope::Project` acts on `Disposition::Untrusted` rows only, leaving stale machine-only servers running and absent from `stopped lsp:` and `stopped_lsp_servers`. Reconcile errors and unreachable-broker warnings collect into `warnings` (printing `trust: lsp: …` on stderr and under `warnings:` in human mode, and JSON `warnings` plus `warning:` on stderr under `--json`) without failing the revoke, because the trust grant is already deleted.

A stale, trusted row gets graceful `{"op":"retire"}` (2 s RPC timeout). When the broker answers `exiting: true`, reconcile waits up to 5 s for it to exit so the caller's admission or revival step spawns a replacement from current config with preserved leases (or leaves a removed server retired without reviving). When the broker answers `exiting: false` (running or editor-attached), reconcile records `marked` and returns so the broker swaps at its next dormancy. A caller in a private PID namespace (detected from `ProcessLiveness::ForeignNamespace` or `workspace::record::project_root_is_foreign_pid_ns`) skips graceful retirement of `Disposition::Stale` rows because `admission::revive` cannot spawn a host replacement there, leaving a dormant broker serving until a host caller replaces it; trust-affected rows still receive the forced stop. One `broker_is_gone` predicate (dead, or foreign namespace with the socket unlinked or `entry.json`'s nonce replaced) serves `reconcile::run`'s skip, `reconcile_entry`'s RPC error arm, and `wait_for_exit`, so sandboxed queries do not retry a force-stopped row.

A trust-affected row gets forced stop `{"op":"retire","reason":"untrusted"}` (2 s RPC timeout, 5 s exit wait). If a broker (such as an older build that ignores `reason`) replies `ok: true` without `exiting: true`, reconcile skips the exit wait, warns that the broker ignored the forced stop and `rimz lsp stop` ends it, and records outcome `failed`. Otherwise, unless the broker is already stopped or force-retired, `Model::force_retire` sets `request_phase = Closing`, bumps `stop_epoch`, transitions the row to `Dormant { reason: Some(StopReason::Untrusted) }`, and clears `server_pid` and `start_requested`, and `crates/rimz/src/lsp/broker/socket.rs::respond` publishes the row at once. The supervisor stops the server process without restarting (`prepare_start`, `attach`, `Action::RequestStart`, and racing queries all reject once `forced_retire` is set), the router drops held frames without replaying and sends `rimz/stopped` with `reason: "untrusted"` to every attached editor (omitting the restart hint from `experimental/serverStatus`), `attached` is cleared and republished, and the broker unlinks its socket while keeping `entry.json` and `leases`. The next `revive` immediately restores a machine namesake with kept leases, and brings the project server back once `lsp:<name>` is re-granted. Every reconcile attempt appends a `reconciled` diagnostic record.

## Memory pressure

### The watchdog

Every live broker samples free memory (available RAM plus free swap, each capped by cgroup headroom) on its housekeeping pass (`crates/rimz/src/lsp/broker/watchdog.rs::check`). Below the admission reserve, a broker with stop authority (below) tries `admission.lock` without waiting. The one that gets it picks victims and samples again before each stop, until free memory reaches the reserve. A broker that finds the lock held skips the pass.

A stop goes to the victim's broker over the socket with reason `memory pressure`, and the request and the wait for the server to die share one two-second budget. A server that survives the stop request gets a token-guarded SIGKILL on its process group, and the watchdog waits for its death until three seconds after the stop began. When the elected broker picks itself, it skips the wait and kills its own server group at once, since its main thread is the one running the watchdog. Each server starts as a process-group leader, so the kill also ends its cargo and proc-macro children. Servers get `oom_score_adj = 800`, so the kernel picks them before agents if it acts first.

Only a broker whose build id matches the first `rimz` on its inherited `PATH` may take the pressure-relief lock and stop servers. A staged copy of that build qualifies, and a branch build does not. A broker resolves the installed identity only under pressure or an admission shortfall, and caches it while the resolved path's stat identity is unchanged. An absent `rimz` on `PATH`, an unreadable installed image, or an unreadable own build id grants no stop authority. Query-time eviction uses the same gate: an ineligible broker still admits a start that fits, but refuses a short start without taking victims.

The broker keeps the machine policy captured at spawn until it is replaced. Idle and recycle stops only make its server dormant, so they do not refresh it.

### Who is killed first

`registry::kill_order` is least-recently-used order: last request, falling back to start time, then start time, checkout root, and server name. The watchdog considers starting, indexing, and ready servers, never dormant ones, and ignores the age and idle floors that eviction applies. Both paths share `crates/rimz/src/lsp/admission.rs::stop_victim`, and neither publishes the victim's entry or writes its history. The owning broker records the lifetime's end and becomes dormant.

### The agent's view of a kill

Agents get no message. The next query against a dormant key requests a restart, answers normally if the server is ready within the wait, and exits 4 if it is still indexing, a ready server did not answer in time, or memory admission refuses. Memory pressure that interrupts an in-flight query also exits 4, and any other stop that interrupts one exits 3. The next call can try again without relaunching the agent.

## Learned cost

`peak_rss_kb` keeps its wire name but measures peak footprint. It is the running maximum of sampled tree RSS plus swap, floored by the summed kernel `VmHWM` over the process tree (`crates/rimz/src/proc/mod.rs::tree_memory_kb`, read through `crates/rimz/src/lsp/memory.rs::tree`). The same status walk sums `VmSwap`, without adding status reads to `proc::tree_totals`. Broker housekeeping refreshes the peak, and the watchdog samples the victim's peak for its diagnostic without publishing the entry. `VmHWM` catches resident spikes shorter than the five-second sampling interval. Summed high-water marks can overcount processes that peaked at different times and omit children that have exited, and the sampled footprint keeps what was observed. Off Linux only sampled RSS is available and swap reads zero.

The same meaning holds in history, list JSON, and the `killed`, `evicted`, `swept`, and `crashed` diagnostics. `victim_rss_kb` stays resident-only. Records written by builds before the footprint measure carry resident-only peaks until newer lifetimes replace them in the window.

The owning broker appends one `crates/rimz/src/lsp/history.rs::Record` per server lifetime to `lsp-history.jsonl` under the RimZ home. A record carries the project, checkout, server, lifetime peak footprint, spawn-to-first-ready time (`ready_ms`), settings hash, stop reason, and `dormant_ms` (the preceding stop-to-start gap, absent for a first start). The entry's own peak stays monotonic across lifetimes, while each history record carries that lifetime's peak.

Admission takes the maximum of the last five records for the same project, server, and settings hash that reached Ready at least once (`ready_ms` present and non-null). Without such a lifetime it falls back to `memory-estimate`. A partial lifetime stays recorded but takes no slot in the window, and a later return to Indexing does not disqualify a lifetime that reached Ready. Records without a project are skipped. The watchdog remains the backstop for an estimate that is too low.

The project is the workspace's `launch_repo_root()`, so every checkout of one project shares learned costs while the registry key stays checkout and server. The settings hash (`crates/rimz/src/lsp/history.rs::settings_hash`) covers the command argv, the canonical initialization options, and `editor-check-on-save` when it is on, excluding `extensions`, `kind`, and `root-markers` ([Configuration](#configuration), [Config and trust reconciliation](#config-and-trust-reconciliation)).

## The broker

A language server speaks to exactly one client over stdio, so each server gets one broker: a hidden `rimz lsp serve` process that owns the server's stdio, listens on a per-key Unix socket, and speaks the `rimz lsp` query protocol to callers. It is a per-key process bounded by leases, not a room-wide service ([fleet.md](./harness/fleet.md#the-rules-that-shape-it)).

### Threads and locks

`crates/rimz/src/lsp/broker.rs::serve_inner` loops over server lifetimes and stays dormant between them. Each lifetime creates a new child, transport (with separate stdout reader and stdin writer threads), and saved-file watcher. The main thread owns admission and server lifetimes; it never holds the model mutex while it waits on the machine lock or a socket, and non-crash server drops run after the lock releases (`crates/rimz/src/lsp/broker.rs::lifetime` still calls `crates/rimz/src/lsp/server.rs::Server::crash` under the model lock on a crashed lifetime). The acceptor blocks in `accept`. Each socket connection has its own thread, which handles control operations, signals starts and stops, enqueues agent queries onto the transport's writer queue and waits for replies, or pumps frames for an attached editor, and never spawns or kills a process or blocks on child stdin. Each reply is one write of a complete line, and terminal shutdown waits for those threads' owed replies before it takes the registry lock.

Both supervisor loops wait on the model condvar until a model change, a watch event, a server exit, the readiness settle deadline, or the next housekeeping pass. The `on_close` callback in `crates/rimz/src/lsp/broker.rs::initialize_and_run` takes the model mutex before calling `changed.notify_all()` so a closure that lands between `crates/rimz/src/lsp/broker.rs::run`'s `transport.is_closed()` check under the model lock and its `wait_timeout` cannot lose its wakeup. Only the startup handshake and the editor replay poll, every 50 ms. Only the owning broker publishes its entry. The broker answers `hello` before `serve_inner` publishes its first entry, and initial publication deliberately does not take `admission.lock`, since launch admission holds that lock while it waits for the publication.

### The socket protocol

The socket is mode 0600 and speaks newline JSON, one request line of at most 1 MiB per connection, with 5 s read and write timeouts. It accepts `hello`, `lease`, `release`, `query`, `stop`, `status`, `attach`, and `retire` ([Build retirement](#build-retirement)). Every response carries the broker's nonce, which stays the same across server lifetimes.

A query carries `method`, `params`, and `wait_ms`, and returns the raw LSP `result`, elapsed `indexing`, `refused` with a `Shortfall`, `unanswered`, or `error`. A query to a dormant broker signals a start request and waits for readiness, a new stop (terminal or not), a new refusal, or its deadline ([Readiness](#readiness)). An RAII in-flight counter covers the whole query, that wait included, and keeps the server from an idle stop. Agent queries and editor requests both stamp recent use, and agent query stamps feed the LAST column, idle stop, and admission. Only editor requests increment `request_count` (editor LSP requests since the broker started), and they do not hold the in-flight counter. The CLI owns query verb semantics, and the broker forwards a method and its parameters. `crates/rimz/src/lsp/broker/socket.rs::QueryRequest` admits nine read-only methods (definition, references, hover, implementation, documentSymbol, workspace/symbol, prepareCallHierarchy, and the incoming and outgoing call lists), and a request naming any other method fails to parse.

### The server process

`crates/rimz/src/lsp/server.rs::spawn` owns the configured argv, the checkout as cwd, the process group, and piped stdio. Stderr is drained for the whole lifetime into a bounded tail: the last 8 KiB, cut at a line boundary and decoded as lossy UTF-8. On a crash, `crates/rimz/src/lsp/server.rs::Server::crash` allows 100 ms for a spontaneous exit before killing the group and reaping the child. It keeps the polled status, otherwise the reaped status except SIGKILL, which may be its own kill. Without either status, a broker-side failure has no exit code or signal. After the reap it drains the non-blocking stderr pipe under the tail lock, for at most eight 8 KiB reads, and snapshots the tail under the same lock. The background reader also takes that lock for every read, preserving byte order even if it has not run. No EOF wait remains, so an escaped descendant holding stderr open cannot stall the crash read.

`registry::Entry.last_crash` keeps `at_ms`, `exit_code`, `signal`, `stderr_tail`, and `error` while the broker is dormant. `broker::prepare_start` clears it on the next Starting transition, and only a lifetime that ends `crashed` writes it. The `crashed` diagnostic carries the same cause beside its `reason` and `peak_rss_kb`, so the cause survives removal of the runtime entry. Crashed query errors point to `rimz lsp status`.

`crates/rimz/src/lsp/broker/transport.rs::Transport` handles Content-Length framing, and request IDs match concurrent replies. One dedicated writer thread drains a bounded FIFO queue (`crates/rimz/src/lsp/broker/transport.rs::WRITER_QUEUE_CAPACITY`, sized to absorb an 8-editor restart replay of up to 8 x 256 queued requests plus `didOpen` replays, saved-file watch batches, concurrent agent queries, and server-request replies without closing the transport) into child stdin, so supervisor notifications, agent queries, editor traffic, and reader replies to server requests never block on child stdin and reach the wire in queued order. A full queue fails the send, and it or a writer I/O error closes the transport so every later send fails fast (`notify` included), fails pending callbacks, and wakes the supervisor's crash path without waiting for stdout EOF so the child is killed and reaped. Dropping `Transport` closes the outbound queue and fails pending callbacks without invoking `on_close`, because `crates/rimz/src/lsp/broker.rs::serve_inner` clears `model.transport` while holding the model lock that `on_close` acquires. Graceful shutdown in `crates/rimz/src/lsp/broker/transport.rs::Transport::shutdown` (1 s cap from `crates/rimz/src/lsp/broker.rs::run`, 100 ms cap from `crates/rimz/src/lsp/broker/probe.rs::probe`) uses a bounded flush barrier after `exit` and never joins a potentially blocked writer before killing the child; `RouterEvent::Started` queues the same non-blocking flush barrier for the editor-replay acknowledgement. The writer thread holds only a weak reference to transport state and exits once the transport closes, or, if blocked on child stdin, once the child dies. The transport reader answers configuration, workspace-folder, progress-creation, and capability-registration requests itself, and acknowledges both capability registration and unregistration with `null` ([Settings, capabilities, and bounds](#settings-capabilities-and-bounds)).

### Spawning and its traps

`admission.rs` spawns the broker through `child_process::spawn_detached_rimz`, and the broker calls `setsid`. Three traps follow:

- A scoped launcher. An agent may run `rimz teams` from inside its bubblewrap view, and a broker spawned there inherits that mount namespace, where `/tmp` is the agent's temp unit. The sandbox rebinds the runtime home, the RimZ home, and every checkout at their host paths ([sandbox.md § Reachable host paths](./sandbox.md#reachable-host-paths)), so the broker names only such paths. Its socket and registry live under `disk::paths::lsp_runtime_dir` (`<runtime>/rimz/lsp`, where the runtime is `$XDG_RUNTIME_DIR`, else `/tmp/rimz-<uid>`), never under the launcher's temp unit.
- A host launcher's temp unit. The detached spawn gives the broker the user's `TMPDIR` back and drops the listed provider temp-root keys ([sandbox.md § Environment pins](./sandbox.md#environment-pins)). A shared broker and its servers therefore never hold the first launcher's temp unit, which GC removes after that agent's sessions end. A sandboxed launcher's broker keeps `/tmp`, since no saved variable reaches the view. A broker keeps its inherited environment for its whole life: `rimz lsp stop` makes only its server dormant.
- The server's own build. The `rust-analyzer` template in the [reference](../reference/cli/lsp.md#configuration) sets `checkOnSave = false`. The read-only query surface exposes no diagnostics, and a check would contend for the checkout's `target/` lock with the agents' own builds. The broker does not inject this option into a custom definition.

Claude, Codex, and Antigravity queries use the [routine-command rules](../reference/agent-support.md#permission-modes) to reach the broker outside provider command sandboxes (on Antigravity, once agy retries a sandboxed failure with sandbox bypass, the rule clears that call with no prompt). A wrapped command can miss those rules. Codex's restricted sandbox denies `connect()` even for Unix sockets, independently of write access to the runtime registry, so a write grant alone cannot make a query work there.

`crates/rimz/src/lsp/registry.rs::lock` probes only after a lock-path failure, and `crates/rimz/src/lsp/query/client.rs::select` probes only when an entry is not live, before reporting `Crashed`. Their shared `crates/rimz/src/lsp/registry.rs::socket_denied` attempts a Unix-stream connection beneath `/dev/null`, which cannot reach a listener. `UnixStream::connect` surfaces errors from both socket creation and connection. Only raw EPERM identifies the restriction. A denial returns `CommandSandbox` on `crates/rimz/src/lsp/mod.rs::LspErr` (through `QueryErr::Failed` on query paths), exit 1, naming the sandbox, the bare rerun that sends a command with a routine-command rule (`rimz lsp` queries, `rimz agents` and `rimz teams` launches) outside it, and approval for `rimz lsp stop` and `attach` or when routine rules are off, instead of a crashed server or grep fallback. Other probe outcomes preserve the original error. Successful locks and live selections never probe. `select` also keeps absent and stopped entries unchanged. Bare-line `show path:N` keeps its disk fallback.

### Registry compatibility

Every `rimz` binary on the host reads the registry, older builds in other worktrees included, so its schema changes only additively. `registry::Entry` does not deny unknown fields, so an older binary ignores a new field. An enum variant it does not know, such as a new `StopReason`, fails that row's parse. `registry::read_entries_at` skips any row it cannot read (a parse, key, or read error) and records `unreadable_entry`, so the row is invisible to that binary and never swept by it, and every other row still reads. Missing `attached` defaults to an empty list, missing `restarts` to 0, any missing `Option` field (`kind`, `editor_check_on_save`, `last_crash`, `project`, `server_pid`, `server_start_token`, `ready_at_ms`, and `last_request_at_ms`) to absent, and a missing `dirty` on an open-document marker to false.

The broker's read of its own key and admission's startup wait stay strict, so an older broker fails before it binds instead of unlinking a newer broker's live socket.

### Checking a broker change live

Query a broker that runs the worktree's build. `rimz lsp stop` leaves the old broker process serving, and a scratch `RIMZ_HOME` alone still reaches the room's socket, because the socket and registry resolve from `XDG_RUNTIME_DIR` (`disk::paths::runtime_home`), not from the RimZ home.

1. Copy `~/.rimz/config.toml` into a scratch `RIMZ_HOME`, so the server definitions carry over.
2. Point `XDG_RUNTIME_DIR` at a scratch directory with mode 700.
3. Make a FIFO: `mkfifo "$XDG_RUNTIME_DIR/attach.in"`.
4. From the checkout, run `target/debug/rimz lsp attach --server <NAME> < "$XDG_RUNTIME_DIR/attach.in" &`.
5. Hold the FIFO open with `exec 3> "$XDG_RUNTIME_DIR/attach.in"`, and write a framed LSP `initialize` request to descriptor 3.

`target/debug/rimz lsp` queries under the same two variables then reach that broker. To end the check, close the descriptor (`exec 3>&-`): `attach` exits on EOF and releases its lease, and the broker exits after the 60-second release grace.

A change confined to the query client (`crates/rimz/src/lsp/query/`) needs no fresh broker: `target/debug/rimz lsp` from the checkout queries the room's running broker. Run it under the bwrap binds that [Branch binaries against real state](../contributing/probes.md#branch-binaries-against-real-state) gives for a `rimz lsp` query, so the room's query usage log stays untouched. The integration suite answers from `crates/rimz/tests/fixtures/lsp-server-stub/`, so a change that rests on how rust-analyzer answers runs this way once before hand-off.

## Freshness

`crates/rimz/src/lsp/broker.rs::run` batches `notify` events into `workspace/didChangeWatchedFiles` through `crates/rimz/src/lsp/broker/watch.rs::changes`, coalescing them in a 50 ms window from the first undelivered event. Freshness depends on the server handling these notifications. Unsaved editor buffers reach the server only through the owning editor ([Editors](#editors)), and watch traffic never increments request counters.

The broker and the transcript watcher build their watcher through `crates/rimz/src/fs_watch.rs::recommended_watcher`, which asks notify for every default event kind except file opens, so reading a watched tree wakes no watcher.

Non-recursive watches cover individual directories. Excluded directories are dropped before registration: `.git`, `target`, `node_modules`, `.venv`, `venv`, `__pycache__`, `.tox`, `.nox`, `.mypy_cache`, `.pytest_cache`, and `.ruff_cache`, for every server kind. A package install into an excluded environment needs a stop and a lazy restart. On Linux, created or moved-in directories gain watches, and a scan in `crates/rimz/src/lsp/broker/watch.rs::register_created` also forwards files saved before the watch was registered.

Files with a configured extension pass, and so do file names in `root-markers`, such as a `Cargo.toml` edit. Each Python kind adds its configuration files:

| Kind | Extra watched names |
| --- | --- |
| ty | `ty.toml`, `pyproject.toml` |
| Pyright, basedpyright | `pyrightconfig.json`, `pyproject.toml` |
| Ruff | `pyproject.toml`, `ruff.toml`, `.ruff.toml` |

Create, change, delete, and rename events map to LSP event types. On Linux, removed directories and rename sources are forwarded as Deleted, so the server drops the old tree. Notifications are not suppressed for open files, and preferring an open buffer is the server's job. The broker acknowledges dynamic watcher registrations but does not install their globs.

A failed watch on a directory that still exists, and a notify error event, produce a `watch_error` diagnostic and leave the server running with degraded freshness. An error that ends a server lifetime goes into its `crashed` diagnostic, and one that ends the broker's run into `broker_exited`.

## Editors

`crates/rimz/src/lsp/broker/socket.rs::handle` upgrades a connection with a newline-JSON `attach` operation carrying `pid` and `start_token`. Success returns `ok`, `nonce`, and `client_id`, and from then on both directions use Content-Length framing. Once the `attach` reply is written, `handle` drops its `Requests` enrollment so the upgraded session's close belongs to the router's `Close` rather than the reply drain. One buffered reader spans the handshake and the frames, so pipelined bytes survive, and both socket timeouts are cleared after the reply. Attachment registers a process lease without a launch id. The router refuses an attach to a closing or stopped broker, with a stale process token, or past the client limit with `-32003`, before the upgrade.

EOF and read errors detach the editor. Dormancy keeps connections open. Terminal shutdown and forced retirement set a one-second socket write timeout before queuing `rimz/stopped` and joining each editor writer, then close both directions of every attached socket. Each socket's last frame is a `rimz/stopped` notification carrying the stop reason, which `crates/rimz/src/lsp/attach.rs::relay` consumes instead of forwarding, and reports as `stopped: <reason>` at EOF. The reason travels on the connection because, on a terminal stop, `crates/rimz/src/lsp/broker.rs::serve_inner` removes the registry directory, `entry.json` included, after closing connections and draining owed replies, so an attach that read the registry at EOF could find nothing. `serve_inner` still publishes `stopped` before it closes connections, and the `stop` operation in `crates/rimz/src/lsp/broker/socket.rs::respond` publishes under the lock that sets it, so registry readers see the stop before any waiter wakes. `crates/rimz/src/lsp/attach.rs::bridge` returns on the first outcome a pump thread reports without joining the other pump, which may still be blocked on editor I/O, relying on `rimz lsp attach` exiting on return. Its input pump holds the `exit_forwarded` lock across forwarding an editor's `exit` frame and recording the flag to serialize that write with the output pump's close decision, and exits silently on a broker-socket write error so the output pump's `rimz/stopped` reason wins at EOF.

`crates/rimz/src/lsp/broker/router.rs::Router` is the single writer of editor-originated server traffic. It drives the pure `crates/rimz/src/lsp/broker/clients.rs::Clients` state machine, and socket readers only enqueue events. The transport allocates server request IDs, and the router maps replies back to each client's original ID, keeping server error objects, `data` included, and cancellations to the server's ID. Lifetime generations discard stale replies and notifications. No model lock spans a socket or transport write, and the agent query path stays separate.

Each frame from an attached connection is checked under the model lock. Once the router holds a lifetime's transport, frames that arrive between an ordinary non-terminal stop and the router's lifetime-end event wait in arrival order, document notifications included. Frames from detached connections, and every frame after a forced retirement, are dropped. Comparing the model's transport with the router's keeps this boundary even when an agent query has already started the next lifetime. After the lifetime-end event, the held frames enter `Clients` while it is inactive, so document changes are cached before queued requests replay.

### Ownership and replay

`Clients::document` keeps holders in open order by normalized `query::DocumentKey`, each with its own URI spelling, text, version, language id, and dirty marker. A file URI normalizes by converting the parsed URL to a file path and back. A parsed URL without a file path keeps its parsed spelling, and an unparseable URI keeps its raw spelling. Equivalent percent encodings therefore share one document, without resolving symlinks or folding path case. Document notifications match this identity even when an editor changes its spelling after opening.

The first opener owns the server buffer. Other holders' changes stay cached, and their requests run against the owner's text, as agent queries do. The cached initialization reply advertises full-text synchronization (`change = 1`), keeps the server's will-save settings and its save setting (`true` when it declares none), and disables workspace-folder change notifications. A change must hold one full-text item without a range, and incremental changes are ignored.

`Clients::sync` reconciles ownership with the server's view:

- A new document identity gets one `didOpen`.
- An owner version change gets a whole-document `didChange`.
- The last holder leaving gets `didClose`.
- Closing or detaching the owner moves ownership to the next holder: `didClose` under the old spelling, then `didOpen` under the new holder's spelling with its cached text and version.
- Only the owner's `didSave` reaches the server, rewritten to the view's spelling.

The view keeps the owner's opening URI spelling for every server document notification. Other forwarded requests and notifications rewrite `uri`, `targetUri`, and `changes` map keys to the view's spelling, and replies rewrite those fields to the receiving editor's spelling. Unheld URIs stay as they are, and so do `relatedInformation` URIs in published diagnostics. A lifetime end clears the server view but not the held buffers. After the next server `initialized`, owned documents replay before queued editor requests.

Editors' `initialize`, `initialized`, `shutdown`, and `exit` never reach the server. `initialize` starts a dormant lifetime and answers from the cached server result, or waits for the first one. `shutdown` returns `null` and makes later requests from that editor fail with `-32600`, and it neither restarts a dormant server nor refreshes idle accounting. `exit` detaches only that editor. Requests to a dormant server queue and request a restart. Accepted editor requests refresh idle accounting but cannot pin the server through a hung request.

On a lifetime end or an admission refusal, every request already forwarded or queued in `Clients` fails with `-32802` (ServerCancelled). Frames the router holds after a non-terminal stop enter `Clients` only afterward, so they survive that end, for idle stops as well as recycles. Each client that receives at least one such failure gets exactly one `window/showMessage`, ready or not: a Warning for a stop, an Error for a refusal. An editor with nothing outstanding gets no popup, and a lifetime end still sends it the readiness-gated server-status broadcast. Every starting epoch ends once, including a stop before spawn or initialization, and failing its queued `initialize` does not retry a broken server.

### Readiness and diagnostics

An editor is ready only after its own `initialized`. Before that it receives responses to its own requests and the broker's failure message that goes with them, but no broadcasts or fan-out requests. `Clients` caches `experimental/serverStatus` and replays the latest value when the editor becomes ready. A lifetime end caches and broadcasts a warning status naming the stop reason, with a next-request restart hint unless the stop is terminal or `untrusted`.

After the status, a late-ready editor receives the open server-created progress tokens in creation order: a fresh `window/workDoneProgress/create` request, the begin frame if one arrived, and the latest report if one arrived. Ended tokens and tokens from a previous lifetime are not replayed, and editors already ready receive only live frames. `crates/rimz/src/lsp/broker/clients.rs::Clients::event` clears tracked progress on `LifetimeEnded` and keeps it on `LifetimeStarted`, because the server can create progress after `initialized` before `RouterEvent::Started` reaches the router. Editor-originated `workDoneToken` progress is broadcast but not tracked for replay. Progress feeds broker readiness independently of this cache.

`crates/rimz/src/lsp/broker/clients.rs::Clients::diagnostics` caches a publication by normalized document identity for an open server document, with the text and server-document incarnation it describes (a server view exists only for a held URI, so the owner's buffer supplies the snapshot text), and the frame keeps the publication's version. Incarnations advance on each server-side open, transfers and lifetime replay included. Every delivery to a holder uses that holder's opening URI spelling, clears and replay included, and a non-holder receives the server's spelling. Delivery to ready editors follows these rules:

- The owner receives the publication with its version unchanged. A non-empty publication whose version differs from the current server view reaches only the owner and is not cached.
- Another holder receives it only when its text equals the snapshot text, with the version rewritten to that holder's version. An editor not holding the URI receives it without a version.
- An empty list clears every ready editor, strips the version for non-owners, and removes the snapshot. A non-owner holder that diverges from text whose diagnostics it received gets one empty, unversioned clear. An owner's own edit gets no clear, because the server republishes for the new text and a clear before that would only flicker (`crates/rimz/src/lsp/broker/clients.rs::Clients::document`).
- A ready opener, or a holder becoming ready, receives a valid cached snapshot under the same text and version rule. Owner changes, ownership transfer, last close, and lifetime start or end invalidate snapshots before they can be replayed.

Known limit: a pre-transfer publication that arrives after the transfer, when both owners used the same numeric version, is indistinguishable from a current one. The broker treats it as current and does not remap document versions on the server side.

### Settings, capabilities, and bounds

The broker owns server settings. It ignores editor initialization options, `workspace/didChangeConfiguration`, workspace-folder changes, watched-file changes, and trace settings, and its saved-file watcher is the only watched-file notifier. The opt-in rust-analyzer `editor-check-on-save` setting overrides only top-level `checkOnSave`, while any editor is attached, from handshake to detach. `crates/rimz/src/lsp/broker.rs::Shared.settings` supplies both the initialization options and the configuration answers. On a first attach or last detach in a live lifetime, the router updates that value before sending `workspace/didChangeConfiguration {"settings": null}`. A dormant broker applies the change at the next initialization, and a transition during initialization is reconciled before editor replay. With no editor attached, the original options, absent options included, are restored.

`crates/rimz/src/lsp/broker.rs::client_capabilities` sends a fixed set per resolved server kind, never the union of what editors advertise. It includes completion, hover, navigation, formatting, rename, semantic tokens, inlay hints, and hierarchies. Every kind advertises `linkSupport` for definition, type definition, implementation, and declaration, and completion snippets. Only rust-analyzer gets the `experimental` block. Left unadvertised: position-encoding negotiation, apply-edit requests, insert/replace edits, pull diagnostics, show-message action items, local docs, open-server-logs, test explorer, and dynamic registration other than watched files.

The pure `crates/rimz/src/lsp/broker/adaptation.rs::reply` adapts each reply to the receiving editor's initialization capabilities and the pending request's method. An unsupported navigation link becomes a location at `targetSelectionRange`, rust-analyzer's `experimental/parentModule` and `experimental/childModules` replies included, which follow the editor's definition `linkSupport`. Unsupported completion snippets become plain insertions, and unsupported snippet text edits are converted recursively, workspace edits included. `crates/rimz/src/lsp/broker/adaptation.rs::plain` keeps recursive placeholder and variable defaults, takes the first choice, removes tabstops, variables without defaults, and transforms (which have no variable or tabstop value in a plain-text insertion), and unescapes snippet escapes. `crates/rimz/src/lsp/broker/socket.rs::query` returns the server result unchanged, so agent JSON keeps LocationLinks and their full ranges.

`LspServerConfig::resolved_kind` takes an explicit kind, or detects the first recognized command-token basename before its first `@`, or falls back to generic. The broker resolves it at startup and shares the kind and options through a locked settings handle between initialization and the transport reader. `initializationOptions` is sent verbatim apart from the check-on-save override. `workspace/configuration` in `crates/rimz/src/lsp/broker/transport.rs::server_response` walks dotted section names, and rust-analyzer's prefix stripping applies to that kind alone because its initialization options are already scoped to its own section. For ty, the requested section `ty` walks to `null`. Pyright and basedpyright get section-keyed settings, and Ruff gets its `{settings}` or `{globalSettings, settings: [...]}` initialization shape. Admission rejects unread top-level keys for those four kinds, whose accepted shapes the [reference](../reference/cli/lsp.md#configuration) lists.

`crates/rimz/src/lsp/broker/transport.rs::TransportInner::read` answers configuration, workspace-folder, and capability-registration requests itself. Progress creation and semantic-token, code-lens, inlay-hint, and diagnostic refresh requests get `null` at once and fan out to ready editors under broker-owned IDs, and the editors' replies are discarded. Any other server request gets `-32601`. Progress, show-message, and log-message notifications broadcast to ready editors, and telemetry, log-trace, and unknown notifications are dropped. A server that emits no work-done progress reaches ready through the ten-second fallback ([Readiness](#readiness)).

| Bound | Limit | Over the limit |
| --- | --- | --- |
| Attached clients | 8 | Attach refused with `-32003` |
| Queued requests per client | 256 | `-32803` |
| Outbound frames per client | 1024 | The client is detached |
| Outbound frames to server (`transport.rs`) | 4096 | Send fails and closes the transport (server crashes and is reaped) |
| Message size | 64 MiB (`protocol.rs` framing cap) | A protocol error on the reading side |

A `$/cancelRequest` for a request still queued removes it and answers the editor with `-32800` (`request cancelled`), and one for a request the server holds is forwarded to the server.

Editor request counters reach the registry on housekeeping or another publication, not on every request.

### Registry and unsaved output

`registry::Entry::attached` lists each editor's pid, optional name, attachment time, and open URIs with `owner` and `dirty`. Each `OpenDocument.uri` keeps that editor's opening spelling. New entries publish the resolved kind for `status`. Attach, detach, open, close, dirty flips, and housekeeping publish the view, and ordinary buffer changes do not.

`dirty` is per holder: false on open, true after a change, false after save, and kept across an ownership transfer. It means changed since open or save, never a comparison with disk. A buffer already unsaved at open is not detected, and editing back to the disk text does not clear it. `crates/rimz/src/lsp/invoke.rs::query` passes the dirty owned URIs (`crates/rimz/src/lsp/query.rs::dirty_documents`) to `query::render`, which compares normalized document identities and replaces the disk source suffix for `def`, `refs`, and `impl` with `(unsaved in editor)` without reading those lines. Definition spans still print before the marker, and JSON is unchanged. The marker is advisory, races between registry selection and rendering included.

## State

| Record | Where | Lifetime | Truth |
| --- | --- | --- | --- |
| Registry entry per key: root and server, broker and server pids and tokens, nonce, state, start and ready times, estimate and settings hash, editor request count, last request time, peak footprint, restarts, leases, attached editors and their open-buffer markers | Machine-level, `entry.json` beside `sock` and `entry.lock` in one directory per key under `disk::paths::lsp_runtime_dir`, atomic writes | Lease lifetime plus shutdown grace, gone at reboot | The matching broker process start token holds ownership, and a nonce-checked socket serves requests |
| Cost history | `lsp-history.jsonl` under the RimZ home, rotating at 4 MiB | Survives restarts | Best-effort append without fsync |
| Query usage | The caller's room, `records/lsp-usage.jsonl` | Room lifetime, independent of registry rows | Shared append, exclusive compaction ([Query usage](#query-usage)) |
| Diagnostics | `~/.rimz/logs/lsp.log.jsonl`, rotating at 4 MiB ([diagnostics.md](./diagnostics.md)) | Survives restarts | Best-effort append without fsync |

The registry is machine-level because admission budgets one machine's memory across every room on it.

`disk::paths::lsp_runtime_dir()` holds `admission.lock`, owner-tagged `queue/` tickets, and one directory per key, named `<hex>-<server>`, where `<hex>` is the first 16 hex characters of the canonical checkout path's SHA-256 (`registry::key`). Server names hold only ASCII letters, digits, `-`, and `_`, and any other name is a configuration error. Each key directory has `entry.json`, `sock`, and a publication lock. There is no shared registry JSON file. Socket paths are checked against the Unix path budget.

`registry::sweep`, which `list`, `status`, `stop`, and attach use, takes the admission lock, and admission calls `registry::sweep_locked` while it holds that lock across its work. Both keep an entry while its broker process token is live, even when `hello` fails, since an unavailable socket must not orphan a live server. Dead brokers become lost rows or are removed ([Lost rows and revival](#lost-rows-and-revival)).

## Query usage

`records/lsp-usage.jsonl` in the caller's room keeps query counts independently of broker lifetimes. The room is resolved as a participant, a pane's pinned room included, and counts belong to that room even when the queried checkout belongs to another repository. A room without a readable workspace record receives no writes. Reading or constructing a usage handle creates nothing.

Each JSONL row carries Unix `at_ms`, checkout `root`, `server`, query `kind`, and `outcome`, and an absent `count` means one. Readers skip malformed lines and count unknown outcomes as neither answered nor failed. Kinds and outcomes stay strings, so newer values survive an older compactor.

The query client records one result per verb target after server selection succeeds, before rendering or exiting. The kind is the verb's serialized name (`def`, `refs`, `hover`, `impl`, `callers`, `callees`, `symbols`, `find`), or `show` and `check` for each file outline they ask a server for. `show` also records one `show` row for each name argument it looks up through `def`. An outline cached within the command is not another question, and a request failure replayed for a second target, file, or name is. Not recorded: selection failures (replayed or not), an unknown `--server`, missing-column helper outlines, and test-classification outlines. Human calls inside the room count. Recording errors are debug-only and change neither output nor exit status.

| Raw query result | Outcome | Count |
| --- | --- | --- |
| An answer other than null or an empty array, or an ambiguous lookup (exit 6) | `results` | answered |
| A null or empty-array answer, or a name not found (exit 5) | `empty` | answered |
| Indexing | `indexing` | failed |
| No answer within the broker or client timeout | `unanswered` | failed |
| Memory short or memory pressure | `memory` | failed |
| Other query error | `error` | failed |

Emptiness is judged before scope and `--no-tests` filtering, so a filtered answer still counts as answered.

An append takes a blocking shared `locks/lsp-usage.lock` around one `O_APPEND` write, without fsync. The workspace record is checked at recording time, again after taking the append lock, and before a compaction publishes. Once the file passes 1 MiB, the appender releases its shared hold and tries the exclusive lock without waiting, and skips compaction when another process holds it. Under the exclusive hold it folds rows by `(root, server, kind, outcome)`, sums counts, keeps the latest timestamp, and durably replaces the log. Roots whose directories no longer exist fold to `null`, and their counts stay in the room total after their registry rows disappear. A checkout recreated at the same path before compaction inherits its counts. A power cut can lose trailing appends, never counts already compacted.

List and status each read one snapshot of the participant room's log. Rows show checkout and server counts, and the list header shows the whole-room total, folded roots and keys absent from the registry included. JSON adds only `queries: {answered, failed}` to each entry, and recorded kinds stay in the log.

## Configuration

A room with no `[lsp.servers.*]` table has the feature off. Server definitions may live in machine or project config, and a granted `lsp:<name>` project entry replaces the same-named machine entry whole, as profiles do. The `[lsp]` memory policy (`reserve-percent`, `reserve-min`, `idle-timeout`, `recycle-factor`, `recycle-min`) is machine-only, because a repository cannot set how much of this machine it may take. The [reference](../reference/cli/lsp.md#configuration) owns every field, its default, and the shipped `rust-analyzer` template with the reason for each option.

Each `[lsp.servers.<name>]` table in `.rimz/config.toml` is a single `lsp:<name>` trust item hashed whole as canonical JSON ([trust.md § Items and hashing](./harness/trust.md#items-and-hashing), [trust.md § Adding a repository input](./harness/trust.md#adding-a-repository-input)), so any edit to that server's table moves only `lsp:<name>` to `changed`. `kind` still stays out of the learned-memory history key; enabling `editor-check-on-save` changes the learned-memory history key, since cargo checks can raise peak memory.

## What agents see

The launch reminder. `launch_plan::compile` reads `registry::live_server_names` without writing. [`launch_reminders.rs`](../../crates/rimz/src/harness/launch_reminders.rs) lists the live server names only, in an `- lsp:` bullet under `### Environment`, ending `via mcp(lsp)` when `LaunchReminders::mcp_capabilities` holds `rimz-lsp` (it does when the launch hands over the server, no launch argument switches it off, and its `capabilities:` grant names `rimz-lsp`, or, with no grant, its `mcps` list keeps `rimz-lsp`: absent, or holding `*`, `rimz`, or `rimz-lsp`), else `via skill(rimz-lsp)` when the launch's tools and skills make that skill callable (under a grant, when the grant names it and the skill is on disk), for children too ([fleet.md](./harness/fleet.md#launch-reminders)). The bullet appears even when `env_reminder` is off. It is omitted when no server is registered or neither holds. Its reach comes from `crates/rimz/src/harness/launch_reminders.rs::resolve_reach`, which also drives the prompt rewrite and the Subagents sentence ([fleet.md](./harness/fleet.md#launch-reminders)).

The skill. `rimz-lsp` lives in the user's skill library beside `rimz-subagents`, outside this repository. It teaches the query verbs, the exit codes, and the grep fallback. Profile skill lists apply at every isolation level, through the scoped view or the provider's host-mode switch, and a host provider without a switch warns and runs unrestricted, a project-only listed skill aside ([sandbox.md § Profile skill views](./sandbox.md#profile-skill-views)). A launch that registers the MCP `lsp` tool withholds the skill like an unlisted one ([sandbox.md § Host mode](./sandbox.md#host-mode)); otherwise the skill is visible whether or not a server runs, and the CLI's no-server exit covers that case.

The native tool. Effective server configuration sets `disable_native_lsp` in `LaunchCapability::configure_launch_args` only when `crates/rimz/src/harness/launch_reminders.rs::LaunchReminders::lsp_callable` holds (the MCP `lsp` tool is live, or `config::skill_is_callable` permits `rimz-lsp` in `crates/rimz/src/harness/launch.rs::ExecRequest::callable_skills`), even after an optional refusal. Claude merges `LSP` into one `--disallowedTools` flag ([adapter_claude.md § Native LSP denial](./agents/adapter_claude.md#native-lsp-denial)). Without either, RimZ leaves the profile's flags alone, a user's own `LSP` denial included. OpenCode and Grok have no verified switch, and their adapter pages record that gap. `rimz agents validate` reads machine server config and warns about declared `LSP` tools only for profiles where the MCP `lsp` tool is live (`[agents] rimz-mcp-server`, a Claude, Codex, Antigravity, OpenCode, Pi, or Grok kind, and an `mcps` list that keeps `rimz-lsp` as above) or `rimz-lsp` is callable, checking both `skills_lack_skill_tool` and the skills list. It reads the resolved profile's tools, so an `LSP` a definition takes from a parent or its harness base warns too, and it skips team seat rows, whose definition's row already warns.

## Query surface

The [reference](../reference/cli/lsp.md#queries) owns the target grammar, the output, and the exit table. This section owns how `cli/lsp.rs` and `lsp/query.rs` reach those results.

| Verb | LSP request |
| --- | --- |
| `def` | `textDocument/definition` |
| `refs` | `textDocument/references`, then the [alias pass](#alias-pass) on rust-analyzer |
| `hover` | `textDocument/hover` |
| `impl` | `textDocument/implementation` |
| `symbols` | `textDocument/documentSymbol` |
| `find` | `workspace/symbol` |
| `check` | `textDocument/documentSymbol`, once per file with symbol anchors |
| `callers`, `callees` | Call hierarchy incoming and outgoing, then for `callers` the [alias pass](#alias-pass) on rust-analyzer |

### Targets and exit codes

`rimz lsp` resolves the checkout from cwd (or `--root`) and registry entries. The command layer separately canonicalizes the process's current folder and passes its checkout-relative path into the library. An unavailable folder or one outside the resolved checkout becomes the empty folder. `crates/rimz/src/cli/lsp.rs::run` and `crates/rimz/src/mcp_tools/lsp.rs::run` validate an explicit server (`--server` or MCP `server`) through `crates/rimz/src/lsp/invoke.rs::QueryContext::validate_server` against configuration and the checkout's registry rows before any target runs, and an unknown name exits 2. An explicit server is honored whatever its kind; implicit selection (`crates/rimz/src/lsp/query/client.rs::select` and the outline gate in `crates/rimz/src/lsp/check.rs::Context::outline_with`) filters through `crates/rimz/src/lsp/query/client.rs::entry_navigates` and `crates/rimz/src/config/lsp.rs::LspServerKind::supports_navigation` (`false` only for `Ruff`, reading `LspServerConfig::resolved_kind` first and falling back to `Entry.kind` or `Generic` when the server is not in config), while a named server's outline gate checks only that server's own extensions. Typed paths resolve before server selection: relative readings fold `.` and `..` lexically, try the current folder before the checkout root, and count only regular files inside the checkout, while absolute paths retain their reading. A missing position, `symbols` file, or column-less position exits 1 with the distinct readings and records no usage. An uncovered extension fails an existing target with exit 1 listing navigating coverage only (omitting empty parentheses), a pathless implicit query with only non-navigating servers configured fails with `QueryErr::NoNavigatingServer` (exit 1), and several matching servers also exit 1, without a configuration-error prefix.

A position-taking verb accepts `path:line:col`, `path:line:name`, an exact symbol name resolved through `workspace/symbol`, or a file-qualified `path::Name`. `query::Target::locate` turns `path:line:name` into a position before server selection, so no request or `execute` arm sees the name: it reads the line from the saved file (one trailing `\r` dropped), matches the identifier textually with identifier characters excluded on both sides (`r#name` excluded too), and counts the column in UTF-16 code units, the encoding the broker leaves in force by never advertising `general.positionEncodings`. Its outcomes are `LspErr` variants: none on the line is `NameNotOnLine` (exit 5), several is `NameRepeatsOnLine` (exit 6), and a line outside the file or a qualified name exits 1. They are target errors, settled before any server like a column-less position, so they print as errors, not as lookup outcomes with candidates. The head of `path::Name` must pass the file-head test `check` applies to anchors (`query::is_file_head`). An exact typed reading rewrites the head once to its checkout-relative path before server selection, only when the replacement still passes that grammar. Otherwise the head stays as typed and names files through the shared `query::checkout_relative`: the exact root file when one exists, else every suffix match among candidate URIs, with no file listing. This fallback still refuses `..`, and file heads still name symbols only inside the checkout. A head naming no file keeps the not-found outcome and exact-name candidates. The head restricts the item's file, not its qualifier's: outline recovery reads an exact head's file directly, while a shortened head filters the files reached from unfiltered qualifier matches. Navigation uses a workspace-symbol location's start position, or a recovered outline node's selection start.

`query::Output::exit_code` and `query::QueryErr::exit_code` own query outcomes and error codes, and `check::Report::exit_code` owns anchor-check outcomes. `QueryErr::server_error` supplies the shared exit 3 and 4 message for queries, checks, and source reads, memory refusals and memory-pressure stops included. Several targets fold by severity: 3 > 4 > 1 > 7 > 6 > 5 > 0. `crates/rimz/src/lsp/query.rs::Surface` (`Cli` and `Mcp`, set on `QueryContext` by `open`) is the single home of surface-specific hints (list caps, hidden externals, hidden tests, `show` outline zoom, and multiple-server guidance), keeping CLI flags out of MCP output while `check` passes `server_hint: None` on both surfaces. For MCP, `crates/rimz/src/lsp/invoke.rs::Answered::failure_text` and `crates/rimz/src/lsp/invoke.rs::Shown` classify a multi-target batch as a failure carrying the per-target text only when every target failed on a server condition (`server_error`, exits 3 and 4), while preserving single-target failure classification (`show` verdicts included). The exit codes are a contract with the `rimz-lsp` skill, which teaches agents to branch on them.

### Name resolution

A symbol name goes through these stages:

1. Lookup. `workspace/symbol` returns candidates, and the workspace matcher keeps exact-name matches (subsequence and named-file rules). With no exact match, every subsequence match stays.
2. Enrichment. Ambiguous matches gain outline ancestors in `container_name`. Extern-block ancestors (`extern` or `extern` followed by a quoted ABI) contribute no segment. An impl contributes its self type after `for` or `impl`. Other ancestors contribute their names, with generic arguments stripped. A self type containing neither `+` nor `->` reduces to its last whitespace token when that token is a `::` path of identifiers (raw `r#` identifiers count). Otherwise its complete stripped text is kept, including tuples, arrays, `dyn A + B` and fn-pointer self types. A located symbol with an ancestor that strips to nothing keeps its server container without failing the set. Enrichment is all-or-nothing within the attempted set: more than 20 distinct files, a flat outline, or any missing node leaves the set unchanged and skips preference.
3. Preference. Matches directly under the last written container win. A file head without qualifiers prefers top-level items, and a bare name gets no preference. Candidate names then carry inline modules as well as types. Not-found suggestions and `find` reuse already-read outlines as described below.
4. Recovery of a missing qualified name. When `workspace/symbol` lacks the qualified name, its exact-name candidates first narrow to the named files, or to files matching a leading qualifier prefix that ends at the file-derived module. Module narrowing omits server containers. Each candidate is judged on its own, so overlapping module paths such as `a.rs` and `a/tests.rs` stay eligible together. The narrowed set is enriched as in stage 2 and rematched with its outline containers restored, so unrelated files cannot cancel a narrowed rematch. Failed enrichment or no match retries the full exact-name set under the 20-file cap, reusing outlines already fetched.
5. Outline recovery. An exact file head reads only that file's outline, without a qualifier lookup or container requests. Otherwise the qualifier resolves by workspace lookup alone (no definition collapse, no recursion, no file filter). No qualifier or more than 20 matches skips recovery. Each container gets one `textDocument/definition` and one `textDocument/implementation` request. Definition files come first (the container's own file when no definition is returned), then implementation files, in container order, deduplicated and capped at 20 files after any shortened-head filter. Implementation MethodNotFound (-32601) contributes no files. Other errors propagate. Outlines already fetched in stage 4 are reused. Every outline node named exactly like the last segment becomes a candidate with its ancestors reduced as in stage 2, except when an ancestor strips to nothing. Non-path self types remain candidates and count toward ambiguity. Flat outlines contribute symbols with their server container names. The same workspace matcher and exact-container preference decide among those candidates. One match navigates from `selectionRange.start` without definition collapse, several stay ambiguous with reusable qualified names, and no match keeps the original not-found candidates. This recovers crowded-out methods, fields, and module items for qualified names and anchors. A bare crowded-out name still needs a qualifier or file head. A partially truncated exact-name group can still look unique, and members in files beyond the cap can be missed.
6. Definition collapse. Not-found and ambiguous sets are ranked with the qualifier-score, name, and position order of `query::render_outcome`, and the first `COLLAPSE_CAP = 30` resolve through `textDocument/definition`. A unique path match still makes one collapse request. Results group by definition URI and start position: exactly one returned location becomes the candidate's identity, and an empty or multiple answer keeps its own location. One group resolves uniquely at its definition only when no candidate is left unresolved. Distinct groups keep the candidates' names and locations, so each printed name is accepted input, preferring the definition's own indexed symbol over a re-export.

Counts include resolved groups plus unresolved candidates, shown as `up to` in text and `total` and `truncated` in candidate JSON. Before not-found candidates are ranked and collapsed, each candidate located in a hierarchical outline already fetched by resolution gains that outline's container as reduced in stage 2. Missing nodes and ancestors that strip to nothing leave their candidate on its server container, with no extra outline request. Text and JSON suggestions use these same names. For a bare name with no exact-name candidates, a nonempty workspace response adds a text hint giving the response's symbol count, stating that none has the exact name, and suggesting a type/module qualifier or file head. It never infers the server's limit or the symbol's existence. The hint is absent for empty responses and qualified/file-headed names and does not alter candidate JSON. Request errors propagate in input order.

### Request budget

Outline, collapse, call-hierarchy, and alias-pass fan-outs run through one order-preserving pool of at most four workers. Each fan-out keeps input order and returns the first error in input order with its error type intact; the alias pass's definition fan-outs read a server error reply as an unconfirmed token instead ([alias pass](#alias-pass)).

| Request | Most per symbol |
| --- | --- |
| `workspace/symbol` searches | 3 |
| Collapse definitions | 30 |
| Enrichment outlines (ambiguous matches, or a missing qualified name's candidates) | 20 |
| Outline-recovery definitions | 20 |
| Outline-recovery implementations | 20 |
| Outline-recovery outlines | 20 |
| Navigation request | 1 |
| Call-hierarchy expansion | 1 per item `prepareCallHierarchy` returns (usually one, not capped) |
| Alias-pass references (`callers` on rust-analyzer, after at least one prepared item) | 1 |
| Alias-pass definitions (`refs` and `callers` on rust-analyzer) | none when no reference is followed by `as`; otherwise 1 for the target, plus 1 per declared alias and 1 per alias-spelled token in its scope (not capped) |
| Alias-pass outlines (`callers` on rust-analyzer) | 1 per file holding a confirmed alias use (not capped) |

A not-found result can spend both the 20 enrichment outlines and the 20 recovery outlines. An exact file head needs only one recovery outline and no container requests. More than 20 qualifier matches sends no recovery definition, implementation, or outline requests. Test-last and `--no-tests` rendering add their own per-file outlines (below). `lsp/check.rs` keeps its own sequential per-file outline loop.

### Alias pass

`crates/rimz/src/lsp/query/alias.rs` exists because rust-analyzer's usage search text-searches the definition's own name and then resolves each hit, so a token spelled through a `use … as <alias>` import is never a candidate for `textDocument/references`, `callHierarchy/incomingCalls`, or `textDocument/documentHighlight`, and no initialization option changes that (rust-lang/rust-analyzer#16850 and rust-lang/rust-analyzer#14079, both open). `textDocument/definition` at an alias-spelled token does resolve to the original item, so the pass can confirm each token through it. `query::execute` runs the pass only where `Entry::kind` is rust-analyzer: `alias::references` extends the `refs` answer, and `alias::incoming_calls`, after a `callers` expansion that prepared at least one item, sends its own `textDocument/references` request and adds one call per function and alias, a function the server's answer also lists included. Declarations come from the references answer, since rust-analyzer lists the original-name token inside each `use … as` tree. The [reference](../reference/cli/lsp.md#queries) owns which tokens count and which files each alias searches. `alias::rust_files` walks the filesystem rather than Git's index, since the server answers about the files on disk and a workspace can have no Git. A call's `from` item is the innermost function or method node of the file's hierarchical outline holding the token, without `detail`; a flat, null, or malformed outline yields no call. A definition request at an alias-spelled position (a declaring token or a candidate) that the server answers with a JSON-RPC error counts as unconfirmed, so a file outside every crate the server loads never fails the query. Any other failure (broker, transport, `Unanswered`, `Indexing`, memory), and a failed definition request for the target itself, fails the query as in every other fan-out, and an unreadable file or directory contributes no candidates.

### List rendering

The five list verbs (`refs`, `impl`, `callers`, `callees`, `find`) show results inside the checkout by default, and `--external` includes the rest. `query::render` decides per verb, and `def`, `hover`, and `symbols` ignore scope. The list arms share an inside-checkout predicate and a hidden-count footer with an `--external` hint. Counts follow each verb's deduplication, and `find` does not deduplicate. JSON stays the unfiltered LSP answer with the alias pass's entries, plus a `target` key beside each position the text prints (`query::json_targets`), formatted by the same `position_text`, so a JSON target and its text line cannot differ. It picks objects by LSP type within each verb's answer shape, not by a generic `{uri, range}` walk, since a CallHierarchyItem carries both `range` and `selectionRange` and the text prints the latter. `find --external` changes only the output: the `workspace/symbol` request is the same.

`refs`, `callers`, and `find` list production entries before test entries, separated by one `tests:` line. Within each group, checkout results come before external ones. `find` keeps its ranked order, and references and call items group by file, then position, with call items breaking ties by name. A file with both kinds repeats under the test boundary. `find` text reuses the test-classification outlines for names: each symbol with a matching node takes its container from the outline ancestors as in stage 2, including inline modules. Unlocated symbols and ancestors that strip to nothing keep the server container. This adds no request or re-sort, and `find --json` is unchanged. `impl`, `callees`, and flat `symbols` answers are not classified.

`query::ListOptions` carries the scope and a nonzero optional limit, where `None` means `--all`. Text lists cap at `LIST_CAP = 50` locations after filtering and ordering, before reading snippets. The CLI rejects an explicit `--limit` or `--all` with `--json`. Single-answer verbs ignore the limit. Snippets are trimmed to 100 Unicode characters, and `render` caches source lines per normalized document URI, failed reads included, reading source only for displayed, clean locations.

Test classification reuses the path and module-name rules of `--no-tests`, caching one outline per normalized document URI. It walks the output order until the production count reaches the limit, and `--all` and `--no-tests` classify every entry. `--no-tests` drops tests before the cap. Classification outlines use a 5 s readiness wait and a 10 s socket timeout, apart from the main query's 110 s and 115 s. The first outline request or decode failure stops further outline requests, and that entry and every later one fall back to the path rule instead of failing the query, `--no-tests` included.

The header depends on how the walk went:

| Walk | Header |
| --- | --- |
| Complete, no outline failure, tests found | `, N in tests` after the total and `, tests last` after the shown count |
| Incomplete, or an outline failed | `, tests last` only, since module counts are unknown |
| Complete, no tests, or `--no-tests` | Plain |

The `--no-tests` hidden count stays exact, since it counts dropped entries, so the hidden-test footer still prints. Truncation adds the total and shown header and the cap footer before the hidden-external footer.

## Anchor checks and source reads

`lsp/check.rs` extracts inline-code anchors with the Markdown parser, and repo-qualified anchors short-circuit as `external` before path resolution. Notes checks and `--fix` keep checkout-relative anchors, refusing `..`. `show` reads an argument that is neither a position nor an anchor, but is one identifier or several joined by `::` (`query::is_qualified_name`), as a name: `Context::definitions` runs `def` on it through the server selected with no path, or `--server`, and each definition location is read as its position would be from the checkout root, since `position_text` prints it checkout-relative or absolute. For the rest, `show` first tries the typed current-folder and checkout-root readings, without rewriting the anchor text or path used to recognize a bare line. Its suffix fallback, notes checks, and `--fix` share `crates/rimz/src/lsp/check.rs::resolve`:

1. An exact checkout-relative path that is a regular file on disk resolves, ignored by Git or not.
2. Otherwise a unique component-boundary suffix over Git's tracked and untracked, non-ignored files resolves. Check reports it `short-path`, and `--fix` completes it without an outline or editor check.
3. A deleted file whose removal is not yet staged stays `missing-path`.

Symbol matching uses ordered ancestor subsequences, removes generic arguments, and also compares each container's last whitespace-delimited token, so container headers match without any Rust keyword in the matcher, for flat and hierarchical outlines alike. `crates/rimz/src/lsp/check.rs::symbol_hits` prefers matches directly under the last written container, or top-level matches under a file head without qualifiers. Without an exact match every subsequence match counts. Check, show, and hint fixes share this preference before hints are considered, and `crates/rimz/src/lsp/check.rs::named` breaks a type-versus-impl tie.

In check, a line-only anchor reads disk without a server. A symbol anchor with no navigating server for its language is `unchecked`, and a matching server's failure aborts the whole report through the query error path. The [reference](../reference/cli/lsp.md#check-anchors-in-a-notes-file) owns the grammar and the report format.

`crates/rimz/src/lsp/check.rs::Context` shares Git listing, root-exact and suffix resolution, server selection, and a per-file outline cache between notes checks and source reads. The typed readings of `show` run before that resolution. Candidates keep full and selection ranges plus direct-parent indices. `lsp/check/show.rs` selects the item and prints its numbered lines. An item longer than 200 lines that has children prints as its children's first lines and spans instead, and `--full` prints the whole body. A position selects the innermost item whose selection range holds it, else the innermost item whose extent holds it, and exits 5 when neither exists. A symbol anchor prints every preferred match, narrowed to those overlapping the anchor's hint when any do. A bare line (`path:N` or `path:~N`) selects the innermost extent covering any character of the line, an indented first line included and an end line at character zero excluded. It falls back to the disk line, with the owning-editor dirty marker, when no extent covers it or the outline is unavailable or fails. An explicit line range reads disk without an outline. A failed show argument leaves later arguments running.

## List, status, and doctor

`rimz lsp list` and `stop --all` select the current room's keys by matching each entry's recorded `project` against the resolved workspace's `project_root` and `launch_repo_root` (`crates/rimz/src/cli/lsp.rs::room_entries`). The machine-wide sweep runs first. List shows running and alarm rows by default, `--all` adds the rows holding no memory, and JSON always returns every room key. Other repositories with running entries are grouped by project, or by root for rows with no project, outside the room table.

List checkout labels come from `crates/rimz/src/worktree.rs::classify_checkout`: the room's project root is `#root`, and a linked worktree of that project uses its directory name. Classification reads the checkout's own `.git` metadata and `commondir` without spawning Git, and does not borrow a parent checkout's identity for a nested directory. Another repository, or missing metadata, falls back to the home-relative path. Doctor, stop receipts, status's checkout row, and other-room lines print paths.

List and doctor use `crates/rimz/src/lsp/memory.rs::for_entry` to reject a gone or reused server process before sampling. List samples each running room row once for its table and total, and dormant rows show their recorded peak. `crates/rimz/src/lsp/history.rs::Needs` reads history once per command and applies the last-five rule of [Learned cost](#learned-cost), falling back to the entry's estimate. `crates/rimz/src/lsp/admission.rs::Headroom` supplies the fit calculation admission uses.

Status predicts the next query from state, needs, and headroom, and measures ages from each state's own stamp. It also shows editor request counts since broker start and restart counts excluding the first start, eager or lazy. List and status use today's machine reserve policy, which can differ from a broker's spawn-time policy until it respawns. For `--server` validation, status and stop read machine and project configuration best-effort, and a read failure skips the check. Status also reads machine configuration, best-effort, for its memory prediction.

`rimz lsp list` and `rimz doctor` share `crates/rimz/src/cli/render/status.rs::lsp` for state roles, `crates/rimz/src/cli/render/mod.rs::lsp_state_label` for state words, and `crates/rimz/src/cli/render/status.rs::lsp_order` for row order. Doctor shows list's STATE, CHECKOUT, SERVER, RSS, SWAP, TOTAL, and LEASES columns and the last refusal. Doctor JSON adds `swap_bytes` beside `rss_bytes`, while list JSON adds room query counts to the registry fields without live memory.

Doctor also calls `lsp::broker::probe::check_startup` for the resolved checkout's effective configuration, with `admission::select_server`'s validation and root-marker selection. A starting, indexing, or ready entry whose broker process is alive reports `running` without a second process, and a stale entry left by a killed broker is probed. An error loading the project's configuration lands in `checks_error` and leaves the machine-wide table in place. Other selected servers are probed concurrently through the broker's spawn and `initialize` parameters, with a ten-second deadline and bounded stderr capture. Probes never send `initialized`, take the registry lock, or publish an entry. They send `shutdown` and `exit` (flushing `exit` inside the 100 ms shutdown cap) after a successful reply and kill the process group at the end. They skip memory admission because they request no workspace indexing, and they run in doctor's environment, which can differ from a broker launched outside a sandbox.

The `lsp.ready.checks` JSON array is sorted by server name:

| Check | Fields | Counts as |
| --- | --- | --- |
| `running` | `state` | Healthy |
| `started` | nullable `version` | Healthy |
| `failed`, `timed_out` | `cause` (the registry crash shape), `fix` | Problem (`timed_out` only warns) |
| `invalid` | `error`, `fix` | Problem |
| `held` | `item`, `state`, `fix` | Problem |

Held project servers are never executed. Rustup's missing-component stderr yields a component-install command. A dormant-crashed row shows the recorded exit and the last five stderr lines whatever the probe finds.

## Visibility

Automation here is internal repair, so it keeps diagnostic records, never assist records ([diagnostics.md](./diagnostics.md)). Each record in `lsp.log.jsonl` carries `at`, `root`, `server`, `event`, and `details`:

| Event | Written by | Details |
| --- | --- | --- |
| `refused` | Admission: a held `lsp:<name>` project server entry, an optional or warm server's configuration error, an invalid policy with no matching required server, an optional, warm, or revived server that did not publish within five seconds, a query-time memory shortfall | `reason`, or the `Shortfall` figures |
| `queue_timeout` | A required launch reaching `wait-timeout` | The `Shortfall` figures |
| `warm_deferred` | A warm launch leaving its server dormant | `cause`: `memory` with the `Shortfall` figures and `pending_bytes` (the growth allowance), `required queue`, or `error` with `reason` |
| `killed` | The watchdog | `reason`, `peak_rss_kb`, `free_before_bytes`, `free_after_bytes`, `swap_free_before_bytes`, `swap_free_after_bytes`, `victim_rss_kb`, `reserve_bytes`, `pressure_some_avg10`, `pressure_full_avg10` |
| `evicted` | Query-time admission | The `killed` fields plus the requester's `estimate_bytes` and `for: {root, server}` |
| `recycled` | Housekeeping | `rss_kb`, `swap_kb`, `ready_footprint_kb`, `ceiling_kb` |
| `crashed` | The owning broker at a crashed lifetime's end | The `last_crash` cause, `reason`, `peak_rss_kb` |
| `watch_error` | The saved-file watcher | `path`, `error` |
| `broker_exited` | Every broker return and main-thread panic, setup failures and terminal stops while dormant included | Exactly one of `reason` or `error`, `broker_pid`, lease count |
| `revived` | A replacement broker taking over a dead one's row | The previous `broker_pid`, `state`, `last_crash`, adopted lease count, `has_live_lease_holder` |
| `swept` | `registry::sweep` removing a row | `broker_pid`, `state`, lease count, `peak_rss_kb`, `last_crash` |
| `unreadable_entry` | `registry::read_entries_at`, at most once per row per process | `root` is the row's directory, `server` is empty, `details.error` |
| `retired` | `rimz reload` ([Build retirement](#build-retirement)) | `broker_pid`, `build`, `installed`, `outcome` |
| `reconciled` | `crates/rimz/src/lsp/reconcile.rs::run` ([Config and trust reconciliation](#config-and-trust-reconciliation)) | `broker_pid`, `disposition` (`stale` or `untrusted`), `outcome` (`exiting`, `marked`, `stopped`, `gone`, `timed_out`, `failed`, or `unreachable`), optional `reason`, optional `error` |

A required server's configuration error, or an invalid policy with a matching required server, refuses the launch and writes no record. A shortfall's `available_bytes` is RAM only, and `swap_free_bytes` beside it is free swap (read as 0 where absent). Their sum is the figure admission compared. `pressure_some_avg10` and `pressure_full_avg10` are the ten-second memory pressure-stall averages, null where `/proc/pressure/memory` is unreadable. They are logged only, and no decision reads them. `free_before_bytes` and `free_after_bytes` are RAM only. A self-retirement records `broker_exited` with `reason: "retired"` on graceful retirement and with the stop reason (such as `"untrusted"`) on forced retirement, and an external kill cannot record its own exit.

Diagnostics add no server lifetimes to cost history. Idle stops and restarts write no diagnostic, since history carries them. Lost rows do not show in `rimz lsp list`, `status` shows one only after reviving it, and their kept `entry.json` and these records are the evidence. Query memory-short errors come from the broker's refusal, never from reading diagnostics.

## Open questions

- An exact hard cap. Recycling bounds growth only while a server is Ready and quiet, not while it indexes or holds a hung request. On Linux with systemd, a per-server cgroup with `MemoryMax` near 1.3 times the learned peak would give exact accounting and a kill that can land only on the server. The watchdog and `oom_score_adj` stay the backstop until then.
