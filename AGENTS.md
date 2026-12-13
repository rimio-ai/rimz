# AGENTS.md

> **Invariant.** RimZ routes attention: it surfaces which agent needs you and takes you straight to its pane, where you answer in the agent's own UI.

## How to read this contract

An **invariant** is a marked product promise, durability rule, or boundary enforced by `cargo xtask invariants`; change one deliberately, in its own commit, moving the doc and the gate together. Everything else is a default: depart when the work argues otherwise, and say why in the PR or hand-off. Where a description and the code disagree, follow the code and fix the file in the same change; where the code breaks an invariant, the code is wrong.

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
- **Trust is product behaviour.** Every repository-shipped input that can run a command or change what runs is a trust item hashed whole, guarded by `cargo xtask invariants` and the per-item coverage tests ([trust.md](./docs/internals/harness/trust.md)).
- **Official launches are recognized.** A provider's official program reads as its agent, whether the user starts it by hand in a room pane or RimZ starts it through its `rimz agents exec` wrapper, with a test per provider that proves it ([instances.md](./docs/internals/agents/instances.md#recognizing-a-hosted-cli)).
- **Security surfaces stay visible.** Per-item project trust review (status, the room-birth prompt, and inline grant offers show item states, diffs, and effective privilege before a grant, and `rimz trust grant` reports each granted item's prior state, diff, and privilege), notification handlers, hook install diffs, provider folder-trust grants, pack install summaries and update holds, and privacy settings are product behaviour, guarded for trust review by `cargo xtask invariants` and the privilege review tests ([trust.md](./docs/internals/harness/trust.md)).

## Engineering principles

The house style is explicit Rust ([rust-conventions.md](./docs/contributing/rust-conventions.md)).

- `unwrap`, `expect`, and panics belong in tests, build scripts, and provably impossible states.
- A refactor you noticed on the way becomes a note unless it blocks you.
- Update the [code map](#code-map) when modules move, [ARCHITECTURE.md](./ARCHITECTURE.md) when runtime shape changes, and [DESIGN.md](./DESIGN.md) only when an invariant changes.
- Leave [CHANGELOG.md](./CHANGELOG.md) untouched in a PR, except for moved-page link retargets ([docs/AGENTS.md](./docs/AGENTS.md)).
- Do not read `examples/` unless asked; it is sample user configuration, never authority on behaviour.
- Follow [docs/AGENTS.md](./docs/AGENTS.md) for any Markdown file, `AGENTS.md` included.

### Where knowledge lives

Each fact has one home, chosen in this order:

1. **Code and tests.** Carry a fact in a name, type, or constant. Pin traps with a failing test, and observed upstream wire behaviour with a recorded sample and a test named for its version.
2. **`docs/internals/`.** Hold only what code and tests cannot: why a design beat its alternatives, accepted gaps, and rules that span modules, anchored by path and symbol.
3. **`docs/externals/`.** Document upstream tool behaviour and protocol specs, pinned to a version and a source.

Write no comments in Rust source except doc comments that clap, the MCP catalog, or `rimz workflow types` render as user-facing text, a required one-line note naming why an impossible-state `unwrap`, `expect`, or panic cannot happen, a required `SAFETY:` note on `unsafe`, and `rimz-invariant` markers ([the comment check](./docs/contributing/gates.md#the-comment-check)). Routine changes apply this to added lines: in files covered by `.config/comment-cleanup/`, fix or delete an existing comment only when the change makes it false, and leave the rest for that area's [cleanup pass](./docs/contributing/refactor-program.md#full-rounds).

## Before a change

- **Rule on every writer and reader.** Before changing a predicate, guard, lookup, default, or field lifecycle, list every writer and reader (`rimz lsp refs`, `rimz lsp callers`) and decide what each does under the new rule ([edge cases](./docs/contributing/running-gates.md#tests-outside-the-change)).
- **Name what a guard protects before dropping it.** Before removing a condition, premise, or check, read why it exists (tests, `docs/internals/`, `git log -S '<condition>'`), state in the plan or hand-off what still protects that case, and delete branches left redundant around it.
- **Delete what a removed call served.** When removing a call or input read, delete orphaned callees (and their `refactor-target.toml` entries) and triggers that existed only for it; gate a test-only survivor to `#[cfg(test)]`, or move its tests to the replacement and delete it.
- **Sweep the sentences you made false.** After changing a rule, name, set, output, path, argv, or refusal, grep the old stems across `docs/`, `AGENTS.md`, comments, help text, tests, and `refactor-target.toml`, and fix or delete each hit before hand-off ([Sweeps](./docs/AGENTS.md#sweeps)).
- **Run the tests that name what you changed.** Grep `crates/rimz/src` and `crates/rimz/tests` for the changed field, command, or message, and run each matching module ([Tests outside the change](./docs/contributing/running-gates.md#tests-outside-the-change)).

## Testing

[gates.md](./docs/contributing/gates.md) defines the gate stack and the test profiles.

- While iterating, run `cargo xtask fmt --fix` (never bare `cargo fmt`), then `cargo xtask check`, then `cargo xtask lint`.
- Run `cargo xtask gate` before a PR or hand-off (with `RIMZ_XTASK_TIMEOUT=60m` on a cold or loaded tree). Escalate past it ([cross-check, journey, live, perf, externals, full CI](./docs/contributing/gates.md#past-gate)) when the change touches those surfaces, their fixtures, or shared infrastructure.
- Run one Cargo-family command at a time in a worktree; when another worktree's Cargo process holds the lock, start yours and let it queue.
- From a room shell, run tests only through `cargo xtask test` or `cargo xtask stress`, never bare `cargo test`, `cargo nextest run`, or a test binary (those resolve the shell's `RIMZ_HOME`/`HOME`/`XDG_*`).
- Run no stress batch, mass repeat, or parallel copies of a test unless the user asks or allows it: the host is shared.
- Stage new files with `git add -N` before `cargo xtask invariants` or a gate: the check reads tracked files only.
- Read [running-gates.md](./docs/contributing/running-gates.md) before running a gate from an agent tool sandbox, [rebasing](./docs/contributing/running-gates.md#rebasing), or selecting a test; [Writing a test](./docs/contributing/rust-conventions.md#writing-a-test) before writing or deleting a test; [flakes.md](./docs/contributing/flakes.md) before running the live tier, leaving a failure unfixed, or debugging a flake; and [probes.md](./docs/contributing/probes.md) before planning a real provider turn, building a probe, isolating a home, or running a branch binary against real state.

## Code map

Runtime shape and the single-binary rationale live in [ARCHITECTURE.md](./ARCHITECTURE.md); [docs/internals/](./docs/internals/README.md) maps each subsystem to its design page.

**Repository**: `crates/rimz/` (binary, library, benches, scenarios, embedded assets), `crates/rimz-presence-zellij/` (Zellij presence plugin), `docs/` (`docs/externals/` mirrors upstream), `xtask/` (task runner and gates), [`loops/`](./loops/README.md) (repository loop tasks), `examples/`, `ci/`, `docker/`, `scripts/`, `supply-chain/`.

**Subsystems** in `crates/rimz/src/`, each carrying its own `AGENTS.md` contract:

- `cli/`: command parsing, command catalog (`cli/catalog/`), subcommand `run(...)` handlers, shared `cli/render/` output.
- `agents/`: provider catalog, capability contracts, adapters, state rollup, spend/pricing, logins.
- `room/`: managed-room context, birth/reset/teardown lifecycle, health gating.
- `sandbox/`: Linux bubblewrap mount views, temp units, skill views, capability preflight.
- `harness/`: layout IR, profiles, teams, launch plans, supervised runs, workflows, loops, resume/hibernation, notes.
- `message/`: park-vs-live dispatch, live-pane send, turn reader, wakeups, synthetic cards.
- `store/`: durable store (snapshots, event log, hook ingress, message queue, run/workflow records, GC).
- `mux/`: Zellij/tmux seam (live snapshots, subprocess engine, reconciliation, recovery, focus, pane locks).
- `sidebar/`: data plane (presence ingestion, host production, projection fold, heavy-lane refresh).
- `sidebar_pane/`: native ratatui renderer (supervisor, session host, attach wire, pets).
- `remote/`: SSH grammar, reconnect policy, link health, `remote.toml`.
- `diag/`: diagnostic-only JSONL append surfaces.
- `config/`: machine settings, profile/team definitions, `rimz config` editing, templates.
- `mcp/`: `rimz mcp serve` server, tool catalog, wording.

**Top-level modules** in `crates/rimz/src/`:

- `launcher/`: launch orchestration, checkouts, session swaps/molt, agent stops, joins, recipient-miss recovery, workflow host and waits, loop task firing.
- `hook_drain`: per-workspace hook drainer, resident apply worker, and lifecycle frame processing.
- `launch_history`: machine-wide launch history, frecency ranking, and pins.
- `command_history`: machine-wide palette command history and frecency ranking.
- `disk`: atomic publish, paths, JSONL append, locks/leases, usage measurement.
- `address` (address grammar, pane binding, `agents list` selector), `workspace` (resolution, room identity pin), `web`, `worktree`, `forge` (PR state).
- `transcript`, `pane` (identity and classification), `pixel_wire` (kitty placeholder encoding), `sock`, `ids`, `trust`, `wakeup` (sidebar wire).
- `utils::{time, path, parallel, tokens, env}`, `fs_watch`, `theme`.
- Background views (`dashboard` and `rimzd`): `daemon_view`, `daemon_content`, `reload`, `remote_control`.
- `observability`, `agent_activity`, `lane`, `proc`, `osc`, `build_id`, `child_process`, `tui`, `testkit`.
- `blocker` (start preconditions), `update` and `uninstall` (install lifecycle), `packs/` (pack sources), `lsp/` (shared language servers), `mcp_tools` (`rimz mcp serve` tool runner).
