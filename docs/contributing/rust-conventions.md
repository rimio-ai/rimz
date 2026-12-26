# Rust conventions

The shape every module in `crates/rimz` follows: the CLI, output, errors, identifiers, state, durable writes, long-lived processes, clocks, tests, and the dependency budget. Pick the closest existing module before inventing one: the team values consistency over novelty. Read the root [AGENTS.md](../../AGENTS.md) first, and [ARCHITECTURE.md](../../ARCHITECTURE.md) for where the modules live. The gates that enforce these conventions are in [gates.md](./gates.md), and the toolchain, CI, and release packaging are in [build-and-ci.md](./build-and-ci.md).

A path joined onto a room's state or runtime root is built only in `disk/paths.rs`, through the lifetime-class path API. Outside tests, `cargo xtask invariants` rejects a `.root.join(`, `.runtime_root.join(`, or `.rimz_root.join(` anywhere else. A module may join a file name onto a class directory that API returned. Provider trees, host skill directories, and sandbox mount views are not room roots.

A new user-facing on/off environment variable is read through `crates/rimz/src/utils/env.rs::flag_enabled` so `VAR=0` and `VAR=false` read as off, never by a bare presence check (`var_os(..).is_some()`), which suits markers another program sets, such as `TMUX` and `ZELLIJ`. A lexical containment check runs `strip_prefix(root)` on the output of `crates/rimz/src/utils/path.rs::normalize_path_lexical`, never on its input, and a caller that needs an absolute path absolutizes first and refuses an empty result.

## CLI shape

The CLI is parsed with `clap` derive. Shared option groups are their own structs, embedded with `#[clap(flatten)]` so each subcommand inherits them without restating fields.

```rust
#[derive(Debug, clap::Parser)]
#[command(
    author, version,
    bin_name = "rimz",
    about = "One room per project for agents, scripts, and humans.",
)]
struct Cli {
    #[clap(flatten)] global: GlobalFlags,
    #[clap(flatten)] attach: AttachFlags,
    #[command(subcommand)] subcommand: Option<Subcmd>,
}
```

- The [CLI layer contract](../../crates/rimz/src/cli/AGENTS.md) draws the boundary between handlers and library-owned workflows.
- The bare `rimz` default action targets `.`. Path-taking launch stays on `rimz start [PATH]`, so a mistyped subcommand reaches clap as an unknown command.
- `bin_name = "rimz"` keeps help text stable when the executable is invoked through a platform-specific path.
- Subcommands are a flat `enum Subcmd { ... }`, with `#[clap(visible_alias = "<short>")]` for shorthand and `#[clap(hide = true)]` for hooks-only or internal subcommands.
- A clap `value_parser` refusal quotes the whole rejected value and prints only the error's own text, not its source. Parse a value that can be large or whose cause matters (a JSON payload, a file's text) in the command, and refuse with `cli::usage::UsageError` so the exit code stays 2.
- A refusal moved to an earlier or later stage of a command keeps its exit code and stderr prefix. A `?` at the new stage can skip the old stage's mapping (`-p` and `--stay false` launches exit 2 with `rimz: ` through `crates/rimz/src/cli/agents_cmd/mod.rs::exit_print_usage_error`), so pin both with an integration test in `crates/rimz/tests/integration/` that runs the binary.
- A free-text positional (a note, text, prompt, instruction, or message body) never sets `allow_hyphen_values = true`, so a mistyped or unknown flag fails in clap with exit 2 instead of landing in the text slot. Its reference page names `--` (after all flags) as the escape for text starting with `-`. Commands that reserve `--` for provider passthrough (`#[arg(last = true)]`, agent and subagent launches) instead provide `--prompt <TEXT>` with `allow_hyphen_values = true` and rewrite clap's stock `-- <arg>` tip to a fixed tip naming `--prompt <TEXT>` (`crates/rimz/src/cli/mod.rs::try_parse_cli_matches_from`). An explicit `--flag <VALUE>` may keep `allow_hyphen_values = true` because the flag name already commits the next token to its value; `rimz submit` keeps it for negative JSON numbers because `crates/rimz/src/cli/submit.rs::run` refuses non-JSON before calling `crates/rimz/src/harness/call.rs::submit`.
- A flag removed from a command whose replacement text is still owed (for example stored bookings carrying `--from-pr` or `--from-pr=N`, or team launches carrying `--resume`) is declared as a hidden clap argument (`hide = true`, `num_args = 0..=1`, `default_missing_value = ""`) with `clap::builder::UnknownArgumentValueParser::suggest(...)`, so clap itself refuses every spelling with exit 2 and the replacement text.
- A doc comment on an `Args` struct prints in the `--help` of every subcommand that flattens it, since clap derive applies it to the command it is flattened into. When those verbs take different input, set the help per verb and assert it per verb.
- A mode that refuses flags another mode accepts first lists every clap constraint on those flags (`rg -n 'requires|conflicts_with|required_unless' <the Args file>`). Clap checks `requires` and `conflicts_with` before the mode's own check runs, so the user gets exit 2 and a fix that is wrong for the mode.
- A flag that drops `requires = "<flag>"` so that a second mode can take it also loses the conflicts `<flag>` carried, since clap refused those pairs through the `requires`. Give the flag each of those `conflicts_with` entries, and pin each pair in the parse tests.
- A command that starts refusing or asking where it proceeded, or a flag renamed or removed, is read against its scripted callers in `loops/`, `xtask/src`, `scripts/`, `.github`, and the integration tests: they run with no terminal and take the refusal path, while a test that pins only the argv still passes. It is read the same way against the code under `crates/rimz/src` that writes a command's argv: stored launch tails (`crates/rimz/src/mcp_tools/schedule.rs::launch`, replayed by `crates/rimz/src/harness/schedule.rs::TaskLaunch::argv`), the palette (`crates/rimz/src/cli/palette/launch.rs::launch_args_for_combination`), and printed copy-paste commands (`crates/rimz/src/launcher/worktree_entry.rs::relaunch_commands`). A removed flag's replacement (the command its refusal or the docs point to) is read the same way: run it with no terminal, as an agent-started caller and an MCP tool would, before the flag goes.

## Stdout and tracing

Stdout is the protocol surface. The workspace `Cargo.toml` holds the lint wall once: `[workspace.lints.clippy]` denies `print_stdout` and `print_stderr` in every crate, and `[workspace.lints.rust]` denies `unsafe_code`. Both binary crate roots restate the stdout rule as `#![deny(clippy::print_stdout)]`. Four unsafe sites are admitted, each under `#[expect(unsafe_code, reason = "...")]`: the exported jemalloc configuration in `crates/rimz/src/main.rs`, the counting allocator in `crates/rimz/benches/fleet.rs`, which only the fleet bench links and which gives the scale gate its deterministic allocation counts, the `setsid` before exec in `crates/rimz/src/child_process.rs::new_session`, which keeps Antigravity's usage read and shell watchers off the caller's terminal, and the capped allocator in `crates/rimz/src/harness/workflow_script/heap.rs`, which records a workflow script's refused allocation where the script cannot catch it. A new unsafe site is a design decision.

A `println!` site is legal only under `#[expect(clippy::print_stdout, reason = "...")]`, and only when its stdout is one of:

- a `--json` event stream or the final user-facing message of a command;
- a single scripting value (`message` ids, launched agent names);
- the agent-native decision channel: `rimz hooks <agent> ...` stdout is parsed by the agent ([Hook stdout is the decision channel](../internals/agents/adapter.md#hook-stdout-is-the-decision-channel));
- the `doctor` multi-section diagnostic, a bespoke layout that moves to `render` opportunistically.

Human-facing tables, key/value blocks, and listings render through the shared `cli/render` layer. `render::out()` returns an `anstream::AutoStream` over stdout that strips ANSI when output is piped or color is disabled (`NO_COLOR`/`CLICOLOR`, or `--color never`), so `--json` and snapshot output stay byte-clean. It writes through `writeln!`, so it needs no `#[expect]` site. Agent prose reaches a human through `render::prose::Prose`, which renders markdown on a styled stdout and raw text when piped; a one-line preview stays a snippet.

A read command that prints a table, card, or listing also takes `--json` and emits a machine-readable document ([Output for scripts](../reference/cli.md#output-for-scripts)).

Text a repository or a pack supplies (a config key, a name, a path, a message) goes through `crate::packs::one_line` before it reaches a terminal, or through a form built on `crate::packs::breaks_line`, such as the dotted key `config::project_file` renders. `render::out()` passes escapes through when stdout is a terminal with color on, and project config is read before trust, so a raw key from an untrusted clone could rewrite the user's terminal.

Colors come from `render::palette`, which lazily resolves the machine's scheme, slot overrides, depth, and provider styles through the shared theme core. State tones resolve once in `render::status`, keyed on typed status values rather than rendered strings. Provider names and handles take their tone from `palette::identity`. Provider identity, state, hierarchy, and quantities follow the [interface language](../internals/theme.md#interface-language). Raw protocol surfaces stay theme-independent.

All other output flows through `tracing` to stderr:

```rust
const DEFAULT_LOG_FILTER: &str = "warn";

fn stderr_env_filter() -> tracing_subscriber::EnvFilter {
    EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(DEFAULT_LOG_FILTER))
        .unwrap_or_else(|_| EnvFilter::new("warn"))
}
```

The default filter prints warnings and errors; `RUST_LOG` opts into more. Terminal UI binaries default to `off` so logs do not corrupt the pane, and still honor `RUST_LOG`. Subscribers are installed once at the binary entry, never in library code. Span fields populated downstream are pre-allocated with `tracing::field::Empty`:

```rust
let span = tracing::info_span!(
    "rimz.message.deliver",
    workspace.id = field::Empty,
    message.id = field::Empty,
);
```

## Error types

One `thiserror` enum per module, named after the failure mode it represents rather than with a generic `*Error` suffix:

```rust
#[derive(Debug, thiserror::Error)]
pub enum EventLogErr {
    #[error("torn record at offset {offset}: {reason}")]
    TornRecord { offset: u64, reason: String },
    #[error("frame length mismatch: claimed {claimed}, available {available}")]
    FrameLength { claimed: u64, available: u64 },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, EventLogErr>;
```

The `Result<T>` alias lives next to the enum it shadows. Predicates like `is_recoverable()` or `is_retryable()` go on the enum, not at call sites. `#[from]` covers plain system-error conversions; structured context is kept as fields on the variant. A variant whose message is its inner error's message keeps `#[error(transparent)]`: `#[error("{0}")]` with the inner error as its source puts the same text on the cause chain twice, and `{:#}` prints both. Code that must find the inner type downcasts each wrapper, as `crates/rimz/src/cli/render/harness_refusal.rs::find_refusal` does.

`anyhow` is allowed only at the binary boundary: `crates/rimz/src/main.rs`, the private `cli/` module tree, and `xtask/`. Library modules return their own typed `Result`.

Keep a field required when only tests need to omit it: give the tests a constructor helper instead of adding a production default, which would hide a missing value behind shipped defaults.

Never order by a fallible parse with `.ok()` as the key: `None` sorts below every `Some`, so a value that fails to parse silently loses. Reject the value where it enters, as `crates/rimz/src/agents/samples/mod.rs::validate_sample` does for sample versions, and order by the parsed value.

## Identifier newtypes

Every identifier that travels through the schema, the store, or the wakeup socket is a newtype, so no bare `String` or `Uuid` flows through a public API.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(Uuid);

impl RequestId {
    pub fn new() -> Self { Self(Uuid::now_v7()) }
}

impl std::fmt::Display for RequestId { /* ... */ }
impl std::str::FromStr for RequestId { /* ... */ }
impl Serialize for RequestId { /* writes as a string */ }
impl<'de> Deserialize<'de> for RequestId { /* parses from a string */ }
```

- The inner value is never `pub`; `pub(crate)` only when the same crate needs the unwrapped form for an FFI seam.
- Identifiers RimZ mints (`RunId`, `EventId`, `SidebarInstanceId`, and other internal correlation IDs) are UUIDv7, so files named after an ID sort chronologically without an index.
- Identifiers derived from external truth keep their natural shape (`WorkspaceId` is `ws_` plus the first 24 hex characters of the SHA-256 of the canonical `project_root`; `PaneId` is `"<mux>:<raw_pane_id>"` per [multiplexers.md](../internals/multiplexers.md)) and still go through a newtype and a parser, never assembled inline.

## State machines as types

Lifecycle states are enums with predicate methods, never booleans where a discriminated state would do.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus { Queued, Claimed, Sent, Delivered, TimedOut, /* … */ }

impl MessageStatus {
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Claimed)
    }
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Claimed | Self::Sent)
    }
}
```

The enum carries the vocabulary and the store boundary carries the rule: the lifecycle rules in [messaging.md](../internals/harness/messaging.md) (record first, claim before send, terminal is final) live in `store/writer/queue.rs`, not in the status enum. `AgentStatus`, `PermissionPosture`, gates, and delivery outcomes take the same shape.

## Durable-state handle pattern

A short-lived CLI invocation reaches durable state through a `Clone`able handle holding `Arc<Inner>`, whose public methods each take the workspace lock for their critical section and do the file work directly. The workspace lock serializes across processes, and with one writer process per workspace at a time an in-process actor would add nothing.

```rust
#[derive(Clone, Debug)]
pub struct Store {
    inner: Arc<StoreInner>,
}

impl Store {
    #[must_use = "durability barrier; check the result"]
    pub fn queue_message(&self, message: &MessageRecord, session_name: &str) -> Result<()> {
        {
            let _guard = lock::WorkspaceLock::acquire(&self.inner.paths.workspace_lock)?;
            message::write_queue(&self.inner.paths.messages_dir, /* messages */)?;
            event_log::append(&self.inner.paths.events_log, /* envelope */)?;
            snapshot::rebuild(&self.inner.paths)?;
        }
        self.wake_sidebars_best_effort();
        Ok(())
    }
}
```

- Public methods return `Result<...>` and take the workspace lock for their critical section.
- Best-effort wakeups (sidebar fanout, the run-socket datagram) fire after the lock drops, so the store commit lands before any notification.
- The handle is `Clone` through `Arc<Inner>`, cheap to pass into spawned tasks.
- Durability barriers carry `#[must_use = "durability barrier; check the result"]` so a dropped `Err(Fsync(...))` is a compile-time warning rather than silent data loss.

The actor shape is for a long-lived process with concurrent in-process writers, which RimZ does not have (a watcher daemon or a scheduler host would be one): `tokio::mpsc` for commands, a `oneshot::Sender` per durability barrier, and a terminal-failure cell behind `Arc<Mutex<Option<Arc<Err>>>>` so later callers learn why the actor died.

## Long-lived processes

A process that outlives one command (the sidebar host, `stats --refresh`, the Codex broker, `lsp serve`, the exec wrapper, supervisors, and followers) keeps its thread count and its memory bounded:

- It reuses one named worker and does not call `thread::spawn` in a loop or per event. The LSP broker's listener (`lsp/broker/socket.rs`) is an exception: it gives each accepted connection a thread.
- One shape of fan-out is admitted: work split per pass across a constant worker cap, run under `thread::scope`, and joined before the pass returns. No thread outlives the pass, and the count never grows with the input. `bounded_map` in `utils/parallel.rs` is that helper for independent fan-out. A persistent pool would need `'static` jobs and would clone what the scoped form borrows.
- Every collection the process holds across iterations carries a bound or an eviction rule stated beside it.
- A deadline built from a configured or user-supplied duration uses `Instant::checked_add` and falls back to waiting without a deadline. `Instant + Duration` panics on overflow, which kills the worker.
- Where a measurement counts work by thread name, shared workers start from a thread named for them. On Linux a thread spawned without `thread::Builder::name` takes its creator's name (`/proc/<pid>/task/<tid>/comm`). The sidebar host's room lanes start from `rimz-plane` for this reason, and never from the first `rimz-attach` thread.

A reader that checks a cached value against a generation the writer stores after publishing the value reloads only when the stored generation is ahead of its cache (`>`), never when the two differ: between the writer's two stores the cache can already hold the newer value, and an inequality check then reloads it on every call. The sidebar host's per-pane views-record cache (`ViewAccess::record` in `sidebar_pane/app/loop_state/shared.rs`) is such a reader. A test of one leaves the value a generation ahead of the stored generation and counts the reloads.

Reuse workers and bound retained state rather than relying on allocator tuning. On Linux x86-64 and aarch64, glibc and musl builds alike select jemalloc for Rust and C allocations in `crates/rimz/src/main.rs`, with immediate dirty-page decay (`dirty_decay_ms:0`), extents kept off transparent huge pages (`thp:never`), and defaults otherwise. Other targets and a [heap-profiling build](../internals/profiling.md#heap-profiling-build) keep their platform allocator. Base metadata can still use huge pages under THP `always`, an accepted cost the [allocator measurements](../internals/performance.md#anti-patterns) record.

## Timestamps and clocks

These rules hold for any change that stamps, compares, or waits on a time.

- Read Unix-millisecond wall time through `crates/rimz/src/utils/time.rs::unix_now_ms`, which unit tests pin per thread with `crates/rimz/src/utils/time.rs::pin_clock`.
- **Prove timing at the consumer.** That the producer emitted, or that a timestamp is fresh, is not evidence that the consumer saw it in time.
- A stamp another rule compares with is taken at the instant that rule means, and keyed on the state that rule reads: a stamp set on a raw status misses the rows a consumer partitions by their displayed status (a clean turn end parked on background work is raw running and displays as success).
- A floor that must expire with an existing cadence takes that cadence's own stamp, passed in, not a fresh `now()` after the pass's work, or it outlasts the cadence and skips the next due pass.
- A freshness stamp checked against later triggers is taken before the request it covers, or a trigger that lands during the request is absorbed.
- A rule that orders two stamps names the clock each was taken on. Stamps from different clocks (a producer's pass time against a provider's own update time) cannot be ordered against each other to say which fact was observed later: have the later write settle the question at the write, or compare each stamp with the time its own source was read.
- A fix that changes which clock stamps a value audits every comparison against that value for its behaviour at ties, since a stamp that used to trail another may now equal it.
- A move onto an injected clock keeps every read that followed a lock, I/O, or spawn after that work, and converts between clocks at the present, never at construction.
- A state a polling consumer reads stays published for at least one of that consumer's read intervals (its backstop tick plus one pass); a design that withdraws such a state names that interval beside the rule that withdraws it.
- A state that changes with time alone reaches a reader sleeping on a stored retry time only if that time is computed from the change's instant.
- A change that moves a record's deadline lists every consumer that enforces it (`rimz lsp refs` on the field, plus any caller that keeps its own clock from a `--timeout` flag) and every input the new value is computed from: a message unpark once rearmed a run's `deadline_at` while the foreground waiter still timed the run out by its own clock.
- A test that stamps data with the wall clock and asserts it falls inside a day-aligned window (Today, a calendar week) races the window boundary against the code's own clock read: assert on a window wider than the test's run, or pick a fixed zone hours from its local midnight.
- A change that bounds a reader by a window relative to now finds the tests that write its records with fixed timestamps and makes each one now-relative, or gives the reader an explicit floor.
- Work placed between a decision and the action it gates makes the decision stale, so read it again after the work.
- A cached answer reused while a key is unchanged keys its reuse on every input the answer reads, configuration included. When an input can change and return to an earlier value within the TTL, key the map by the stable identity and store the input stamp in the cached entry, replacing the entry on mismatch so a revisited state never reuses an older reading.

## Atomic writes

Write shapes in `disk/atomic.rs` cover durable state and cache writes:

- `write_temp_then_rename(path, value)` (JSON, such as workspace records and the rotation carryover) and `write_bytes_atomically(path, bytes)` (pre-serialized bytes, such as project trust grants outside `crates/rimz/src/agents/`; provider hook installs, settings, and folder-trust writes under `crates/rimz/src/agents/` route through `crates/rimz/src/agents/provider_file.rs`, enforced by `xtask/src/invariants.rs::ensure_provider_files_follow_symlinks`) for cold-path durable state; `write_temp_then_rename_cache` (rename-atomic, no fsync) for liveness files and rebuilt-on-next-read caches.
- `publish_staged_no_replace(staged, destination)` for already-synced files or directories. It refuses any existing destination entry and syncs the destination's parent after publication.
- `publish_staged_replace(staged, destination)` for a complete staged file. It syncs the file, replaces the destination by rename, then syncs the parent; immutable price-table readers keep their old inode until they reopen.
- `append_record_bytes(path, line) -> Result<()>` for the event log: one `write()` per record and no fsync, since appended frames become durable through the write tail's debounced group fdatasync and rotation's pre-rename sync. The frame encoding lives beside its decoder in `store/event_log/frame.rs`.

These primitives live next to the durability contract they enforce. No module hand-rolls its own temp-file dance, and every fsync syscall lives in `disk/atomic.rs` (`cargo xtask invariants`), counted through its `testkit` seam so the performance tier can assert fsync budgets from the integration binary. See [store.md](../internals/store.md) for the frame format, torn-record recovery, and rotation rules.

## Tests

`cargo xtask test` runs the suite through nextest ([the test runner](./running-gates.md#the-test-runner)). The profile a test runs in and the environment it gets are in [gates.md](./gates.md#test-profiles).

Each kind of test has its own rules.

### Unit tests

- A unit test lives in `#[cfg(test)] mod tests` in the module under test and covers pure logic: state-machine transitions, parser shapes, schema round-trips.
- By default it uses no filesystem, network, or subprocess. A tree's `AGENTS.md` names an exception: the sidebar's launch tests use isolated tempdirs for heartbeat files.
- The module is inline by default. Past 500 lines the whole module moves to a sibling file (`#[cfg(test)] mod tests;` plus `view/tests.rs`) with the same module path and private access. `cargo xtask invariants` enforces the cap.
- Make the move in the same change when an edit leaves the inline module within about 20 lines of the cap. A module's unit tests live in one place, inline or sibling.
- A sibling `tests.rs` that grows splits into nested modules by concern, then into a `tests/` directory module. It never returns tests to the source file.
- An outgrown unit-test module is a prompt to check whether the weight belongs in a domain module or the integration tier.

### Integration tests

- The crate has one integration binary at `crates/rimz/tests/integration/main.rs`. Each suite is a module (`mod hooks;`), and related suites group under a subdirectory module (`mod backend;` over `backend/tmux/` and `backend/zellij/`).
- The tests use real subprocesses, real temp directories under `tempfile::TempDir`, and real store files.
- Spawn `rimz` through the `Env` harness in `crates/rimz/tests/integration/common/`, which builds a `std::process::Command` on the built binary.
- A new suite lands where its tier says, not beside a similar-looking file: `store/` durability and CAS, `backend/` live-mux parity and the real-browser web suite (`backend/web/`), `examples/` the RimZ-authored in-process scripts under their real interpreter (the Pi extension, the OpenCode plugin), `journey/` rendered user flows, `performance/` bounded resource use.
- Local rules are in the [suite contract](../../crates/rimz/tests/integration/AGENTS.md).

### Performance gates

- Integration tests under `crates/rimz/tests/integration/performance/` assert deterministic work bounds, not timing.
- Counters live at the funnel they measure: fsyncs in `disk::atomic::testkit`, event-log bytes in `store::event_log::testkit`, and hot-path subprocess attempts in `proc::testkit`.
- A test that pins one durability barrier through the fsync counter measures a call that performs no other barrier (no file or directory creation, no rename), asserts the exact delta, and is proved by deleting the barrier and seeing it fail.
- Reset a work counter (`crates/rimz/src/testkit/host_pass.rs::Counters::reset`) only while the measured work is quiescent; read deltas from a thread that is still running.
- The crate-level `testkit` feature exposes test seams to tests and benches: synthetic fleet builders, counter readers, and rendezvous points for subprocess tests. Shipped artifacts do not enable it.
- Unit tests under the binary (`crates/rimz/src/cli/`) build against the library without `cfg(test)`: they reach only `pub` items, so a fixture they share with library tests is a `pub` function in `rimz::testkit`, never a `#[cfg(test)]` helper.
- Nothing has to pass `--features testkit` by hand. `crates/rimz/Cargo.toml` carries a self dev-dependency (`rimz = { path = ".", features = ["testkit"] }`), so any build that pulls dev-dependencies resolves the feature on: `cargo check --tests`, `cargo nextest`, `cargo bench`, and the crate graph rust-analyzer builds from `cargo metadata`. `cargo build`, the shipped binary, and the install-host lint passes never see it.

### Performance benches

- `crates/rimz/benches/` holds divan benchmarks, including explicit regression ceilings that fail `cargo xtask perf`.
- They measure wall-clock and allocation figures over synthetic stores, pane frames, and sidecars, never real agents. `hook_stop_budget` is the exception when `RIMZ_HOOK_BUDGET_HOME` names a home for it to copy.
- CI does not run the benches.

### Snapshot tests

- Use `insta::assert_snapshot!` for every protocol stdout (CLI, hook, `--json` events), failure shapes included.
- For a clap command or flag change, include `cargo xtask test --name cli_surface_is_stable` in the focused pass. A new or renamed `rimz agents` subcommand, hidden ones included, also joins the non-launch verbs of `crates/rimz/src/pane.rs::command_is_launch_chrome`; run `cargo xtask test -E 'test(/cli_surface_is_stable|launch_chrome/)'`.
- For a changed one-line doc on a top-level command (its `Subcmd` variant in `crates/rimz/src/cli/mod.rs`), include `cargo xtask test --name top_level_command_lines_fit_eighty_column_help`: it caps each line of the grouped help at 80 columns.
- For a changed one-line doc on any subcommand, include `cargo xtask test --name cli::palette::tests::snapshots::fixture_buffer_snapshots`: the palette's command fixtures filter and count commands by that text, so a reworded doc can add or drop a snapshot row.
- Normalize UUIDs, timestamps, absolute paths, and other transient identifiers at the assertion boundary before the snapshot. Snapshot churn from a transient ID is a bug in the test helper, fixed in its normalization.
- A shared helper is for normalization that several suites need.
- Sidebar render tests draw through a `vt100::Parser`-backed ratatui backend and snapshot the screen contents, never widget internals.
- `INSTA_UPDATE=new` writes an `assertion_line:` header into each `.snap.new`. Accept with `cargo insta accept`, or strip the header before you commit a hand-moved `.snap.new`. Where `cargo insta accept` cannot fetch metadata (a sandboxed shell without network), `INSTA_UPDATE=always cargo xtask test --name <test>` rewrites the `.snap` in place with no such header.

### Property tests

Use `proptest` for parsers (TOML override values, agent payloads, framing), serializers (round-trip schema types), and state-machine transitions (no path leaves a final state).

### Writing a test

- A provider stub that stays alive answers informational probes such as `--version` at once; a stub that sleeps through one spends the launch's startup deadline before the provider is spawned, and the failure appears only under full-suite load.
- A unit test does not wait out a production command deadline (`LIST_SESSIONS_TIMEOUT`, `COMMAND_TIMEOUT` in `crates/rimz/src/mux/command.rs`): when the path behind a deadline matters, the test reaches it through a shorter bound it passes in, or through a cheaper failure such as a missing binary.
- Do not branch production code on `cfg!(test)` to pick a dependency. Inject the dependency (a `Host` trait) and let tests pass the fake.
- When a change adds a verdict, marker, or timer to an existing state machine, enumerate how the new input interacts with each existing one and test the plausible simultaneous cases, at minimum a structural and a geometry change arriving together, and a pending classification against every backstop and retry path. Single-input tests pass on a machine whose bugs all live in the combined states.
- A test of a polling consumer holds each state the consumer must observe open for at least three poll intervals: a state that opens and closes between two polls is never seen, and the test then passes on the broken build.
- The negative control for a regression test is the fix commit's files checked out from its parent, run several times when the test is timing-based, never a hand-made mutant of the fixed code.
- A test of a bounded retry or poll includes a case that succeeds only after several retries and a case asserting that giving up waits at least the bound. Besides the parent-tree negative control, run these cases once against the loop cut down to a single retry: one of them must fail, or the tests do not pin the loop over the simpler design.
- A test of a timing floor or rate limit queues the inputs it means to merge before the worker can wake (sent from inside the cycle, or held behind a barrier) instead of racing a sleep against the floor; it asserts a delay's lower bound against the floor and its upper bound against the floor plus generous slack.
- A test that a call forces a throttled write removes the output and marks the throttle fresh right before that call, then asserts that the output is back. It does not assert that an earlier setup call skipped the write: a stall longer than the throttle's interval lets that write through and fails correct code.
- A table test that must be shown red first collects every case's result and asserts the whole vector in one `assert_eq!`, so one failing run shows each case.
- A table test whose cases write durable state (a queued message, a store row) gives each case a fresh fixture: a case that runs on an earlier case's state can pass for that state's reason, not its own.
- A test that one of several calls records nothing asserts the record right after that call. The total after all of them also fits a record made by the wrong call.
- A test that reads a file through a parse cache more than once writes each case to a fresh path or replaces the file atomically: `FileStamp` in `crates/rimz/src/disk/parse_cache.rs` compares length, mtime, device, and inode, so a same-length rewrite in place within one mtime tick returns the earlier case's parse.
- A unit test that writes under the machine home (`MachineConfig::config_path()`, `disk::paths::rimz_home()`) re-runs itself in a child process with `RIMZ_UNIT_TEST_RIMZ_HOME` set to a tempdir, as `legacy_only_config_refuses_inheritance_but_allows_a_default_pin` in `crates/rimz/src/agents/login/tests.rs` does: every unit test of a run shares the sandbox's home, and `utils::env::with_frame` does not move it.
- A test that a buffer is reused across passes grows or marks the buffer between the passes it compares, then asserts the later pass kept the grown capacity and dropped the marks: two identical passes bring a fresh buffer to the same capacity, and an uncleared one to the same length when entries merge by key. `refresh_state_reuses_pass_steps_buffer` in `crates/rimz/src/sidebar/refresh/mod.rs` is the shape.
- A test that loops over a flag or mode asserts, in at least one case per value, something only that value produces (the input the flag gates is non-empty, or the filtered set differs): a loop whose iterations receive the same input passes with the flag ignored.
- A test that asserts on a value it captured from a run (an error string, a child's output, a pid parsed from either) prints that value in the assertion's message: a flake under load fails once, in a log nobody can rerun, and a bare `assert!(error.contains(..))` or `.expect(..)` leaves its cause to inference. An assertion on an event count prints the events on failure: a CI failure that names no writer cannot be traced afterwards.
- A test of a refusal or error message asserts the full reason text after the fixed prefix, plus the absence of any wrong-cause wording a shared error type could supply; a substring match passes a message that names the wrong cause.
- A test of a message that promises a later effect (stays pending, will retry, runs later) asserts the persisted state that delivers the effect, not the wording alone.
- A negative substring assertion over command output names the exact token it rules out (the `<- leader` mark, not the word `leader`) and uses a fixture name no output word can contain (`skip-bare`, not `one`): an absolute path or a minted handle in the output can hold any bare word.
- A test or bench that scans `/proc/<pid>/task` skips a task that exited mid-scan on ESRCH as well as on `NotFound`: a task gone after `read_dir` lists it reads as ENOENT, but one gone after its file opens fails the read with ESRCH, which matches no stable `io::ErrorKind`, so the check reads `raw_os_error()`.
- A test that a killed orphan is gone gives the orphan the write end of a pipe or FIFO and waits, with a limit, for end of file. Polling `kill(pid, 0)` for ESRCH waits on whoever adopted the orphan to reap it, so it times out under a PID 1 or subreaper that does not. `clean_exit_still_kills_workers_in_the_helper_group` in `crates/rimz/src/agents/adapters/opencode/session_step/tests.rs` is the shape.
- A test stamps lifecycle events it reads back through `Store::snapshot()` near now, and other store fixtures at a fixed epoch: the snapshot reaps pidless rows idle past three hours.
- A view or projection test that sets two or more related fold-written fields by hand (turn clocks, ping stamps, a prior-turn carry) names the fold test that produces that shape, or adds one: a shape the fold never writes proves nothing about the rule.
- A store test that needs distinct same-name cards sets `parent_agent_id` and `launch.launch_depth` on each observation, or adoption folds them into one row ([Agents, sessions, and epochs](../internals/agents/instances.md#agents-sessions-and-epochs)).
- A test that forges a replacement's size or mtime to prove an identity check sees the inode change holds each replaced file open: ext4 hands a freed inode to the next file at once, while the dev host's ZFS does not, so the test passes locally and fails in CI.
- A test that needs a winner that `read_dir` does not list first adds fresh entries until the order fits (bounded, then asserts the precondition), and never removes entries down to a floor: ZFS and ext4 with `dir_index` list a directory in name-hash order, which changes with each run's temp names.
- To make a read or write fail for every uid, build the failure from the entry kind at the path. CI runs tests as root (`ci/Dockerfile` sets no `USER`), so a permission fixture (`chmod`, read-only) denies nothing there. Put a directory where code reads, writes, or renames over a file (`EISDIR`). Put a file where code lists or creates entries under a directory (`ENOTDIR`). Do not return early when running as root: a unit test has no skip report, so CI shows it passing with nothing proved. CI cannot test a case that only a permission error can build and that root cannot produce.
- A test that lowers a process resource limit (`setrlimit` on `RLIMIT_NOFILE` or `RLIMIT_FSIZE`) restores the saved soft limit in a drop guard as soon as the measured call returns, then cleans up through `TempDir::close().unwrap()`: `std::fs::remove_dir_all` holds one directory descriptor open per nesting level and `TempDir::drop` ignores cleanup errors, so a deep fixture deleted under the lowered limit leaks silently into `$TMPDIR`. `dir_size_walks_trees_deeper_than_rlimit_nofile` in `crates/rimz/src/disk/usage.rs` is the shape.
- Before adding a test to a file, read the file's fixture and runner helpers and call them; a setup or call block the new test would repeat more than twice becomes a helper beside them in the same change.
- A test helper that asserts for its callers is `#[track_caller]` and asserts in its own body, never inside a closure or a thread it runs: closures do not inherit `#[track_caller]`, so a panic there names the helper's line instead of the caller's step.
- Capture planned behaviour in the owning doc and add the executable test when the implementation can make it pass. An ignored test standing in for a future product target does not land.
- A test of a rule that picks some variants of a large enum takes one sample of each picked variant and asserts the rule on it. It does not construct every variant to catch a later addition: that copy of the enum has to be edited for every new variant, and the addition is already a visible edit to the rule itself.
- When one parser or other shared function serves several commands or entry points, test its input matrix once, through the cheapest entry point; each other entry point gets one success, the refusals that belong to it alone, and cases for any filter it applies to the result afterwards. Do not re-test a spelling clap guarantees (`--flag=value` against `--flag value`).
- A change that widens what a predicate or membership rule admits names each kind of row it newly admits and one row of each neighbouring kind it must keep out. It pins each with a test asked through every reader that filters the result afterwards.
- A change that deletes a test lists the inputs it covered and carries each into a surviving test, or names the dropped input in the hand-off.
- A change that turns a refusal or other negative test into a success test keeps a negative case the same code path still has to produce, or names the test that now pins it.
- A change that extends a negative test adds its new step after the step the test guards, or in a test of its own: a step that changes the state the guarded step reads (a sweep, a cache fill, a lock) makes the rest of the test prove the new step instead.
- A change that edits a test's body greps the test name across `docs/` (`rg -n '<test_name>' docs`): a contributing page can cite it as the shape of a rule the edit breaks.
- A change that adds, removes, or resizes snapshots or a test sweep rereads the `## Tests` section of its subsystem's internals page (`rg -n '^## Tests' docs/internals`), which counts snapshot sizes and sweep widths in prose.
- A change that adds a rule keyed on a leaf or entry path under `rimz config set` or `unset` (`crates/rimz/src/config/edit.rs::validate_set_key`, `crates/rimz/src/config/edit.rs::validate_unset_key`) applies it to every such path under a table key, and adds a test in `crates/rimz/src/config/edit/tests.rs` that names the parent table key under both verbs: a test of the named key alone passes while the parent path skips the rule.
- A change that adds a string-typed config key a user can type as a bare number (a byte size, a duration, a budget) lists it in `crates/rimz/src/config/edit.rs::is_string_set_key` and gives it a branch in `crates/rimz/src/config/edit.rs::validate_set_value`, pinned beside the `gc.tmp_floor_min` cases in `crates/rimz/src/config/edit/tests.rs`: otherwise `rimz config set <key> 1024` parses an integer and is refused.

## Dependency budget

The direct dependencies by tier. An entry moves when a better-designed alternative wins on design fit, maintenance, footprint, and security. Each entry's justification (what it provides, what it replaces, why RimZ does not write the equivalent in twenty lines) is a comment beside it in the workspace [Cargo.toml](../../Cargo.toml).

| Tier | Crates |
| --- | --- |
| **Runtime: core** | `clap`, `serde`, `serde_json`, `toml`, `tokio`, `tracing`, `tracing-subscriber`, `tracing-log` (the original place of a `log` crate record for repeat suppression; already in the tree through `tracing-subscriber`), `thiserror`, `uuid`, `jiff` |
| **Field paths** | `serde_ignored` (unknown-field paths for the config and pack manifest loaders) |
| **Runtime: utility** | `tempfile`, `which`, `sha2`, `hex`, `foldhash` (spend-aggregation maps), `crc32fast` (event-log frame checksum), `flate2` (gzip streams for embedded pricing and self-update archives), `ruzstd` (pure-Rust multi-frame zstd decode with content-checksum verification for DeepSeek v4 session logs, plus in-process fixture encoding in tests), `tar` (single-entry release archive extraction; xattrs disabled), `image-webp` (pure-Rust decode for WebP pet sprite sheets), `png` (pure-Rust decode for PNG pet sprite sheets, including petdex installs), `rusqlite` (bundled; read-only parse of OpenCode's SQLite store, plus the shared immutable price table), `toml_edit` (format-preserving `rimz config set`), `kdl` (structured merge of Zellij's `permissions.kdl` cache), `shlex` (launch-flag strings to argv without a shell), `semver` (Cargo version requirements for pack compatibility), `glob` (`.worktreeinclude` pattern expansion), `similar` (hook-install consent diffs), `notify` (filesystem-watch latency hint over the tick backstop), `terminal_size` (sidebar birth-size probe), `ureq` (rustls; the pricing-refresh and self-update HTTP client, shared with `xtask pricing-refresh`), `tungstenite` (RFC6455 client over the Codex daemon's UDS control socket), `tiktoken-rs` (embedded `o200k_base` BPE behind `*.output` token estimates in `crates/rimz/src/disk/summary.rs` and MCP tool-listing estimates in `crates/rimz/src/mcp/catalog.rs`), `rquickjs` (QuickJS-NG compiled in from C, on default features plus `loader`: the sandboxed engine that replays workflow scripts and their static module imports under a heap cap and an interrupt deadline), and on `cfg(unix)`: `nix` (sockets, signals, process and user queries) and `signal-hook` (signal-to-handler plumbing); on Linux x86-64 and aarch64 (glibc and musl): `tikv-jemallocator` (the global allocator, overriding C `malloc`) |
| **Observability (opt-in)** | `sentry` (default features off; `backtrace`, `panic`, and the `ureq` transport, with `contexts` omitted so the Apple `objc2` UIKit tree never links) and `sentry-tracing`, optional behind the non-default `sentry` feature so shipped artifacts exclude the whole tree. The `ureq` transport reuses the rustls client already pinned for pricing; `sentry-tracing` bridges the existing `tracing` subscriber rather than adding a parallel reporting API. Confined to `src/observability/` and the binary boundary in `main.rs` |
| **Contributor analysis** | `scip` plus its `protobuf` decoder: xtask-only parsing of rust-analyzer's exact-reference index for Atlas; neither links into RimZ runtime artifacts |
| **Binary boundary only** | `anyhow` ([Error types](#error-types)) |
| **CLI presentation** | `anstyle`, `anstream`, `colorchoice`, `unicode-width`: the clap-native styling stack behind `cli/render`; all four are already in the tree transitively through clap, so promoting them to direct deps adds zero footprint. `pulldown-cmark` provides the markdown event stream behind `cli/render`'s prose renderer |
| **Sidebar runtime** | `ratatui` (via its `crossterm_0_29` feature); direct `crossterm` only when sidebar I/O actually requires it |
| **Zellij plugin (wasm-only)** | `zellij-tile` (the official plugin API) and its same-version `zellij-utils` dependency for `MouseEventType`, which tile does not re-export. Both are `cfg(target_family = "wasm")` dependencies of `crates/rimz-presence-zellij` alone, so no host artifact links them. Their tree is excluded from `deny.toml`'s audited targets (the wasm executes inside Zellij's plugin sandbox) and covered by `cargo vet` at `safe-to-run` |
| **Tests** | `insta`, `proptest`, `assert_cmd`, `predicates`, `vt100`, `tempfile`, `portable-pty` |
| **Performance benches** | `divan`: dev-only, small benchmark harness with built-in allocation profiling; links only into `[[bench]]` targets |

- Adding, replacing, or removing a row needs a one-paragraph PR justification and a matching comment in the workspace `Cargo.toml`.
- Runtime deps update `deny.toml` and pass `cargo deny check`.
- Prefer std plus a small set of well-chosen crates over a transitive dependency tree.
- A crate the table does not list is not accepted, and `cargo machete` and `cargo deny` catch a new use. Removed crates stay out: `chrono` (replaced by `jiff`), `bytes`, `tokio-util`, and `fs4` (replaced by std `File` locking in Rust 1.89).
