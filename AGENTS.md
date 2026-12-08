# AGENTS.md

> **Invariant.** RimZ routes attention: it surfaces which agent needs you and takes you straight to its pane, where you answer in the agent's own UI.

## How to read this contract

An **invariant** is a product promise, an architectural boundary that `cargo xtask invariants` enforces, or a durability rule, and each one is marked. Change one deliberately, in its own commit, with the doc and the gate moving together. Everything else is a default: depart from it when the work argues otherwise, and say why in the PR or hand-off. The invariants are the goal, and the rest describes the current state: where a description and the code disagree, follow the code and fix the file in the same change. Where the code breaks an invariant, the code is wrong.

## Product invariants

Every bullet here is an invariant, and a change to one is a product decision. [DESIGN.md](./DESIGN.md) gives the reasons.

- **Durability first.** Correctness lives in durable records, CAS rules, nonces, and per-request sockets. Wakeups and pane reads are latency, never truth. Every durable write follows the [store durability contract](./docs/internals/store.md).
- **Only agents ask.** Whatever reaches the user is an agent asking in its own pane. Automation never holds the user's attention itself, and no automation surface moves outside the two named exceptions ([DESIGN.md](./DESIGN.md#invariants)).
- **Automation is accountable.** User-benefiting automation appends durable assist records and surfaces in `rimz stats`; internal repairs keep durable diagnostic records ([loops.md](./docs/internals/harness/loops.md#the-assist-log), [diagnostics.md](./docs/internals/diagnostics.md)).
- **One interface language.** Every human-facing surface resolves color through the [shared theme core](./docs/internals/theme.md).
- **Hook stdout is the decision channel.** Logs go to stderr or RimZ state logs.
- **Cross-backend parity.** Zellij and tmux are first-class; core behaviour never depends on a backend-only feature.
- **Pane I/O is explicit.** `pane capture` and `pane send` are public primitives, and `message` routes human text through the same send path. Core code reads a pane only at the sites `cargo xtask invariants` admits.
- **Transcript origin is explicit.** RimZ-introduced text never renders as the user merely because it lacks a header ([transcript.md](./docs/internals/harness/transcript.md#writing-entries)).
- **Sidebar is read-only on the store.** Store-write modules stay out of the sidebar's import graph.
- **Trust is product behaviour.** Every command-executing config field is in the trust hash, with a test that proves it.
- **Official launches are recognized.** A provider's official program reads as its agent, whether the user starts it by hand in a room pane or RimZ starts it through its `rimz agents exec` wrapper, with a test per provider that proves it ([instances.md](./docs/internals/agents/instances.md#recognizing-a-hosted-cli)).
- **Security surfaces stay visible.** Project trust, notification handlers, hook install diffs, provider folder-trust grants, pack install summaries and update holds, and privacy settings are product behaviour.

## Engineering principles

The house style is explicit Rust, and [rust-conventions.md](./docs/contributing/rust-conventions.md) is its authority.

- **Fail-fast at the point of use.** The room always opens: a configuration problem warns at entry, and the room runs as if that setting were absent. A configured capability that cannot work fails with the fix at the command that uses it, never reading a broken setting as absent where that would change the account it runs on. Best-effort is for latency and enrichment, never for a precondition the user switched on.
- `unwrap`, `expect`, and panics belong in tests, build scripts, and provably impossible states, with a comment naming why the state is impossible.
- Source comments wrap to 100 columns through `cargo xtask fmt --fix`, never bare `cargo fmt`; wrap by hand what rustfmt skips. The no-hard-wrap rule covers messages and Markdown, not source comments.
- A refactor you noticed on the way becomes a note unless it blocks you.
- Update the [code map](#code-map) when modules move, [ARCHITECTURE.md](./ARCHITECTURE.md) when the runtime shape changes, and [DESIGN.md](./DESIGN.md) only when a product or runtime invariant changes.
- Leave [CHANGELOG.md](./CHANGELOG.md) untouched in a pull request, except for moved-page link retargets ([docs/AGENTS.md](./docs/AGENTS.md)).
- Do not read `examples/` unless the user asks: it is sample configuration for users to copy, never authority on behaviour.
- A change to any Markdown file, an `AGENTS.md` included, follows [docs/AGENTS.md](./docs/AGENTS.md).

## Before a change

These hold for a change anywhere in the tree, and no gate catches a skipped one.

- **Rule on every writer and reader.** Before you change a predicate, filter, guard, lookup, default, trigger claim, or when a field is set or cleared, list every writer and reader (`rimz lsp refs`, `rimz lsp callers`) and decide what each does under the new rule.
- **Name what a guard protects before you drop it.** Before you remove a condition, premise, or check, read why it is there (rustdoc, `git log -S '<condition>'`), say in the plan or hand-off what still protects that case, and delete any branches left redundant around it.
- **Delete what a removed call served.** When a change removes a call or stops reading an input, delete each orphaned callee (and its `refactor-target.toml` lines) and any trigger that existed only for it; gate a test-only survivor to `#[cfg(test)]`, or move its tests to its replacement and delete it.
- **Prove timing at the consumer.** That the producer emitted, or that a timestamp is fresh, is not evidence that the consumer saw it in time ([Timestamps and clocks](./docs/contributing/rust-conventions.md#timestamps-and-clocks)).
- **Sweep the sentences you made false.** After a changed rule, name, set, output, path, argv, or refusal, grep the old stems across `docs/`, `AGENTS.md`, comments, help text, tests, and `refactor-target.toml`, and fix each hit before hand-off ([Sweeps](./docs/AGENTS.md#sweeps)).
- **Run the tests that name what you changed.** Grep `crates/rimz/src` and `crates/rimz/tests` for the field, command, or message you changed, and run each module that names it ([Tests outside the change](./docs/contributing/running-gates.md#tests-outside-the-change)).

## Testing

[gates.md](./docs/contributing/gates.md) defines the gate stack and the test profiles.

- While iterating, run `cargo xtask fmt --fix`, then `cargo xtask check`, then `cargo xtask lint`, and `cargo xtask doc` when you touched rustdoc or narrowed an item's visibility.
- Run `cargo xtask gate` before a PR or hand-off, on a cold or loaded tree with `RIMZ_XTASK_TIMEOUT=60m` set. Escalate past it ([cross-check, journey, live, perf, externals, full CI](./docs/contributing/gates.md#past-gate)) when the change touches those surfaces, their fixtures, or shared infrastructure.
- Run one Cargo-family command at a time in a worktree. When another worktree's Cargo process holds the lock, start yours and let it queue.
- From a room shell, run tests only through `cargo xtask test` or `cargo xtask stress`, never a bare `cargo test`, `cargo nextest run`, or a test binary: those resolve the shell's `RIMZ_HOME`/`HOME`/`XDG_*`.
- Run no stress batch, mass repeat, or parallel copies of a test unless the user asks or allows it: the host is shared.
- Stage new files with `git add -N` before `cargo xtask invariants` or a gate: the check reads tracked files only.
- Read [running-gates.md](./docs/contributing/running-gates.md) before you [rebase](./docs/contributing/running-gates.md#rebasing), run a gate or test from a Codex shell, or select a test. Read [Writing a test](./docs/contributing/rust-conventions.md#writing-a-test) before you write or delete a test. Read [flakes.md](./docs/contributing/flakes.md) before you run the live tier, report a failure you leave unfixed, or debug a flake. Read [probes.md](./docs/contributing/probes.md) before you plan a check that needs a real provider turn, build a probe by hand, isolate a home, or run a branch binary against real state.

## Code map

Runtime shape and the single-binary rationale live in [ARCHITECTURE.md](./ARCHITECTURE.md); each module's `//!` header is the per-file authority.

**Repository**: `crates/rimz/` (binary, library, `benches/`, `scenarios/`, embedded `presence/`, `pricing/`, `themes/`, `keymaps/`), `crates/rimz-presence-zellij/` (Zellij presence plugin), `docs/` (`docs/externals/` mirrors upstream), `xtask/` (task runner, gates, contributor automation), [`loops/`](./loops/README.md) (repository loop tasks), `examples/`, `ci/`, `docker/`, `scripts/`, `supply-chain/`.

**Subsystems** in `crates/rimz/src/`, each carrying its own `AGENTS.md` contract:

- `cli/`: command parsing, subcommand `run(...)` handlers, shared `cli/render/` output.
- `agents/`: provider-neutral agent catalog, capability contracts, state rollup, handle minting, provider adapters, spend/pricing/accounts, login resolution.
- `room/`: managed-room context, birth/reset/teardown lifecycle, health gating.
- `sandbox/`: Linux bubblewrap mount views, provider-home binds, per-agent temp units, skill views, capability preflight.
- `harness/`: layout IR, runtime profile resolution, teams and stage flips, launch plan and argv, supervised runs, workflows (script replay and advancement), hook drainer, loop scheduling and signals, resume/rebirth, hibernation, notes.
- `message/`: park-vs-live dispatch, live-pane send, shared turn reader, scheduled wakeups, synthetic card text.
- `store/`: durable store: snapshot schema, framed event log, hook ingress and drain cursor, message queue, run and workflow records, GC.
- `mux/`: Zellij/tmux seam: live snapshot, subprocess engine, reconcile planner, recovery, focus anchor, per-pane write lock.
- `sidebar/`: data plane: presence ingestion, host production, pulled-truth/event fusion, projection fold, heavy-lane refresh.
- `sidebar_pane/`: native renderer: per-pane supervisor, per-session host, attach wire, pets, ratatui edge.
- `remote/`: SSH grammar, reconnect policy, link health, `remote.toml`.
- `diag/`: diagnostic-only JSONL append surfaces.
- `config/`: machine settings, profile and team definitions, `rimz config` editing, config templates.
- `mcp/`: `rimz mcp serve` server, tool catalog, wording.

**Top-level modules** in `crates/rimz/src/`:

- `launcher/`: launch orchestration, checkout creation, session swaps and molt, agent tree stop, agent and team joins, production workflow host.
- `disk`: atomic publish, home and workspace paths, JSONL append, locks and leases, usage and output measurement.
- `address`: agent-address grammar, pane binding, launch-instance grouping, and the `agents list` selector. `workspace`: resolution and the room identity pin. `web`, `worktree`, `forge` (with PR state).
- `transcript`, `pane` (identity and classification), `pixel_wire` (kitty placeholder encoding), `sock`, `ids`, `trust`, `wakeup` (the sidebar wire).
- `utils::{time, path, parallel, tokens, env}`, `fs_watch`, `theme`.
- Background views (`dashboard` and `rimzd`): `daemon_view`, `daemon_content`, `reload`, `remote_control`.
- `observability`, `agent_activity`, `lane`, `proc`, `osc`, `build_id`, `child_process`, `tui`, `testkit`.
- `blocker` (start preconditions), `update` and `uninstall` (install lifecycle), `packs/` (pack sources), `lsp/` (shared language servers), `mcp_tools` (the `rimz mcp serve` tool runner).
