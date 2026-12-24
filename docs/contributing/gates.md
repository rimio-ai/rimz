# Gates and test profiles

The gate stack as reference: the composite tasks, each gate they run, the run budgets, the pre-commit hook, the test profiles, the environment a test run gets, the architectural invariants, and the compatibility surface. The everyday commands are in the root [AGENTS.md](../../AGENTS.md#testing). What the commands print and hide, and how to pick one test, is in [running-gates.md](./running-gates.md). The CI jobs that run these gates are in [build-and-ci.md](./build-and-ci.md#continuous-integration).

`cargo xtask <task>` is the entry point for contributor automation, and new automation lands in `xtask/`. `cargo xtask help` lists every task, and `cargo xtask help <task>` prints the command a task runs. CI runs every PR gate under `RUSTFLAGS=-D warnings`, except the plugin build, which sets its own flags. Every gate has a local `cargo xtask` equivalent, including the [cross-target checks](./running-gates.md#cross-target-checks) (`cargo xtask cross-check`).

## Composites

Four composites cover the everyday flows.

| Task | Steps, in order | Use it |
| --- | --- | --- |
| `gate` | `fmt` (fix mode), `invariants`, the conform ratchet, `docs-links`, `loop-tests`, all-feature and install-host `lint`, `doc`, `cargo nextest run --profile gate --workspace --all-features --locked` | Before a PR or hand-off |
| `checks` | `fmt` (check mode), `invariants`, the conform ratchet, `docs-links`, `deps`, `build-plugin`, `plugin-provenance`, all-feature and install-host `lint`, `doc` | The non-test gates, without the two that talk to the crates.io registry |
| `externals` | `deny`, `vet`: the gates that talk to the crates.io registry | When dependencies change |
| `ci` | `checks`, `loop-tests`, `cargo nextest run --workspace --all-features --locked` | When a change calls for full validation |

A new gate task is documented in two places: the row of each composite that runs it, and [individual gates](#individual-gates).

### `gate`

- It prints one compact line per passing step and fails fast with a trimmed excerpt and a `NEXT:` hint. `fmt`, `check`, `cross-check`, `lint`, and a captured `test` run report a failure in the same form.
- At completion it also prints `NEXT: cargo xtask cross-check` naming the matching files when a `crates/rimz` `.rs` file in the working-tree diff from the `origin/main` merge base (untracked files included) touches platform-gated or platform-crate code ([cross-target checks](./running-gates.md#cross-target-checks)). It never runs those checks itself, and on a fail-fast stop the failure's own `NEXT:` stands.
- A test step that passed only on retry adds nextest's `FLAKY` line for each flaky test.
- `--check` verifies formatting with the same rustfmt check as `cargo xtask fmt` and leaves the tree unmodified. Pass it for a run that must leave the tree untouched, such as a delegated gate.
- `--keep-going` runs every step and ends with a `gate: fail (<steps>)` line that names each failed step. The lint step runs all three clippy passes under cargo's own `--keep-going`, so one crate's compile failure does not hide another's. The test step adds nextest's `--no-fail-fast`.
- A step that cannot run at all (a spawn error, a budget overrun) ends the gate at once, with or without `--keep-going`.
- The two flags combine in either order.

### `checks`

- The steps are ordered for speed. The instant text gates (`fmt`, `invariants`, the conform ratchet, `docs-links`) run first and fail fast.
- `deps` runs on its own thread beside the compile gates.
- The compile gates (`build-plugin`, its `plugin-provenance` byte comparison, `lint`, `doc`) run one after another, because concurrent cargo builds serialize on the target-dir lock.
- `plugin-provenance` is an internal step of `checks` (and `ci`), not a standalone `cargo xtask` subcommand; outside CI, it skips the byte comparison when the local rustc differs from the one the vendored plugin records.
- It prints a per-gate timing summary to stderr.

`cargo xtask check` (singular) is a different task: the fast `cargo check --workspace --all-targets --all-features --locked` compile pass, for early iteration.

### `externals`

Both gates run, so one pass reports every signal. A vet exemption in `supply-chain/config.toml` names one exact version. A lockfile bump of an exempted crate therefore fails `vet` as an unvetted dependency until a delta audit in `supply-chain/audits.toml` certifies the step from the exempted version to the new locked one, or its `[[exemptions.<crate>]]` version moves to it.

### Past `gate`

Escalate when the change touches the matching surface:

- `cargo xtask cross-check` when a change touches platform-gated or platform-crate code ([cross-target checks](./running-gates.md#cross-target-checks)).
- `cargo xtask test -P live` when a change touches a mux backend (the `backend::` live tests) or the launch, resume, restart, molt, or rebirth paths the deep mux smokes drive (`cargo xtask test -P live -E 'binary(integration) & test(/^journey::deep::/)'`). The deep smokes run real tmux and Zellij servers with stub agents and need no provider login.
- An upgrade run when a change touches the agent wrapper, its hibernation hold, or a record that both read (`crates/rimz/src/cli/agents_cmd/exec.rs`, `crates/rimz/src/store/hibernate.rs`): a running agent keeps the wrapper of the release that launched it, and no test runs an older release's binary. Build the last release from its tag with `cargo build -p rimz --bin rimz --features testkit`, copy it to a scratch path, and [hold a room](./sandbox-rooms.md#hold-a-room) on each backend with `RIMZ_BIN` naming that copy. Start it as `target/debug/xtask sandbox room` with only system directories on `PATH`, so the room cannot reach the host's real provider CLIs. Launch one agent from the shell and one with `o` in the sidebar, which runs the room's staged build. Copy the branch build beside the old binary, rename it over, and run `rz reload`. Then wake, message, and restart each agent, once with a stub provider that starts and once with one that exits with an error.
- `cargo xtask test -P journey` for rendered journeys.
- `cargo xtask sample-trim --check` when a change touches an adapter decoder, a reader, or what replay projects ([coverage and conformance](./agent-adapters.md#coverage-and-conformance)). A pull request's CI skips it, so without it the merge queue is the first to fail on a sample key that no reader uses.
- `cargo xtask externals` when a `Cargo.toml` dependency changes, optional and feature-gated ones included.
- `cargo xtask perf` for the benches and their regression ceilings.
- `cargo xtask ci` for the checks and the full suite.
- A manual dispatch of the whole workflow on the branch (`gh workflow run ci.yml --ref <branch>`, then `gh run watch <id> --exit-status`) when the change touches live fixtures, the session-env scrub, the test sandbox, or other shared test infrastructure: a pull request's CI runs no test tier ([GitHub suites](./build-and-ci.md#github-suites)), so without it the merge queue is the first run on the CI image.

After a change to the presence plugin, run `cargo xtask plugin-refresh` before a live Zellij verification. The `backend::zellij::presence::` tests that load `presence_wasm_artifact` read the vendored `crates/rimz/presence/rimz-presence-zellij.wasm`. `cargo xtask build-plugin` compiles the plugin and leaves that file as it is.

`cargo xtask capture <adapter> [--scenario <slug>]... --out <dir> [--dry-run] [--allow-real-login]` drives a recipe under `xtask/recipes/<adapter>.toml` in isolated homes to produce sanitized, minimized samples in `<dir>` ([Capturing samples](./probes.md#capturing-samples)); `cargo xtask support-report` regenerates the checked-in adapter support report, updates the generated support-grid tables in `README.md` and `docs/reference/agent-support.md`, and appends new keys to its baseline; `cargo xtask support-diff <adapter> --from <version> --to <version|dir>` compares two sample sets of one adapter (corpus version or external corpus-shaped directory) and exits non-zero if any observed element is lost; when to run them and how to accept a loss live in [agent-adapters.md](./agent-adapters.md#coverage-and-conformance). The drift and loss tests run in `cargo xtask gate` (`agents::support_report`), alongside the sample `trim_stamp` check (`checked_in_samples_carry_valid_trim_stamps`), which rejects checked-in samples added or edited without `cargo xtask sample-trim`. Run `cargo xtask sample-trim --check [<adapter>[/<version>]]` for the full delete-and-replay no-op check (enforced in CI's `tests` group: from the `nextest-archive` in GitHub's merge queue and as a `tests` step on Gitea), or `cargo xtask sample-trim --dry-run [<adapter>[/<version>]]` to list every deletion and replacement a trim would make without writing.

## Run budgets

Two wall clocks bound a run, so a wedged compile, test process, or multiplexer costs a bounded wait.

Every task carries a budget armed at startup ([xtask/src/deadline.rs](../../xtask/src/deadline.rs)). xtask checks it while it waits on a child it started through its bounded runner. `semver` waits on `cargo semver-checks` outside that runner, so no budget ends it.

| Budget | Tasks |
| --- | --- |
| 45 minutes | `atlas`, `ci`, `checks`, `cross-check`, `lint`, `test`, `stress`, `test-archive`, `coverage`, `perf`, `semver`, `dist`, `install`, `install-dev`, `install-system`, `stage-install`, `profile-build`, `sample-trim`, `capture` |
| None | `sandbox`, `screenshot` (the operator drives them) |
| 15 minutes | Every other task, `gate` included |

On overrun the running child gets `SIGTERM`, then `SIGKILL` five seconds later, and the task fails naming the command and its elapsed time. A captured step also prints the trimmed output it collected. `RIMZ_XTASK_TIMEOUT` sets the budget for one run: `45m`, `900s`, a bare `900` for seconds, or `off` to lift it. Use it when a cold tree needs a full compile inside the gate. External `SIGINT`, `SIGTERM`, and `SIGHUP` sent to a test-running task forward to its isolated session's process group instead ([the test runner](./running-gates.md#the-test-runner)).

One test is bounded by `slow-timeout` in [.config/nextest.toml](../../.config/nextest.toml), which warns every two minutes and terminates the test at six, except `agents::support_report::trim_tests::checked_in_samples_are_minimal` and `agents::support_report::capture_finalize::run_capture_finalize_from_env`, whose overrides warn every 600 s and terminate after six periods (one hour) so `cargo xtask sample-trim` and `cargo xtask capture` finalize can minimize whole-corpus or multi-scenario runs in one test. A hung test then fails by name in the run summary. In the `gate` and `live` profiles it counts toward the three-failure stop like any other failure. The suite's slowest legitimate waits are the live spawn and lock deadlines, at 150 s and 120 s.

## Individual gates

| Task | Command | Checks |
| --- | --- | --- |
| `fmt` | `cargo fmt --all -- --check --config wrap_comments=true,comment_width=100` (`--fix` formats in place; `--staged` checks staged index copies) | Formatting, comment wrapping included |
| `lint` | `cargo xtask fmt`, then `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Formatting and clippy, with `testkit` on |
| `check` | `cargo check --workspace --all-targets --all-features --locked` | That the workspace compiles |
| `cross-check` | `cargo-zigbuild check -p rimz --locked` with `RUSTFLAGS="-D warnings"` for `aarch64-apple-darwin` (plain and `--tests`), `x86_64-unknown-linux-musl`, and `aarch64-unknown-linux-gnu` | CI's four [cross-target type-checks](./running-gates.md#cross-target-checks) |
| `test` | `cargo nextest run --workspace --all-features --locked` | The suite ([the test runner](./running-gates.md#the-test-runner)) |
| `test-archive` | `cargo nextest archive --workspace --all-features --locked --archive-file <path>` | Packages the workspace test binaries for portable execution. GitHub CI builds the gate tier with it once, and `cargo xtask test --archive-file <path> --partition <spec>` runs a slice from it |
| `docs-links` | (xtask) | Every relative inline link in a tracked Markdown file resolves to a file in the working tree, and its `#anchor` to a heading. Offline and deterministic. Reference-style links, link syntax inside code spans, and external URLs are out of scope |
| `loop-tests` | `uv run --script <file>` for each `loops/*/tests/test_*.py`, from the repository root | The repository loop tests. A failing file, no matching file, or a missing `uv` fails it |
| `doc` | `cargo doc --no-deps --workspace --all-features --locked` with `RUSTDOCFLAGS="-D warnings"` | Rustdoc warnings, broken and private intra-doc links included |
| `invariants` | (xtask) | The [architectural invariants](#architectural-invariants) |
| `deps` | `cargo machete` | Unused dependencies |
| `deny` | `cargo deny check -D warnings` | Licenses, advisories, bans, yanked crates |
| `vet` | `cargo vet --locked` | The supply-chain audit. It fetches the crates.io index directly, bypassing the runners' nexus mirror |
| `semver` | `cargo semver-checks` | Rust API drift against the published baseline. Advisory |
| `coverage` | `cargo llvm-cov clean --workspace`, then `cargo llvm-cov nextest --lcov --output-path target/ci/coverage/lcov.info --workspace --all-features --locked` with `LLVM_PROFILE_FILE_NAME=rimz-%<N>m.profraw`, which merges profiles into a pool per binary instead of one file per test process | Instrumented coverage |

### Formatting

Every `cargo xtask fmt`-family path (`fmt`, `fmt --fix`, `fmt --staged`, `lint`, `checks`, `gate`) passes `--config wrap_comments=true,comment_width=100` to rustfmt and fails if rustfmt emits its unstable-feature warning on stderr instead of applying them. Those options stay out of `rustfmt.toml`, where stable rustfmt ignores unstable keys with a warning. Format through `cargo xtask fmt --fix` (or `cargo xtask gate`) rather than bare `cargo fmt`; editor and rust-analyzer format-on-save read `rustfmt.toml` only, so they neither wrap new long comments nor unwrap existing ones. Wrap by hand only what rustfmt skips, such as macro calls it cannot parse (tracing's `%field` and `?field` sigils, an `if` inside `json!`), to the width of the code around it.

rustfmt can leave a whole expression as written when it cannot fit some part of it within `max_width`. This is often a closure passed as an argument, and `cargo xtask fmt` and `cargo xtask lint` still pass. When the layout of new code looks hand-made, indent one statement in a scratch copy and run `cargo xtask fmt --fix`. If the indent stays, split the body into named functions until rustfmt restores it.

### Lint

`gate` and `checks` add two clippy passes that lint the `rimz` host without `testkit`, one per install feature shape: default for `cargo xtask install`, and `sentry` for `cargo xtask install-dev`. The host passes expose dead code that test-only references can mask. Each re-checks the whole `rimz` crate, so the per-commit `lint` leaves them to the pre-PR gate.

### Loop tests

`loop-tests` needs `uv` ([install uv](https://docs.astral.sh/uv/getting-started/installation/)) and runs in `gate` and `ci`. Each repository loop task owns a directory under [loops/](../../loops/README.md), which holds the layout contract, and its schedule is declared in `.rimz/config.toml`. The [Dependabot loop runbook](./dependabot-loop.md) owns the loop that launches a worktree-isolated `spot` team for failed Dependabot updates.

### Rustdoc

The `doc` task replaces inherited rustdoc flags, `CARGO_ENCODED_RUSTDOCFLAGS` included, so they cannot weaken the gate. A link to a `#[doc(hidden)]` item emits neither a page nor a warning: use plain backticks for it, and inspect the rendered docs when you change a reference to one.

### Deny in CI

In CI `deny` runs offline: `RIMZ_DENY_OFFLINE=1` adds the global `--offline` option, and the check reads the image's baked advisory DB and a local crates.io index prepared at the canonical cache path.

### Semver checks

`cargo semver-checks` is in no gate and no CI job, and it never blocks a change. RimZ ships as a binary. The `rimz` lib target exists so the binary, tests, and benches can link the domain modules, and its Rust API carries no compatibility promise ([lib.rs](../../crates/rimz/src/lib.rs) states this). The check fires on internal refactors (a renamed error-enum field reads as a major break) and does not see the [compatibility surface](#the-compatibility-surface). Run it when a release note wants the API delta. It skips while the workspace version is `0.0.0` or while crates.io has no published `rimz` baseline.

### Coverage

The nightly and dispatch `coverage.yml` workflow runs `coverage` off the PR path, uploading `target/ci/coverage/lcov.info` and exercising the live-backend tests in the CI image with tmux and Zellij.

## The pre-commit hook

Run `cargo xtask hooks` once per clone. It points `core.hooksPath` at `.githooks/`, whose `pre-commit` shim is the only tracked hook script. The shim builds xtask, then runs four checks:

1. `cargo xtask fmt --staged`
2. `cargo xtask invariants`
3. `cargo xtask atlas conform --ratchet`
4. `cargo xtask docs-links`

The shim builds xtask first because the `cargo xtask` alias runs cargo quiet. A failed build prints cargo's output and exit status, and no check runs.

The formatting step judges only the staged index copies of Rust files, without following child modules. On refusal it formats the working copies of the refused files, unstaged hunks included, and aborts without re-staging. Review the diff, re-stage, and commit again. A working copy that is already formatted needs only re-staging. A missing or unparsable one is left alone, with the reason reported.

Plain `cargo xtask fmt`, `fmt --fix`, `lint`, `checks`, and `gate` keep their whole-tree formatting scope. The slow gates (`check`, `lint`, `test`) stay out of the hook. `git commit --no-verify` bypasses it for one commit. CI is the authoritative gate, and the hook is fast local feedback.

## Test profiles

Three named profiles in `.config/nextest.toml` partition the suite. A run with no `-P` (`cargo xtask test`, `cargo xtask ci`) uses nextest's default profile, which stops at the first failure.

| Profile | Holds | Run by |
| --- | --- | --- |
| `gate` | Deterministic non-live tests | `cargo xtask gate` |
| `live` | The mux backend-parity suites, the real-browser web suite, deep mux smokes | `cargo xtask test -P live` |
| `journey` | Non-deep rendered journeys | `cargo xtask test -P journey` |

The name filters in `.config/nextest.toml` set a test's profile, and neither its directory nor a self-skip does. A test outside `backend::` and `journey::` that drives tmux and self-skips without it (`which::which("tmux")`) runs in `gate`. To find a test's profile, match the exact name from `cargo xtask test --list <fragment>` against those filters. The shape each kind of test takes is in [rust-conventions.md](./rust-conventions.md#tests).

## Test environment

Each xtask invocation builds a sandbox for the suite before it starts a test process:

- It replaces HOME and every XDG root with disposable directories, and gives tmux and Zellij private server namespaces.
- It writes `~/.tmux.conf` with `set -g default-shell /bin/sh` under its disposable HOME, so tmux servers born in-process run default panes on `/bin/sh` rather than the host or passwd shell, and `~/.profile` with `PATH=/nonexistent/rimz-test-login-path`, so a real `/bin/sh` login shell resets `PATH` to a missing path on every host without exposing host provider CLIs. Manual sandboxes (`cargo xtask sandbox`) leave both unwritten so they keep the caller's shell and real providers.
- It mirrors its RimZ and XDG roots into `RIMZ_UNIT_TEST_RIMZ_HOME`, `RIMZ_UNIT_TEST_XDG_CONFIG_HOME`, `RIMZ_UNIT_TEST_XDG_DATA_HOME`, `RIMZ_UNIT_TEST_XDG_CACHE_HOME`, `RIMZ_UNIT_TEST_XDG_STATE_HOME`, and `RIMZ_UNIT_TEST_XDG_RUNTIME_DIR`. Library unit tests read only these keys and ignore the production root keys. With none set, a unit test uses per-process temp roots.
- It points `RIMZ_CODEX_BIN` at a path it never creates, so a test process and every session it births in-process read codex as not installed.
- It exports `RIMZ_PRICING_OFFLINE=1`, which keeps in-process spending walks off live pricing lists. A test that needs prices seeds its own fixture cache.
- It points `RIMZ_TEST_PRESSURE_ROOT` at a missing directory, so no test reads the host's PSI. A pressure test supplies its own fixture root.
- It drops `NO_COLOR`, `INVOCATION_ID`, the shell startup keys (`ENV`, `BASH_ENV`, and `ZDOTDIR`), and the ambient room session keys (`RIMZ_*` except build and test inputs, `TMUX*`, `ZELLIJ*`, and provider homes), keeping the keys the sandbox sets and leaving `SHELL` untouched.
- It removes git's repository-local variables (those `git rev-parse --local-env-vars` lists) from test processes and loop tests. This keeps fixture git inside its fixtures under `git rebase --exec` in a linked worktree.
- It pins `CARGO_HOME` and `RUSTUP_HOME` to their host values before it replaces HOME, or to the host HOME's `.cargo` and `.rustup` when they are unset, so cargo and rustup keep the host toolchain.

A bare `cargo nextest run` skips this layer, and still inherits git's local variables.

Test-running tasks also execute in a session of their own with no controlling terminal ([the test runner](./running-gates.md#the-test-runner)).

Inside the sandbox every `common::Env` and live `ZellijNamespace` owns narrower per-test roots (each seeded with the same `.profile`, in `home_root` and `runtime_root` for `Env` and in the namespace path for `ZellijNamespace`) and an independent stdin-keepalive reaper. On orderly drop and on abrupt death of the test owner alike, the reaper stops the private mux endpoints, terminates the marker-carrying descendants, and removes the roots. That fixture layer also works under bare nextest, and the xtask layer is the invocation-wide backstop.

## Architectural invariants

`cargo xtask invariants` is a grep-and-shape gate over the tracked tree. Its matches are shallow strings and `syn` AST checks, so it is a cheap trip-wire beside the type system and review, never a substitute for either. It guards boundaries the compiler can't see: hook-stdout decision-channel integrity, sidebar/store import separation, display agent-kind decision confinement under `sidebar/` and `sidebar_pane/`, spend-parser and diagnostic-write confinement, built-in support-report confinement to coverage reporting, fsync calls staying in `disk/atomic.rs`, pane-primitive use, the render snapshot clock, the sidebar image-permit mint, [UI-color provenance](../guide/theme.md#color-slots), CLI color-carrier provenance, single-home provider-brand resolution, glyph provenance, vendored presence-plugin freshness, per-item trust coverage across repository config keys, definition namespaces, and workflow inputs plus privilege visibility across every trust review surface ([trust.md § Adding a repository input](../internals/harness/trust.md#adding-a-repository-input)), the inline-test size gate, the deep-journey backend prefix that schedules a test in its live-mux group, and [the comment check](#the-comment-check). The authoritative set is the `ensure_*` list in [xtask/src/invariants.rs](../../xtask/src/invariants.rs). A new boundary lands there as an `ensure_*` check with a self-test. The greps cover Rust and Markdown alike, each `AGENTS.md` included: describe a boundary in prose and leave the banned path unwritten.

A text check passes as long as one copy of its needle survives in its span. When a change moves, splits, or duplicates code that an `ensure_*` check scans, count the needle's matches in that check's span on the merge base and on the branch. If the branch has more, anchor the check on the function that runs the guarded path, in the same change.

A boundary on who may construct a value (a permit, a grant, a proof that a check ran) is held by the compiler before any grep. Give the type a file to itself and keep its field private: a module and every module under it can write a private-field literal, so a type declared in a `mod.rs` can be forged from each child. The `ensure_*` check is then needed only for what the compiler cannot see, the call sites of the named constructor. `ImagePermit` in [pixel/permit.rs](../../crates/rimz/src/sidebar_pane/pixel/permit.rs) is the shape, with `ensure_image_permit_minted_only_by_host` holding its one mint.

### The comment check

The comment check scans tracked `.rs` files under `crates/rimz/src`, `crates/rimz/tests`, `crates/rimz-presence-zellij`, and `xtask`, and rejects every Rust comment outside the kinds [Where knowledge lives](../../AGENTS.md#where-knowledge-lives) permits.

The check reads one file's syntax at a time, not rendered output or the module tree, so it admits some comments the rule does not permit. Review and cleanup judge these by the rule:

- A doc comment on a hidden clap argument, on an `Args` struct used only through `#[command(flatten)]`, or on a schema item `rimz workflow types` leaves out.
- Any one-line comment beside a production `unwrap`, `expect`, or panic, whatever it says.
- The same comment in test-only code the check reads as production: a `#[cfg(test)]` statement, and an unmarked helper in a file that only its parent's `#[cfg(test)] mod name;` line makes test-only.

Files covered by `.config/comment-cleanup/` are skipped until cleaned. Each file in that directory lists one repo-relative file or directory prefix per line and nothing else; every line must cover at least one tracked in-scope Rust file, no file may be covered twice, and an empty area file fails the check. An absent or empty directory skips nothing.

The directory only shrinks: an area leaves it when its cleanup deletes its file from `.config/comment-cleanup/`. Storing one file per area lets parallel passes retire neighbouring areas without merge conflicts, whereas two branches deleting adjacent lines of one list file conflict.

## The conform ratchet

`cargo xtask atlas conform --ratchet` is a gate of its own, outside `invariants` ([atlas.md](./atlas.md#conform--keep-the-target) is its reference). It reads target schema v5 from the root `refactor-target.toml` and fails when dependency sites, escaping surface, or strangler counts exceed the checked-in constraints. It also fails on a target file it cannot parse and on a configured path that does not exist. It is inert when that file is absent. `--tighten` only lowers baselines and removes unused dependency admissions, and raising one is a deliberate edit of the target file.

Neither `check` nor `lint` sees it, so a change that passes both can still fail `cargo xtask gate` at its `conform` step. Run it as part of the per-commit checks whenever a change adds an item visible outside its module, widens an item's visibility, adds a module, or adds an import of one module from another. `pub(crate)` counts the same as `pub`, so narrowing visibility does not clear the gate, though it is still the right visibility to pick. How to admit a new item is in [the surface ratchet](./running-gates.md#the-surface-ratchet).

## The compatibility surface

RimZ ships as a binary, so the surface that carries a compatibility promise is the one a user or a script touches: commands and flags, `--json` output, exit codes, config keys, and persisted formats. [CHANGELOG.md](../../CHANGELOG.md) states the terms: on the 0.x line these can change between releases, and a release's "Changed" section announces a break. The `rimz` crate's Rust API is not part of that promise (`cargo semver-checks` under [individual gates](#individual-gates)).

Three checks hold that surface, all in the normal test run:

- Flags: [crates/rimz/src/cli/surface_tests.rs](../../crates/rimz/src/cli/surface_tests.rs) snapshots the built clap tree: every command with its aliases, and every flag with its long aliases, arity, defaults, accepted value names, and global/hidden status. It holds no help prose, so wording churn stays out of the diff. A failure is the review prompt. Adding a command or an optional flag is additive. Renaming or removing a flag, narrowing a value set, or changing a default breaks callers and earns a CHANGELOG entry. Accept a reviewed diff with `cargo insta accept`.
- Commands: `visible_commands_are_grouped_exactly_once` in [crates/rimz/src/cli/help.rs](../../crates/rimz/src/cli/help.rs) fails when a visible subcommand appears or disappears without moving its help group, and `every_visible_leaf_is_classified_or_excluded_with_no_stale_or_duplicate_entries` in [crates/rimz/src/cli/catalog/tests.rs](../../crates/rimz/src/cli/catalog/tests.rs) fails when a visible leaf is neither classified nor excluded in [crates/rimz/src/cli/catalog/classify.rs](../../crates/rimz/src/cli/catalog/classify.rs). Adding or removing an admitted leaf also moves the catalog size other tests pin: the leaf and entry counts in that catalog test, the count in the palette's `fixture_buffer_snapshots` snapshots under [crates/rimz/src/cli/palette/tests/snapshots](../../crates/rimz/src/cli/palette/tests/snapshots), and the `K1_MEASURE entries=<n> rows=<n>` line that `commands_exec_seam_and_isolated_history_record_forget_and_unreadable_safety` expects in [crates/rimz/src/cli/palette/tests/mod.rs](../../crates/rimz/src/cli/palette/tests/mod.rs). Run `cargo xtask test -E 'test(/^cli::(catalog|help|surface_tests|palette)::/)'` after adding or removing one.
- Persisted and wire formats: versioned formats carry their own version constants (`rimz.event.v2`, `rimz.plugin.v6`, `rimz.web.v2`, `SNAPSHOT_VERSION`, and peers), independent of the crate version. A reader refuses a record of another version and does not migrate it. A new shared machine-wide cache that rejects other versions puts its format version in its file name (`rate_limits.v<N>.json`), so builds on different versions keep separate files. `spending.json`, `provider-spending.json`, and `model_catalog.<login>.json` are the exceptions: they reject other versions under fixed names, so builds on different versions contend over one file there. The unversioned `credits.json` cache accepts additive, defaulted optional fields. The doctor integration suite pins the event-log and sidebar-plugin versions as literals, so a bump there fails a test that names the old value.

Shared files that builds of different ages rewrite whole (read, change one entry, write all), such as provider caches under `~/.rimz/cache/providers/`, lose the fields an older build does not know on every write by that build, not only at upgrade. A new optional field's absence must preserve the behavior the file had before the field existed.
