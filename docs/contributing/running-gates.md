# Running gates and tests

How the gates and the test runner behave in practice: what each command shows and hides, how to pick one test, what the surface ratchet and a rebase need, which tests outside the change can pin it, and how to compare timings. [gates.md](./gates.md) is the reference for the gate stack and the test profiles, and the everyday commands are in the root [AGENTS.md](../../AGENTS.md#testing).

## Compile and lint signals

- Compile tests with `cargo xtask check`. It passes `--workspace --all-targets --all-features`, so it alone covers `sentry` code. A bare `cargo check --tests` still compiles `testkit` code, as editors and agent harnesses do, through the crate's [self dev-dependency](./rust-conventions.md#performance-gates). It leaves `sentry` off, as does the `--tests` leg of [`cross-check`](#cross-target-checks). `gate` compiles tests only with `sentry` on, so a test that calls a `#[cfg(feature = "sentry")]` item without that attribute passes `gate` and fails `cross-check`. After adding such a call, run `cargo check -p rimz --tests --locked`.
- `cargo xtask check` and `cargo xtask lint` build with `testkit` on (lint runs only the all-features clippy, `lint_all_features` in `xtask/src/gates.rs`), so production code that calls a `cfg(any(test, feature = "testkit"))` item passes both. Before hand-off, run `cargo clippy -p rimz --bin rimz --locked -- -D warnings`, the install-host shape the gate runs (`INSTALL_HOST_LINT_ARGS` in `xtask/src/gates.rs`).
- A passing `cargo xtask check` prints no compiler warnings. After an edit that can leave test code with unused bindings (a removed parameter, a dropped field), run `cargo xtask lint` before the first test run, or list the warnings with `cargo build --tests -p rimz --message-format short`.
- Run `cargo xtask doc` while iterating when you touch rustdoc or change an item's visibility: `check` and `lint` do not check intra-doc links.
- A remove-and-compile census (delete an item, count the compile errors) measures the library alone. The unit-test target is the library built under `cfg(test)`, and the crate's self dev-dependency links the library into it, so neither `--tests` nor `--keep-going` type-checks `#[cfg(test)]` code while the library fails. Count test-side reach after the production errors are fixed, or report it as unmeasured.
- Never gate a command on a piped check (`cargo xtask check | tail && git commit`). The pipe exits with the status of `tail`, so a failed check still commits.

## The test runner

`cargo xtask test` wraps `cargo nextest run --workspace --all-features --locked`, or a bare `cargo nextest run` when it forwards `--archive-file`, which builds nothing and refuses `--name` (select the test with `-E 'test(=<name>)'`). Trailing arguments forward to nextest as filters and profiles (`cargo xtask test auth`, `cargo xtask test -P live`). nextest is the only suite runner. Install it with `cargo install cargo-nextest --locked`.

- Drive the suite through `cargo xtask test`. xtask supplies the disposable host-state roots ([test environment](./gates.md#test-environment)) and the suite's feature set.
- Test-running tasks (`gate`, `test`, `stress`, `coverage`, `ci`, `loop-tests`, `support-report`, `sample-trim`, `support-diff`, and `capture`) re-enter `xtask` in a new session with no controlling terminal, so interactive shell tests behave identically from a terminal, a watcher, or a subagent. The outer `xtask` forwards non-ignored `SIGINT` (Ctrl-C), `SIGTERM`, and `SIGHUP` to the session's process group, waits for live group members to finish, and terminates by that same signal (on Linux a signal ignored when `xtask` starts stays ignored and is inherited by the inner session), and the inner session terminates its group if the outer dies without forwarding. Because the session holds no controlling terminal, Ctrl-Z and nextest's interactive keys do not work.
- Read `/proc/loadavg` before you start `cargo xtask gate` or a broad `cargo xtask test` on a shared host, and again before you read its failures. When the 1-minute load is above `nproc`, the failures are timeouts the host caused, not results: wait until it drops below `nproc` and run it again. A gate that started below `nproc` can still be loaded by other work. Sample `/proc/loadavg` during the run. When it went above `nproc`, rerun only the failed tests once at low load and report the full gate as unclean, rather than repeating it. Write a timestamp beside each sample, and compare a failure with the load at its own time, not with the peak: the last field of `/proc/loadavg` is the newest process ID, and a panic line prints the test's thread ID from the same sequence, so that ID places the failure between two samples. Load does not explain a failure that happened below `nproc`.
- When the load samples do not explain a timing failure, look for a stall in the JUnit report (`target/nextest/gate/junit.xml` after a local gate). Each `testcase` has a start `timestamp` and a `time` in seconds, which add up to its finish. A stall is a gap around the failure in which no test finished although about one test per core was running. A gap with fewer tests running is not evidence: the last long tests of a run, and the long tests that a test which runs alone waits for, leave gaps of up to a minute. A stall suggests that the host held the tests up and does not prove it, so rerun the failed tests once, and report the gate as unclean with the cause unknown.
- nextest runs each test in its own process, and the suite relies on that. A unit-test binary run directly runs every selected test in one libtest process, where tests that share process-wide state fail each other. A direct run (a `TZ` reproduction, say) names one test with `--exact` per call.
- A passing `cargo xtask test` prints its summary line, any `FLAKY` lines, and the self-skip report. `--no-capture` passes inherited stdio straight to nextest without capturing or showing a spinner (`requests_no_capture` in `xtask/src/gates.rs`), which runs the tests one at a time and prints each test's own output and one `PASS [   0.287s]` line per test. Redirect it to keep the stream: `cargo xtask test --no-capture <filter> >/tmp/run.log 2>&1`.
- A failing captured run, the gate's test step included, saves its complete output to a uniquely named `.output` file under the temporary directory (`$TMPDIR`, with the usual fallback). The excerpt and any skip reports end with `full test output: <path> (<N> lines, <K> KB)` above `NEXT:`. A passing run writes no file, including one refused only by `--deny-skips`. `--no-capture` saves nothing, and neither does a run that the xtask budget ends.
- Long phases show an animated status line on a terminal. For agents and redirected output they print a newline heartbeat after 15 seconds and every 30 seconds after that. `RIMZ_NO_PROGRESS=1` silences both.
- The `rimz` CLI spinner has no heartbeat: it draws only when stderr is a terminal outside an agent. An agent therefore runs a long `rimz` command under `rimz shell`. `xtask/src/spinner.rs` is a separate copy of `crates/rimz/src/cli/spinner.rs`, so that xtask stays independent of the runtime crate.
- An agent tool sandbox can deny Unix socket binds. `PermissionDenied` from `UnixListener::bind` in `agents::spending::service` tests is one known symptom. When a failure occurs only under that sandbox, rerun the affected tests unsandboxed (`cargo xtask test 'agents::spending::service'`). xtask still supplies its disposable roots.
- Inside an agent tool sandbox, `cargo xtask gate` runs no tests: `loop-tests` cannot write the uv cache (`Read-only file system`) and nextest's Cargo metadata fails on sccache (`sccache: error: Operation not permitted`). Run the gate unsandboxed from the start.
- To verify a test runs and does not self-skip as `uid=0` (matching CI's root container), archive the workspace test binaries outside `unshare` and run `cargo-nextest` inside `cargo xtask sandbox` so `cargo` never runs as root: `cargo xtask test-archive --archive-file "$TMPDIR/tests.tar.zst"`, then `cargo xtask sandbox -- env RIMZ_TEST_SKIP_LOG="$TMPDIR/skips.log" unshare -r cargo-nextest nextest run --archive-file "$TMPDIR/tests.tar.zst" --no-tests=fail -E 'test(=<name>)'`, and confirm `"$TMPDIR/skips.log"` is absent or empty.

### Self-skips

A test that returns early because the host lacks a capability records the skip through the integration harness's skip helper. nextest counts such a test as passed.

- Every xtask test run (`gate`, `test`, `--name`, `--no-capture`) prints a self-skip report after nextest's result: the count of distinct tests that self-skipped, then one line per reason with its count and the first test names. A clean summary with a report beneath it did not fully exercise those tests. A run with no skip prints no report.
- `cargo xtask test --deny-skips` works on every run shape (plain, `--name`, `--no-capture`). It fails the run when a recorded skip reason starts with no entry of `.config/allowed-test-skips.txt`, even when nextest passed. It lists the offending tests by reason, then the fix.
- Each reason a test records is judged on its own, so an allowed skip recorded later (a partial skip, a retry) does not cover an unlisted one.
- xtask consumes the flag, and it never reaches nextest. A missing allow-list is an error that names the path.

### What a test binary is

- Every test binary is built `--all-features`, so each `rimz` process a test spawns is a `sentry` build. It runs `observability::reporting::init` before dispatch, which reads the per-machine core config file. A test that pins what a process loads, prints at startup, or holds in memory describes that build.
- To check a build without `sentry` by hand, build with `cargo build -p rimz --bin rimz --features testkit`. That binary keeps the unoptimized dev profile. Measure a CPU or time figure that a doc cites on `cargo build --release -p rimz --bin rimz --features testkit`, held in a sandbox room with `RIMZ_BIN=target/release/rimz cargo xtask sandbox room`.
- With none of the `RIMZ_UNIT_TEST_*` keys set, a library unit test gets per-process temp roots, and nothing removes them. A bare run can leave a runtime root at `/tmp/rimz-unit-<16 hex>` and a home at `$TMPDIR/rimz-unit-test-home-<pid>-<uuid>` for each test process that wrote. Remove them after the run.
- In a new re-exec test, call `env_clear()` on the child, then set `HOME`, `TMPDIR`, `PATH`, and a root under each unit-test key it needs (at least `RIMZ_UNIT_TEST_RIMZ_HOME` and `RIMZ_UNIT_TEST_XDG_RUNTIME_DIR`). An inherited provider variable can change what the child decides, and without the runtime key the child can leave a directory in `/tmp`.
- Under `cargo xtask stress` every copy of a library test shares the sandbox's unit-test home. `--env RIMZ_UNIT_TEST_RIMZ_HOME=<dir>` picks which directory they share (one you keep or pre-fill). Library unit tests ignore `--env RIMZ_HOME`.

## Selecting tests

| Goal | Command |
| --- | --- |
| Find a test's exact name | `cargo xtask test --list <fragment>` |
| Run tests by exact name | `cargo xtask test --name <test> [--name <test>...]` |
| Run one module of the library | `cargo xtask test 'sidebar_pane::app::width_control'` |
| Run one integration module | `cargo xtask test -E 'binary(integration) & test(/^message::/)'` |
| Run one xtask module | `cargo xtask test -E 'package(xtask) & test(/^sandbox::/)'` |
| Run one live module | `cargo xtask test -P live -E 'binary(integration) & test(/^backend::tmux::team_stage::/)'` |
| See every new test fail | add `--no-fail-fast` |
| Run the gate's tests alone and past the three-failure stop, when the gate times out even under a raised `RIMZ_XTASK_TIMEOUT` | `cargo xtask test --profile gate --no-fail-fast` |

### Names

- `--name` takes the nextest test name without the binary: an integration test is `lsp::some_test`, never `integration::lsp::some_test`. A leaf name or a full `module::path` name both work, and the match is exact and segment-anchored.
- Repeat `--name` to batch several tests through one nextest run. Do not launch parallel Cargo processes. xtask runs the matched tests and prints the selection (before the run under `--no-capture`, after it otherwise). It fails after the run if any requested name was unmatched, and before it if none matched.
- `--list` prints each binary's id (`rimz::integration`) followed by its exact names. The binary's path comes from `cargo xtask test --list <fragment> --message-format json`, or from the `binary:` line of a `cargo xtask stress` `summary.txt`.
- Every `cargo xtask test` run (`--list`, `--name`, a filter) builds the test binaries first. Run a cold one under `rimz shell`, never as a foreground call: a cold build on a loaded host outlasts the 10-minute tool cap.
- `--name` builds twice, once to find the tests and once to run them, and a source edit between the two is what gets tested. Leave the tree alone until the run ends, above all when the run is to show that a test fails on unfixed code.
- The first `cargo xtask` build in a fresh worktree outlasts the 10-minute tool cap too, whatever the subcommand (`test`, `check`, `lint`). Run it under `rimz shell`.
- During a read-only sweep, run `rimz lsp hover` on the test function. The module path it prints, minus the crate name (`rimz::` or `integration::`), plus `::<fn>`, is the exact name.
- A file mounted with `#[path = "..."] mod name;` runs under the mounting module's path plus `::name`, never under its file name. A sibling `#[path = "foo_tests.rs"] mod tests;` runs as `loop_cmd::list::tests`. The integration file `loop_list.rs` runs as `loop_schedule::list_tests`, so `test(loop_list::)` matches nothing.

### Filters

- A filter and `--name` intersect. When a run that passes both reports "0 tests run", the intersection is empty: run the two as separate calls.
- A raw nextest filter that matches nothing fails and names the `--list` command as its next action.
- Integration tests live in their own binary, so a module filter names it with `binary(integration)`. A bare `'integration::message'` matches nothing.
- Unit tests under `crates/rimz/src/cli/` run in the binary target `rimz::bin/rimz` (`mod cli` is declared in `crates/rimz/src/main.rs`, not `crates/rimz/src/lib.rs`), so `--lib` silently excludes every `cli::` test, even one a filter names.
- Select tests with a filter or `--name`, never with `--lib` or `--bin rimz`. Either flag leaves the `xtask` binary out of the build, and Cargo then builds `unicode-ident` for the proc macros alone, without debug info. That recompiles `proc-macro2` and everything that depends on it, about 85 packages with `rimz` itself, which takes minutes even on a warm cache.
- Anchor the module as `test(/^<module>::/)`, since `test()` matches a substring: `test(wait::)` also runs `teams_wait::`, and `test(stats::)` also runs `performance::sidebar_diff_stats::`.
- xtask's own unit tests run in binary `xtask::bin/xtask`, and the `rimz` library has modules of the same names (`sandbox::`). A filter for them names the package with `package(xtask)`.
- The default nextest profile stops at the first failure, and a test's profile comes from the filters in `.config/nextest.toml` ([test profiles](./gates.md#test-profiles)).

### Durations

- Locally, `--no-capture` prints each test's duration ([the test runner](#the-test-runner)).
- CI's `gate` profile prints only failures and retries. Like every profile, it writes a JUnit report (`[profile.default.junit]` in `.config/nextest.toml`), so a gate test's CI duration is in the run's JUnit artifact: `gate/junit.xml`, which on GitHub holds the integration binary alone, with every other binary in `gate-units/junit.xml`, one artifact per slice (`gh run download <id> -R rimio-ai/rimz -p 'nextest-junit-gate-*'`).

## Tests outside the change

A test in a module you never edited can pin the old behaviour, and only the full gate then finds it. The [root rule](../../AGENTS.md#before-a-change) is to grep for what you changed and run each module that names it. These cases need more:

- A refusal, error, warning, or other printed text (a display name, a label, a table cell) whose wording or trigger changed: grep the old text as a fixed string across `crates/rimz/src` and `crates/rimz/tests`. For a refusal, also grep the error variant's typed fields (`rg -n 'field: "<name>"'`), which unit tests assert in place of the text. Reread a new or widened message against each case it covers, including what any command it tells the user to run does in that case. When a value inside the text changes (an id or a path the message interpolates), also grep the tests of every command and MCP tool that returns the message for assertions on the old value held in a variable (`contains(&run)`), `crates/rimz/tests/integration/mcp_server.rs` included.
- A refusal lifted, so an input it refused now passes: also grep the tests for that input in the shape the refusal saw (`rg -n "tool\W{1,4}workflow.*cwd" crates/rimz/tests crates/rimz/src` for a booked workflow's `cwd`), since a test can pin the refusal through its cause or a fragment of its text (`"invalid"`, `contains("cwd")`) without quoting it.
- A reserved value renamed, so the old value becomes ordinary input (the root lane's name): the suite stays green while tests stop reaching their path, because a fixture that still types the old value is valid input of another kind, and a helper that compares its argument with the constant (`agent_on` in `crates/rimz/src/cli/pane/tests.rs`) builds a different fixture for it. After the suite passes, grep the old value as the tests type it (`rg -n -e '#<old>\b' -e '"<old>"' crates/rimz/src crates/rimz/tests -g '!*.snap'`) and read every surviving use: move each one that stood for the reserved thing, and keep only the ones that pin the old value as ordinary.
- Something the sidebar shows changed: also grep [sidebar-live-check.md](./sidebar-live-check.md) for it, and run each check that names it before the full gate, since the suite can stay green over a wrong card.
- A trigger kept while what it claims changes (a label, a severity, a doctor record): check each site that produces the trigger today against the new claim.
- A new refusal that fires before checks already on a shared path (a step every team or profile resolution runs, such as `prepare_team` in `crates/rimz/src/harness/spec.rs`): a test whose fixture lacks what the refusal requires now stops on it, and still passes when it asserts only that some error came back, or compares the error with whatever the loader reports. To find these tests, turn the refusal's arm into a `panic!` with a marker string, run each module that resolves through the path with `cargo xtask test`, and revert the arm. Each test that fails on the marker, other than the refusal's own tests, gets the fixture the refusal requires and an assertion on the detail of the failure it exists for.
- A state that counts as something else for a time (a team seat in a worktree whose process has not attached counts as held for `AgentState::LAUNCH_RESERVATION_OPEN` after its launch): a test reaches it by launching the same thing twice within seconds, and nothing in the test names the state. To find these tests, put the `panic!` marker from the bullet above in the arm the state reaches, and run every integration module that launches agents, `agent_launch`, `mcp_server`, and `workflow` included.
- A new refusal of a value that RimZ also stores (a name, a path, a setting): list the callers that read the stored value back (resume, restart, molt, retry), rule for each whether it still accepts the value, and give each one a test row. `validate_agent_name` in `crates/rimz/src/harness/plan.rs` refuses a new name that `validate_stored_agent_name` still accepts on a replay.
- A formatter whose output is parsed back into a stored field (`crates/rimz/src/address.rs::agent_sender_handle` writes the `From:` header that a hook stores in `crates/rimz/src/transcript.rs::TranscriptEntry::from`): list the readers of the stored field with `rimz lsp refs` as well as the formatter's callers, and repeat for each field the value is copied into (`crates/rimz/src/cli/transcript/mod.rs::ChatLine::from`), since a reader can match only the value's old shape.
- A predicate or parser whose matching changed: also grep each literal it matches (a marker string, a subcommand).
- A reader followed past its call after a lookup or guard change: a second lookup of the same input must read the same source, and a hold taken on the new answer must keep a path that ends it under the same condition.
- A check that normalizes its input (absent as empty, `null` as absent): test the value its consumer receives, or move the normalization to where the value is made.
- A default that changed: a table row or fixture that fails under it and passes once its config pins the old value (`fallback = '1h'`) stops testing the default. Run the same assertion once with the setting absent, and where the outcome differs, rule whether the difference is the change or a regression before keeping the pin. A warning or check that disappears under the pin's absence gets its own row there.
- A rule that stops or starts covering one member of a set of kinds or states (a predicate that drops an exemption): also grep test function names for the set's stem (`rg -n 'fn .*<stem>' crates/rimz/tests`), and run each hit in a suite that `[profile.gate]` in `.config/nextest.toml` filters out (the tmux, Zellij, and web backend suites) as one live module ([Selecting tests](#selecting-tests)). Such a test can pin the old rule without naming the predicate, and only a run past the gate finds it.
- A provider that joins or leaves a capability set (auto-approve support, answer actions, hook catalog, permission arguments): run every test that pins the set for all providers. Find them by name (`rg -n 'fn \w*pins_every_builtin' crates/rimz/src crates/rimz/tests`), by the capability's stem (`rg -n 'fn \w*<stem>' crates/rimz/src crates/rimz/tests`), and by arrays that list the kind (`rg -n '\[[^\]]*"<kind>"[^\]]*\]' crates/rimz/src crates/rimz/tests -g '*tests*'`).
- A predicate that gains a parameter (a kind, a scope, a mode): at each call site, check that the argument is the value the result is finally used for, not one known earlier in the same function. Give each call site you rule keeps the old meaning one test input that holds the new meaning.
- A field added to a record that tests compare as whole JSON rows: find each golden by a key the row already carries (`rg -n '"base_branch": ' crates/rimz/tests crates/rimz/src` for `rimz worktree new --json` and `rimz worktree list --json`), since a golden names every old key and none names the new one. Update each golden in place, so that its only diff is the new key. Never drop a key from a comparison to make it pass.
- A field added to the supervised `RunRecord` in `store/run.rs`: no test there covers every field, so a field added there brings its own round-trip and absent-default test.
- A type that tests in many modules build by hand (`Profile`, `MachineConfig`) whose construction or validation changed: run `cargo xtask test --no-fail-fast` whole before the hand-off, since a module filter misses the fixtures that construct it.
- A field with accessors: a function that returns a field counts as the field. List the accessors with `rimz lsp refs` and run every module that names one. `AgentState::context_window` returns an adapter's default, so removing Codex's default failed a test that named only the accessor.
- A guard deleted because its state is no longer written: list every writer of that state, bypass flags such as `--skip-capacity` included, and keep the guard for each case a writer can still produce.
- A filter deleted from a lookup that returns its first match: list each case where several candidates pass what remains, and pin which one wins. The filter may have been the only thing choosing.
- A drop or filter moved earlier in a fold: list every helper the moved call runs, not only the one the change is about, and check for each whether a step it moved ahead of reads the rows it drops, since such a step can hold a decision only while the row is present. `crates/rimz/src/store/snapshot/view/live.rs::SidebarSnapshot::with_local_sessions_and_diagnostics` keeps a session off a free pane while its row names a pane that is not admitted, so each drop in `crates/rimz/src/store/snapshot/view/reap.rs::SidebarSnapshot::reap_runtime`, which runs first, adds the dropped identities to `fenced_sessions`.
- A new or extended probe or poll path: test its failure paths as well as success. A first attempt that fails with no prior state backs off and does not rerun on every pass. One target's error does not fail or silence its group. A test over a stubbed command asserts the call count per endpoint.
- A reader bounded by a window relative to now: make the fixed timestamps of its tests (`rg -n '"20[0-9]{2}-[0-9]{2}-[0-9]{2}T'`) now-relative, or give the reader an explicit floor. A fixture inside the window today falls out of it later.
- A read pointed at rooms beyond the caller's: trace each diagnostic record it can emit to `classify_diagnostic` in `crates/rimz/src/cli/doctor/runtime.rs`. A record classed `Investigate` shows as a health incident in the other room's `rimz doctor`, and the read writes the record again on every run.
- A change to what `rimz start` does before it picks a backend: run `cargo xtask test -E 'binary(integration) & (test(/^zellij_socket::/) | test(/^zellij_health::/) | test(/^start::/))'`, which pin start ordering and that no probe of the rival backend runs first.
- A change to the order of sidebar groups or rows: run `cargo xtask test -P journey` and `cargo xtask test -P live`, since journey tests drive keys over the rendered order and `journey::deep` drives scroll and focus over it.
- A renamed identifier: also grep test function names without `-w` (`rg -n 'fn <stem>_' crates/rimz/src crates/rimz/tests`), since `-w` misses compound names like `fn agent_breakdown_folds_tail`.
- A changed argv: grep its tokens with any separator between them (`rg -n 'attach.{1,4}--create' crates/rimz/src crates/rimz/tests`), since tests join arguments with tabs or list them as array elements.
- A new message on the launch answer channel (a `ChildMessage` variant in `crates/rimz/src/launcher/answer_channel.rs`) or a new send of one: run `cargo xtask test -E 'binary(integration) & test(/^launch_answers::/)'`, since those tests read the channel until it closes and pin every message the spawned `rimz` sends before it exits.
- A hidden agent helper invoked through `crates/rimz/src/child_process.rs::agent_helper_argv`: tests often put the verb on its own line so a grep for `"agents", "<verb>"` misses them; find callers with `rg -l -U 'agent_helper_argv\(\s*"<verb>"' crates/rimz/tests`.
- A change to palette startup, non-New mode loading, or `CLOSED` loading: run `crates/rimz/tests/integration/palette.rs::non_new_modes_and_popup_skip_definition_loads_and_unneeded_tput_probes`.

## The surface ratchet

`cargo xtask atlas conform --ratchet` is the surface-budget and dependency check. The pre-commit hook runs it, and `check` and `lint` do not see it ([what it is](./gates.md#the-conform-ratchet)). [atlas.md](./atlas.md#conform--keep-the-target) is the reference for `conform` and the `refactor-target.toml` schema.

A feature branch runs `cargo xtask atlas conform --ratchet` and takes any raise from the block it prints. Bare `--tighten` lowers every ceiling in the file to the measured tree and drops every unused admission, including in modules the branch never touched, so a branch runs it only as `--tighten --only <path>` for a module it shrank.

### Admit a new item

A new `pub` or `pub(crate)` item, widened visibility, module, or cross-module import can fail the ratchet until `refactor-target.toml` admits it.

- Run `cargo xtask atlas conform --ratchet` right after adding such an item or import, before `cargo xtask check` and any test run. The ratchet reads source text and needs no build, and whether a design costs a budget raise can decide whether to keep it, so a compile cycle spent first is wasted on a design you then drop.
- When a module's surface exceeds its cap, raise `surface-budget` to the value in the block `cargo xtask atlas conform --ratchet` prints. `surface-budget` carries no comments: why a module grew lives in commit messages, and a shrunk surface may keep its budget, which is a ceiling.
- Routine feature and fix commits write no `[[verdict]]` row. Item verdicts belong to refactor passes for keeps that atlas and the compiler cannot see: complexity a pass judged inherent, SCIP-blind items atlas misreads (such as serde `skip_serializing_if`, [caveat 14](./atlas.md#caveats)), a `cli` binary item whose row records what a pass reviewed and kept (binary modules hold no ledger row), deliberate seams not to collapse or narrow, and test-only readers that `inspect` still lists as vestigial. Other cross-target readers (which atlas keeps without flagging) and signature or field floors (which the compiler refuses to narrow) take no verdict.
- When an item moves to another module, repoint every caller to the new path in the same change, and leave no `pub use` alias at the old path: the alias is one more leaf on the old module's surface, and callers keep the path the move meant to retire.
- For a new import, name the imported module in the importing module's `allowed-dependencies` or `upward-dependencies`, with a short current-reason comment on that admission explaining why the edge is deliberate. Update or drop that comment when the edge changes or disappears.
- A `pub(super)` item whose parent module sits inside the same `[[module]]` boundary (`harness::spec` inside `crates/rimz/src/harness`) escapes nothing and needs no admission. Share a helper at that visibility in preference to copying it.
- A file with its own `[[module]]` entry (`crates/rimz/src/harness/plan.rs`) is a boundary of its own, so its `pub(super)` items count toward that entry's `surface-budget`.
- `cli/`, `main.rs`, and `bin/` build into binary crates that import the library as `rimz::…`, so a library item they use must be `pub` (not `pub(crate)`), which the surface ratchet counts.

### Find the entries

`refactor-target.toml` runs to over 2,200 lines. Never read it whole. `layers`, `[[module]]`, and `[[strangler]]` rules sit at the top of the file, and all `[[verdict]]` rows sit in one section after them.

- Find a module's entries with `rg -n '<module path>' refactor-target.toml` and read around each hit.
- Search both key forms. `[[module]]` rules are keyed by file or directory path (`crates/rimz/src/agents/spending`), and `[[verdict]]` keys are Rust paths (`agents::spending::publish::ProviderSpendingCache`).
- Search each enclosing directory path too. A new `pub` item can count toward an enclosing directory's `[[module]]` budget: `WindowStarts` in `agents::spending` raised `crates/rimz/src/agents` by one as well.
- A new `pub` item in a `pub` module that the boundary's root module also re-exports counts twice, once at its definition and once for its `pub use` leaf. `ResetGrant` in `agents::credits` and its leaf in `crates/rimz/src/agents/mod.rs` raised `crates/rimz/src/agents` by two.

### Before a design crosses modules

A plan that routes a call into another module first reads three things:

- The calling module's `allowed-dependencies` (or `upward-dependencies`) entry. A module missing from the list reshapes the design, or needs an admission that the plan names.
- The `layers` list at the top of `refactor-target.toml`. A call may reach a module in its own layer or an earlier one. A call into a later layer needs an admission in the calling module's `allowed-dependencies` or `upward-dependencies`.
- Every module contract in an `AGENTS.md` that lists what the calling module reaches (``rg -n '`address` reaches' crates --glob AGENTS.md``). Atlas checks every call into a later layer, and checks the other calls only for a module whose rule carries `allowed-dependencies`.

### Uncommitted files

The ratchet indexes the worktree's untracked `.rs` files too, whether a module declares them or not. An untracked file that held one `pub fn`, never declared as a module, failed it on its module's budget and on the enclosing `crates/rimz/src/harness` budget alike. When you split a change into commits, hold back a later commit's new file before you commit an earlier one. Move it out of the tree, or stash it under a unique message (`git stash push -u -m <tag>`) and restore it by its SHA. An uncommitted edit to a tracked file counts the same way: hold back a later commit's new `pub` or `pub(crate)` item too.

## Rebasing

A rebase runs no hook, and the gate builds only the head. Each case below names what to run by hand, once at the rebased tip.

- Before you move items between modules: fetch, rebase, and read `git log HEAD..origin/main -- <the files you move>`. A parallel move of the same items on trunk lands as whole-file conflicts, cheaper to avoid than to resolve.
- Every rebase: run `cargo xtask atlas conform --ratchet` and `cargo xtask invariants` afterwards.
- A rebase onto a trunk that moved, on a loaded host: the gate's build alone can use its budget, so run it as `RIMZ_XTASK_TIMEOUT=90m cargo xtask gate`. From an agent session, start it under `rimz shell` (`rimz shell -- 'RIMZ_XTASK_TIMEOUT=90m cargo xtask gate'`), since it can outlast the 10-minute tool cap.
- The branch removes or renames a text format that tests write as strings (a workflow block field, a record key): grep the rebased tree for each old spelling before any gate run. `git diff --name-only <old merge base> origin/main` lists the files trunk changed. Trunk's new tests carry the old spelling without a conflict or a compile error, and fail only when run.
- The branch adds or refreshes a palette fixture snapshot that draws the Commands count, and trunk added or removed a command: the count cell is stale without a conflict. Run `cargo xtask test --name cli::palette::tests::snapshots::fixture_buffer_snapshots` at the rebased tip, refresh with `INSTA_UPDATE=always` in front of the same command, and fold each refreshed snapshot into the commit that added it.
- Trunk adds a flag, state, or refusal to a command the branch changed (`git log --oneline <old merge base>..origin/main -- <the command's files>`): reread each message the branch adds to that command (a receipt line, a note, a refusal) against it, conflicted or not. Trunk's `--once-per-checkout` arrived without a conflict and left a branch's `loop add` note false.
- The branch adds or edits a measurement in a doc (`git diff origin/main -- docs` shows the trunk commit it names): recapture it on the new merge base, or keep that trunk commit and name the measured paths the later trunk commits leave alone ([Reading a difference](#reading-a-difference)).
- Trunk added a reader over an item the branch deletes or reshapes: this is a design question for the branch, asked before the rebase. One such rebase stopped on compile errors in a file the branch never touched.
- A conflict on the `total:` line of the `rimz mcp tools` console block in [mcp.md](../reference/cli/mcp.md), where the branch and trunk each changed tool text: take neither side. The total is the sum of the `TOKENS` column, so at each stopped commit set it to trunk's total plus what the branch has added to it up to that commit. At the tip, run `cargo xtask test -E 'test(reference_console_block_matches_rimz_mcp_tools_output)'`, which compares the block with what the binary renders. A row that both sides changed is recaptured as [Console blocks](./probes.md#console-blocks) describes.

### Conflicts on a surface budget

- Take trunk's `surface-budget` value, run `cargo xtask atlas conform --ratchet`, and take the printed value if it fails.
- Run `cargo xtask atlas conform --ratchet` after a clean merge too: git merges two equal raises (or two changes that spend the same slack) without a conflict, and only the ratchet checks the merged tree's measured surface against the ceiling.
- When the branch lowered a module's surface (for example, a refactor pass), run `cargo xtask atlas conform --tighten --only <path>` after the rebase to re-tighten its owned ceiling to the merged tree's measured value.
- Keep comments on `allowed-dependencies` and `upward-dependencies` admissions accurate to the merged edges; `surface-budget` carries no comments.
- On a branch whose commits edit the same `surface-budget` line, put a later change to that line (a raise the ratchet asks for after a rebase, or a tightening) in a fixup of the last commit that edits it. A fixup aimed further back conflicts with each later edit of the line when it folds, and the pre-commit hook ratchets the whole working tree, so the raises cannot be split across commits.

### Version bumps

A branch that bumps `SNAPSHOT_VERSION` or `ROLLUP_CACHE_VERSION` re-checks each against trunk after a rebase, even a clean one. When trunk bumped a version to the value the branch chose, git merges the two bumps into one without a conflict, and each regression test's literal pre-bump stamp still reads as older and passes.

- Where trunk moved a version since the branch's old base, bump again past it and move the pre-bump stamps to trunk's value.
- A conflict on the `*_contract_is_version_<N>` pin in `crates/rimz/src/store/snapshot/assemble/tests.rs` keeps a single pin at the final value.

## Builds and scratch worktrees

- When Cargo cannot create `target` and reports `Not a directory (os error 20)`, the worktree's `target` is a symlink to a deleted directory. Run `mkdir -p "$(readlink target)"` and expect a cold build.
- This worktree's built binary is `$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/debug/rimz`. The target directory may be shared with other worktrees, each under its own hash directory, so resolve it this way and never pick the newest.
- Keep `CARGO_TARGET_DIR` outside `/tmp` and `/var/tmp`. The `sandbox::` integration tests run the built `rimz` inside a scoped view, which mounts the agent's temp unit over both (`crates/rimz/src/sandbox/mod.rs::TMP_MOUNTS`), so a binary built under either is missing there and those tests fail with `bwrap: execvp /tmp/<target>/debug/rimz: No such file or directory`.
- Run a throwaway probe test in a detached scratch worktree. Set `CARGO_TARGET_DIR` to your worktree's own target directory, so the build reuses that cache:

  ```sh
  target=$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)
  scratch="$TMPDIR/rimz-scratch"
  git worktree add --lock --detach "$scratch" HEAD
  ```

  Run the probe there as `( cd "$scratch" && CARGO_TARGET_DIR="$target" cargo xtask test --name <test> )`, then remove the worktree:

  ```sh
  git worktree remove --force --force "$TMPDIR/rimz-scratch"
  ```
- The lock keeps another agent's `git worktree prune`, which cannot see a sandbox's `$TMPDIR`, from deleting the admin directory mid-run. A single `--force` refuses to remove a locked worktree.
- A `cargo xtask` run from a scratch worktree on a shared target directory replaces `target/debug/xtask` with that tree's build. Cargo does not rebuild it for the checkout that owns the target directory, so that checkout's next `cargo xtask` and its pre-commit hook run the scratch tree's gates. Afterwards, run `touch xtask/src/main.rs` in that checkout.

## Codex agent shells

- To reproduce a failure that a Codex agent reports from a `rimz` command, run `codex sandbox -c 'default_permissions=":workspace"' -- <command>` from the checkout, outside a Codex pane. It applies Codex's own bubblewrap and seccomp to that command. The bare `codex sandbox linux` spelling fails with `execvp linux`.
- A routine `rimz` command that a Codex agent runs bare matches the `prefix_rule` that RimZ manages (when its Codex integration is enabled) and runs unsandboxed, so reproduce the wrapped form the agent ran.

## Cross-target checks

`gate` compiles the host target only. Run `cargo xtask cross-check` when a change touches `nix`, `libc`, `rustix`, or platform-gated code, or adds a call to a `#[cfg(target_os = ...)]` item (a test helper included). It runs CI's four type-checks with `RUSTFLAGS='-D warnings'` through `cargo-zigbuild`: `aarch64-apple-darwin` (shipped library and binary, then `--tests` with `testkit` on and `sentry` off), `x86_64-unknown-linux-musl`, and `aarch64-unknown-linux-gnu`.

When `cargo xtask gate` reaches its completion verdict and any changed (added or removed) line of a `crates/rimz` `.rs` file since the `origin/main` merge base (committed, staged, unstaged, or intent-to-add) or any line of an untracked `crates/rimz` `.rs` file matches a word-bounded `target_os`, `target_arch`, `target_env`, `target_vendor`, `target_pointer_width`, `nix::`, `libc::`, or `rustix::` token, it prints `NEXT: cargo xtask cross-check` naming the matching files. `gate` never runs the cross-target checks itself, and the line-based hint cannot catch a plain call to an existing `#[cfg(target_os = ...)]` item whose diff introduces none of those tokens.

`cargo xtask cross-check` needs `cargo-zigbuild` and `zig` on `PATH` ([setup](./build-and-ci.md#release-packaging)) and fails before compiling if either is missing.

## Timing comparisons

A single perf run on a shared host is no evidence of a regression or of its absence. Every comparison on a local host runs the merge base and the head back to back, in the order base, head, head, base.

For `cargo xtask palette-latency`, copy every `--bin` into one directory first: binaries in different directories have read 1 to 2 ms apart with no code difference.

### Which bench a change times

All of these run as `cargo xtask perf --bench hotpath -- <bench>`, before hand-off.

| Change | Benches |
| --- | --- |
| The snapshot fold, its reducer, or the serde shape of a durable record it decodes (an event payload, `AgentState`) | The touched fold benches: `rollup_fold_warm`, `rollup_fold_unchanged`, `carryover_fold_cold`, `carryover_fold_cold_trimmed`, `carryover_fold_rebirth_warm`, `carryover_fold_placed_clear` |
| `sidebar::enrich::enrich_core` or a step it calls | `enrich_cached` |
| The room spend slice (`aggregate_scoped_rollups` in `crates/rimz/src/agents/spending/aggregate.rs` and what it calls) | `spending_live_scale_additional_workspace_scope`, `spending_live_scale_additional_workspace_partial_scope` |
| The walker memo build (`SpendingWalker::ensure_memo`) | `spending_walk_cold`, `spending_live_scale_cold_hydrate` |
| The spending walk (`SpendingWalker::walk_inner` in `crates/rimz/src/agents/spending/mod.rs`, behind `walk`, `walk_local`, and the fleet walk of `crates/rimz/src/agents/spending/engine.rs::compute_fleet_spending`, and what it calls, such as refresh, compaction, and `aggregate_counted_rollups`) | `spending_walk_cold`, `spending_walk_warm_no_change`, `spending_walk_warm_recorded_year`, `spending_live_scale_cold_hydrate`, `spending_live_scale_cold_discovery_inclusive`, `spending_live_scale_warm_global_refresh`, `spending_live_scale_warm_global_refresh_10600`, `spending_live_scale_warm_discovery_inclusive`, `spending_live_scale_multi_room_cycle` |
| Antigravity local-session discovery (`crates/rimz/src/agents/adapters/antigravity/session.rs`) or sidebar host agent-projection normalization and publication (`crates/rimz/src/sidebar/agent_projection.rs`) | `antigravity_host_projection_unchanged`, `antigravity_host_projection_changed` |
| The Kimi, Grok, or Droid adapter's `local_context_refresh` of a changed session, or a parser it calls (for Grok, `crates/rimz/src/agents/adapters/grok/spend.rs::read_usage`) | `kimi_changed_session_refresh`, `grok_changed_session_refresh`, `droid_changed_session_refresh` |
| The hook drainer (`crates/rimz/src/hook_drain.rs`) or the apply worker (`hooks apply` in `crates/rimz/src/hook_drain/apply.rs`) | `drainer_latency`, plus two benches an unfiltered run skips because they are ignored by default: `cargo xtask perf --bench hotpath -- drainer_backlog --ignored`, and `apply_scale`, which times a release testkit CLI built first with `cargo build -p rimz --release --features testkit --bins --locked` and then runs as `RIMZ_XTASK_TIMEOUT=90m cargo xtask perf --bench hotpath -- apply_scale --ignored` ([Scale yardstick](../internals/performance.md#scale-yardstick)) |

The benches are `#[divan::bench]` functions in `crates/rimz/benches/hotpath.rs`. The walk benches pass `scope: None` and never reach the room spend slice. They also parse no transcript line, because their fixture transcripts are empty and match the cached stat, or are absent, so only a bench in the table that calls an adapter's `spend.rs` parser times a change to it. The warm fixtures build the walker memo during setup, which is why the memo build is timed on the cold benches.

### Reading a difference

When one round shows a difference on a host whose load average is above its core count, run three more rounds on the same copied binaries before you read it. One round showed `rollup_fold_unchanged` 1.9x slower, and the next three showed nothing.

When the spread within one build is larger than the difference you are looking for, compare instruction counts, which host load barely moves: `valgrind --tool=callgrind --callgrind-out-file=<file> <copy> --bench --exact hotpath::<bench> --sample-count 1 --sample-size 1` on each [copied binary](#comparing-two-trees), twice for one of them to see how far the count repeats. A bench that takes arguments is selected with one of them, as in `hotpath::rollup_fold_warm::1500`: its bare name matches nothing, and no bench runs. The `Collected` figure covers the whole process, fixture setup included. For the cost of one pass, run each copy at `--sample-count 1` and at `--sample-count 51` (11 for a bench that takes milliseconds), both with `--sample-size 1`, and divide the difference of the two `Collected` figures by the extra passes. Raise the sample count, not the sample size: `antigravity_host_projection_changed` panics when a sample repeats its pass.

A measurement written into a doc names the trunk commit it was built on and the branch commit's subject, never a branch hash. Capture it after the branch's last rebase before hand-off; when the branch is rebased after the capture, recapture on the new merge base, or keep the capture's trunk commit in the doc and name the measured paths the later trunk commits leave alone. Measured paths include code the timed body reaches outside the bench's module, such as the machine-config load in spending fleet discovery (`crates/rimz/src/agents/spending/discovery.rs::runtime_logins`), so trace the timed call graph before naming them. A cause it gives for a measured change cites the figure from the same run that rules out the other readings, or is written as a hypothesis.

When a change only removes work or inputs from a bench (an environment pin, a moved teardown) and a head figure reads above base, the change put work into the timed body. Find that work before the figure goes into a doc: compare the per-sample minimum and the retained allocations (allocations less deallocations) of both builds. An environment pin without a fold in setup made two `publish` benches pay a cold machine-config load in every sample, because inside a frame `crates/rimz/src/config.rs::LoadMemoKey` includes the frame's environment (outside a frame the key is the paths, working directory, and mount-view state, and a hit takes no environment snapshot).

### Comparing two trees

A base and head comparison on one target directory rebuilds RimZ at each switch of tree, over five minutes a time.

1. Commit the head tree, then build each tree once with `RIMZ_XTASK_TIMEOUT=60m cargo xtask perf --bench hotpath --no-run`: a fresh tree builds cold, past the default timeout. The build embeds the tree's git version (`crates/rimz/build.rs::emit_build_version`), so a commit after the build makes the next Cargo command rebuild it.
2. Copy the binary that its `Executable` line names.
3. Run the copies (`<copy> --bench <bench> --sample-count 20`) in the order base, head, head, base. When a bench reads slower, alternate the two binaries for eight more runs before you call it a regression: the benches' own 3 to 10 samples do not separate a change from host load.

Both builds must embed the same price book. A fresh worktree has no generated pricing snapshot and embeds an empty book ([Pricing](./model-upgrades.md#pricing-for-either-provider)), which drops the pricing load from `enrich_cached` and any bench that prices. Build both trees with `RIMZ_PRICING_JSON_PATH` set to one snapshot (the primary checkout's copy), and treat an allocation count that differs between base and head as a build mismatch until the diff explains it.

This holds for a bench that stays in process. A bench that spawns `rimz` (`hook_stop_budget`) finds the CLI two directories above its own path. A copy outside `target/release/deps/` panics starting the sandbox reaper, and a copy inside it runs whichever tree built last. Run that bench through `cargo xtask perf` on each tree.

### Live probes

- A live timing probe judged against a target (a tmux or Zellij room, a sidebar latency) runs its controls (the stock mode, the off mode) in the same session, in the same order, before you call a miss. A miss whose controls moved with it is host load.
- A live base-versus-head comparison runs both trees from checkouts whose paths have the same length. A pane's shell prompt carries the cwd, and its wrap can change what a capture shows.

### CI step times

- A CI timing comparison pairs runs whose compile step took about the same time: GitHub runners fall into two speed classes about 40% apart.
- To repeat a CI measurement in parallel, dispatch `ci.yml` on throwaway branches that each carry one distinct commit. Dispatches of the same commit share a concurrency group and run one at a time.
- Read step times with `gh run view <id> --json jobs`, and per-test times from the run's JUnit artifacts (the `nextest-junit-gate-<k>` slices and `nextest-junit-live` on GitHub).
