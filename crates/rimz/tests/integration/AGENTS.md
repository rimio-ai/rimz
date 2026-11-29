# Integration suite

Local contract for `crates/rimz/tests/integration/`, the crate's single integration-test binary. Extends [crates/rimz/AGENTS.md](../../AGENTS.md).

## Harness

- Pick the fixture by what the test drives: `common::Env` runs the `rimz` binary out of process under tempdir homes, and `common::Harness` opens a real in-process `rimz::Store` for direct API tests. Shared harness code goes in [`common/`](./common/mod.rs).
- **Invariant.** A test resolves workspace identity and paths under the fixture's home, never the ambient one: identity through `common::Env::resolve_workspace` (an explicit root through `WorkspaceResolver::resolve_under`), state paths through `StatePaths::for_project_root_under`, runtime paths through `RuntimePaths::for_state_under` as `common::Env::runtime_paths` does, and the diagnostics log through `rimz::diag::DiagSink::under(state.root, state.workspace_id, ..).log_path()`. `cargo xtask invariants` rejects ambient-home resolver entries, state and runtime path constructors, and the log's file name under the test tree. Fixture binaries, which inherit their caller's pinned home, may use id-only constructors.
- Every builder that runs `rimz` or creates a mux server scrubs the ambient session environment (`common::ScrubSessionEnvExt`), so a variable a test needs is set on its command after the builder, never on the test process.

## Before a test

Before writing or debugging one of these, read the section linked beside it. A test written without it passes for the wrong reason or flakes under load.

- A new suite: [Integration tests](../../../../docs/contributing/rust-conventions.md#integration-tests).
- A fixture struct taken apart, a `rimz` child started outside `Env::rimz`, a command that calls `env_clear()`, a faked external seam, a port handed to a child, a child's stdin, the reaper's marker read straight after `spawn`, an id-only command on a fresh `Env`, files ordered by mtime, a write or read made to fail, the browser suite, or an `examples/` fake host: [Fixtures and their processes](../../../../docs/contributing/integration-tests.md#fixtures-and-their-processes).
- A variable the scrub removes or sets, a child that must reach another room, a new reader of host state, or proof that a run leaves provider accounts alone: [The session-env scrub](../../../../docs/contributing/integration-tests.md#the-session-env-scrub).
- A wait or deadline, a PTY or pipe read, a negative assertion on a client's stream, a kill after a readiness poll, an assertion added to an existing test, or a fix to one test race: [Waits and reads](../../../../docs/contributing/integration-tests.md#waits-and-reads).
- A launched provider or its stand-in, a command that detects a provider, a rival agent in a lane, the wrapper pane's root process, or a pane closed in a managed worktree: [Launches and provider stand-ins](../../../../docs/contributing/integration-tests.md#launches-and-provider-stand-ins).
- A hook feed, a queued message's delivery, a send's compaction line, or a hook drainer's election or idle exit: [Hooks and message delivery](../../../../docs/contributing/integration-tests.md#hooks-and-message-delivery).
- A stop that must report stopped: [Stops](../../../../docs/contributing/integration-tests.md#stops).
- A loop task's fire, tick, or signal, or a `loop show`, `loop list`, or `loop logs` read: [Loop tests](../../../../docs/contributing/integration-tests.md#loop-tests).
- `zellij-trace` or another fake multiplexer, a sidebar heartbeat, a `ZellijNamespace` server, or a supervised attach: [Multiplexer doubles and heartbeats](../../../../docs/contributing/integration-tests.md#multiplexer-doubles-and-heartbeats).
- A signal sent to a shell script, or a SIGSTOPped process tree: [Signals and stopped processes](../../../../docs/contributing/integration-tests.md#signals-and-stopped-processes).
- A second build, `RIMZ_BIN`, or a wrapper around `rimz`: [Builds and wrapped binaries](../../../../docs/contributing/integration-tests.md#builds-and-wrapped-binaries).
- A `RIMZ_TEST_*` duration override: [Duration overrides](../../../../docs/contributing/integration-tests.md#duration-overrides).
- A test that needs a host capability (a multiplexer, `node`, a browser, bubblewrap): [Host capabilities](../../../../docs/contributing/integration-tests.md#host-capabilities).
- A `backend::` or `journey::` test, a shared live fixture helper, or a change to `Env::rimz_at`, `Env::pin_pty_command`, or `ScrubSessionEnvExt::scrub_session_env`: [Live backend and journey tests](../../../../docs/contributing/integration-tests.md#live-backend-and-journey-tests).
- A `cargo xtask stress` batch the user allowed: [Stress batches](../../../../docs/contributing/flakes.md#stress-batches).
- A race to prove, or a hold or probe to place in its window: [Forcing a race](../../../../docs/contributing/flakes.md#forcing-a-race).
- A CI-only failure or a nextest `FLAKY` result: [Reading CI evidence](../../../../docs/contributing/flakes.md#reading-ci-evidence).
- A slow or idle command, or a rebirth that resumed no agent: [Tracing a slow or idle command](../../../../docs/contributing/flakes.md#tracing-a-slow-or-idle-command).
