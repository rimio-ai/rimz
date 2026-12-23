//! Contributor task runner — `cargo xtask <task>`; CI can archive nextest binaries once and run
//! them without recompilation.

#![deny(clippy::print_stdout)]
#![deny(clippy::print_stderr)]

mod atlas;
mod brew;
mod build;
mod capture;
mod deadline;
mod docs_links;
mod files;
mod gates;
mod hooks;
mod invariants;
mod loop_tests;
mod palette_latency;
mod pricing;
mod prune;
mod runner;
mod rustfmt;
mod sandbox;
mod sccache;
mod screenshot;
mod session;
mod source_files;
mod spinner;
mod stress;
mod theme;

#[cfg(test)]
mod tests;

use std::env;
use std::path::Path;

use anyhow::{Result, bail};

struct TaskInfo {
    name: &'static str,
    summary: &'static str,
    runs: &'static str,
}

const TASKS: &[TaskInfo] = &[
    TaskInfo {
        name: "build",
        summary: "Build rimz and the Zellij presence plugin.",
        runs: "cargo build --workspace --all-features --locked",
    },
    TaskInfo {
        name: "build-plugin",
        summary: "Build the Zellij presence plugin wasm artifact.",
        runs: "cargo build -p rimz-presence-zellij --target wasm32-wasip1 --release --locked",
    },
    TaskInfo {
        name: "plugin-refresh",
        summary: "Rebuild and vendor the Zellij presence plugin wasm for crates.io.",
        runs: "build-plugin, then copy the wasm and write its source, blob, and rustc provenance into crates/rimz/presence/",
    },
    TaskInfo {
        name: "install",
        summary: "Build and install the host rimz binary.",
        runs: "cargo xtask stage-install, then atomically installs host rimz to ~/.cargo/bin",
    },
    TaskInfo {
        name: "install-dev",
        summary: "Build and install host rimz with off-box reporting (sentry) for dev.",
        runs: "build-plugin, host rimz with --profile profiling --features sentry and profiling RUSTFLAGS, atomically installs to ~/.cargo/bin, then best-effort uploads debug files with sentry-cli",
    },
    TaskInfo {
        name: "install-system",
        summary: "Build and install rimz for all users in /usr/local/bin (sudo).",
        runs: "cargo xtask install-system [--dev]: builds release (or install-dev profiling/sentry), then uses sudo to atomically publish /usr/local/bin/rimz",
    },
    TaskInfo {
        name: "profile-build",
        summary: "Build an optimized host rimz for perf/samply profiling.",
        runs: "build-plugin, then host rimz with --profile profiling and profiling RUSTFLAGS; writes target/profiling/rimz",
    },
    TaskInfo {
        name: "stage-install",
        summary: "Build host install artifacts.",
        runs: "build-plugin, host rimz release",
    },
    TaskInfo {
        name: "dist",
        summary: "Build packaged release archives into target/dist.",
        runs: "build-plugin, host release binary when non-Darwin, cargo zigbuild for both apple-darwin targets, tar.gz + SHA256SUMS",
    },
    TaskInfo {
        name: "brew-formula",
        summary: "Render the Homebrew tap formula from the dist checksums.",
        runs: "read target/dist/SHA256SUMS plus the RIMZ_BREW_* env, write rimz.rb atomically",
    },
    TaskInfo {
        name: "prune",
        summary: "Reclaim stale Cargo output from this target directory.",
        runs: "cargo xtask prune [--dry-run]: remove superseded units, idle incremental state, and inactive profiles, reporting files and bytes",
    },
    TaskInfo {
        name: "hooks",
        summary: "Install the tracked git hooks (pre-commit staged fmt, invariants, conform, docs-links gate).",
        runs: "git config core.hooksPath .githooks; the hook runs cargo xtask fmt --staged, invariants, atlas conform --ratchet, and docs-links",
    },
    TaskInfo {
        name: "fmt",
        summary: "Check or apply Rust formatting (including 100-column comment wrapping).",
        runs: "cargo xtask fmt: cargo fmt --all -- --check --config wrap_comments=true,comment_width=100; cargo xtask fmt --fix: format the workspace in place with the same config; cargo xtask fmt --staged: check staged Rust index copies; on refusal, format only their working copies without re-staging",
    },
    TaskInfo {
        name: "lint",
        summary: "Check formatting, then run all-feature clippy with warnings as errors.",
        runs: "cargo xtask fmt, then cargo clippy for all workspace targets with all features, denying warnings; `gate` and `checks` add both host install feature shapes without testkit",
    },
    TaskInfo {
        name: "check",
        summary: "Run a fast structural compile check across the workspace.",
        runs: "cargo check --workspace --all-targets --all-features --locked",
    },
    TaskInfo {
        name: "cross-check",
        summary: "Run CI's four cross-target type-checks with warnings denied.",
        runs: "RUSTFLAGS='-D warnings' cargo-zigbuild check -p rimz --locked for aarch64-apple-darwin (plain and --tests), x86_64-unknown-linux-musl, and aarch64-unknown-linux-gnu",
    },
    TaskInfo {
        name: "test",
        summary: "Run nextest filters, batch exact --name selections, or discover tests with --list.",
        runs: "cargo nextest run --workspace --all-features --locked [--name <test>]... [nextest filter]...; --list uses cargo nextest list; --deny-skips fails a run whose self-skip reason .config/allowed-test-skips.txt does not list",
    },
    TaskInfo {
        name: "stress",
        summary: "Loop one test's own binary under CPU load and count the failing copies.",
        runs: "cargo xtask stress <test> [--copies N] [--jobs N] [--hogs N] [--env KEY=VALUE]... [--out DIR]: build and locate the binary of the one test <test> names (as `test --name` takes it), then run --copies (400) of `<binary> --exact <test> --test-threads=1`, --jobs (2 x CPUs) at a time, in the test sandbox while --hogs (one per CPU) busy processes hold the CPUs; print the load average before and after and `failed: K/N`, keep each failing copy's output and summary.txt under --out (a fresh temp directory; one that already holds run-*.out is refused), and exit non-zero when a copy failed or the batch stopped early, whose summary counts only the copies that completed",
    },
    TaskInfo {
        name: "test-archive",
        summary: "Compile and archive workspace nextest binaries.",
        runs: "cargo nextest archive --workspace --all-features --locked --archive-file <path>",
    },
    TaskInfo {
        name: "sandbox",
        summary: "Run a command with disposable HOME, XDG, tmux, and Zellij roots.",
        runs: "sandbox [--] <command> runs in disposable roots; sandbox room --mux <tmux|zellij> [--for <duration>] holds a private room; sandbox in <root> [--cwd <dir>] [--as <@handle> | --as-ancestor <@handle>] [--] <command> joins it",
    },
    TaskInfo {
        name: "deny",
        summary: "Run cargo-deny policy checks.",
        runs: "cargo deny check -D warnings",
    },
    TaskInfo {
        name: "deps",
        summary: "Run the unused dependency check.",
        runs: "cargo machete",
    },
    TaskInfo {
        name: "vet",
        summary: "Run cargo-vet supply-chain checks.",
        runs: "cargo vet",
    },
    TaskInfo {
        name: "coverage",
        summary: "Run the instrumented nextest coverage suite.",
        runs: "scheduled instrumented suite: cargo llvm-cov nextest --lcov --output-path target/ci/coverage/lcov.info, profiles merged per binary",
    },
    TaskInfo {
        name: "semver",
        summary: "Report Rust API drift against the published crate (advisory; gates nothing).",
        runs: "cargo semver-checks",
    },
    TaskInfo {
        name: "externals",
        summary: "Run supply-chain checks that reach crates.io directly.",
        runs: "cargo deny check, then cargo vet",
    },
    TaskInfo {
        name: "perf",
        summary: "Run the divan performance benchmarks.",
        runs: "cargo bench -p rimz --features testkit --locked",
    },
    TaskInfo {
        name: "atlas",
        summary: "Measure and ratchet architecture refactor programs.",
        runs: atlas::USAGE,
    },
    TaskInfo {
        name: "invariants",
        summary: "Run repository architecture invariants.",
        runs: "grep-style invariants implemented in xtask",
    },
    TaskInfo {
        name: "docs-links",
        summary: "Check documentation links and #anchors resolve.",
        runs: "resolve every relative markdown link target and #anchor against the working tree",
    },
    TaskInfo {
        name: "loop-tests",
        summary: "Run every repository loop's Python tests (requires uv).",
        runs: "uv run --script <path> for each loops/*/tests/test_*.py, sorted, from the repository root; all files run even after a failure",
    },
    TaskInfo {
        name: "doc",
        summary: "Build workspace documentation with warnings denied.",
        runs: "RUSTDOCFLAGS='-D warnings' cargo doc --no-deps --workspace --all-features --locked",
    },
    TaskInfo {
        name: "pricing-refresh",
        summary: "Refresh the generated pricing snapshot.",
        runs: "cargo run -p rimz -- pricing-refresh, optionally with --check",
    },
    TaskInfo {
        name: "theme-refresh",
        summary: "Refresh the bundled Alacritty theme catalog.",
        runs: "fetch the iTerm2-Color-Schemes Alacritty catalog, rewrite vendored TOML plus attribution atomically",
    },
    TaskInfo {
        name: "support-report",
        summary: "Replay the adapter sample corpus into the checked-in support report, baseline, and generated tables in README.md and docs/reference/agent-support.md.",
        runs: "run `checked_in_support_report_matches_replay` via isolated nextest with `RIMZ_SUPPORT_REPORT=update` in the task sandbox env",
    },
    TaskInfo {
        name: "sample-trim",
        summary: "Minimize checked-in adapter samples against the replay trace oracle; --check fails if any sample would shrink; --dry-run lists changes without writing.",
        runs: "run `checked_in_samples_are_minimal` via isolated nextest (`--run-ignored all --no-capture`) with `RIMZ_SAMPLE_TRIM=trim|check|dry-run[:<adapter>[/<version>]]` in the task sandbox env",
    },
    TaskInfo {
        name: "support-diff",
        summary: "Diff adapter support between two sample sets; exits non-zero if any observed element is lost.",
        runs: "cargo xtask support-diff <adapter> --from <version> --to <version|dir>: run `run_support_diff_from_env` via isolated nextest (`--run-ignored all --no-capture`) with `RIMZ_SUPPORT_DIFF` in the task sandbox env",
    },
    TaskInfo {
        name: "capture",
        summary: "Drive a provider recipe in isolated homes and emit sanitized, minimized samples.",
        runs: "cargo xtask capture <adapter> [--scenario <slug>]... --out <dir> [--dry-run] [--allow-real-login]",
    },
    TaskInfo {
        name: "screenshot",
        summary: "Render sidebar ANSI captures to PNG, contact sheets, and MP4/GIF clips.",
        runs: "list, live, pane <id>, scenario <file.scn> [--at TIME], frames <dir>, sheet <dir>, or clip <dir>",
    },
    TaskInfo {
        name: "palette-latency",
        summary: "Measure palette spawn-to-first-frame latency on an isolated seeded PTY room.",
        runs: "cargo xtask palette-latency [--bin <path>]... [--runs N] [--mode cards|commands|new|keys]... [--profiles N] [--cards N] [--seed-from <dir>] [--cols C] [--rows R] [--pause-ms MS] [--json]",
    },
    TaskInfo {
        name: "gate",
        summary: "Run the fast pre-PR gate stack; --check verifies formatting instead of applying it, --keep-going runs every step and reports all failures.",
        runs: "fmt (fix, or check-only under --check), invariants, conform, docs-links, loop-tests, all-feature + install-host lint, doc, test (nextest -P gate)",
    },
    TaskInfo {
        name: "checks",
        summary: "Run the non-test CI gate stack.",
        runs: "fmt, invariants, conform, docs-links, deps, build-plugin, plugin-provenance, lint, doc",
    },
    TaskInfo {
        name: "ci",
        summary: "Run the full local CI gate stack.",
        runs: "checks, then loop-tests, then plain nextest over the workspace",
    },
];

#[derive(Debug, PartialEq, Eq)]
enum Action<'a> {
    Run { task: &'a str, args: &'a [String] },
    Help(Option<&'a str>),
}

/// Test-running tasks that re-enter `xtask` in a session of their own so every
/// test subprocess runs without a controlling terminal.
const OWN_SESSION_TASKS: &[&str] = &[
    "gate",
    "test",
    "stress",
    "coverage",
    "ci",
    "loop-tests",
    "support-report",
    "sample-trim",
    "support-diff",
    "capture",
];

fn should_reenter_own_session(in_session: bool, action: &Action<'_>) -> bool {
    !in_session && matches!(action, Action::Run { task, .. } if OWN_SESSION_TASKS.contains(task))
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if sandbox::run_reaper_mode(&args)? {
        return Ok(());
    }
    if capture::run_recorder_mode(&args)? {
        return Ok(());
    }
    if palette_latency::run_pty_exec_mode(&args)? {
        return Ok(());
    }
    stress::run_hog_mode(&args);
    let (in_session, task_args) = match session::parse_in_session(&args)? {
        Some((outer_pid, rest)) => {
            session::enter(outer_pid)?;
            (true, rest)
        }
        None => (false, args.as_slice()),
    };
    match parse_args(task_args)? {
        action @ Action::Run { .. } if should_reenter_own_session(in_session, &action) => {
            let code = session::run_in_own_session(&args)?;
            std::process::exit(code);
        }
        Action::Run { task, args } => {
            let root = runner::workspace_root()?;
            deadline::arm(task)?;
            run_task(task, args, &root)
        }
        Action::Help(None) => {
            print_xtask_help();
            Ok(())
        }
        Action::Help(Some(task)) => print_task_help(task),
    }
}

fn parse_args(args: &[String]) -> Result<Action<'_>> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Action::Run {
            task: "ci",
            args: &[],
        });
    };

    if is_help_flag(first) {
        if args.len() == 1 {
            return Ok(Action::Help(None));
        }
        bail!("root help takes no arguments");
    }

    if first == "help" {
        return match args {
            [_] => Ok(Action::Help(None)),
            [_, task] => Ok(Action::Help(Some(task.as_str()))),
            _ => bail!("help takes at most one task name"),
        };
    }

    if args.iter().skip(1).any(|arg| is_help_flag(arg)) {
        if args.len() == 2 {
            return Ok(Action::Help(Some(first)));
        }
        if task_accepts_args(first) {
            return Ok(Action::Run {
                task: first,
                args: &args[1..],
            });
        }
        bail!("xtask `{first}` help takes no other arguments");
    }

    if args.len() > 1 && !task_accepts_args(first) {
        bail!("xtask `{first}` takes no arguments; run `cargo xtask {first} --help`");
    }

    Ok(Action::Run {
        task: first,
        args: &args[1..],
    })
}

pub(crate) fn is_help_flag(arg: &str) -> bool {
    matches!(arg, "-h" | "--help")
}

fn task_accepts_args(task: &str) -> bool {
    matches!(
        task,
        "test"
            | "fmt"
            | "stress"
            | "prune"
            | "install-system"
            | "test-archive"
            | "sandbox"
            | "perf"
            | "atlas"
            | "pricing-refresh"
            | "screenshot"
            | "palette-latency"
            | "gate"
            | "sample-trim"
            | "support-diff"
            | "capture"
    )
}

/// Verification tasks that produce no output of their own when they pass. Run
/// standalone, an empty success is indistinguishable from a crash, so each one
/// gets the same `✓ <task>` line the composite gate stack prints per step.
const QUIET_PASS_TASKS: &[&str] = &[
    "fmt",
    "lint",
    "invariants",
    "docs-links",
    "loop-tests",
    "doc",
    "deps",
    "deny",
    "vet",
];

fn run_task(task: &str, args: &[String], root: &Path) -> Result<()> {
    let result = dispatch(task, args, root);
    if result.is_ok()
        && matches!(
            task,
            "check"
                | "cross-check"
                | "test"
                | "lint"
                | "gate"
                | "checks"
                | "ci"
                | "build"
                | "test-archive"
        )
    {
        prune::automatic(root);
    }
    if result.is_ok() && QUIET_PASS_TASKS.contains(&task) {
        gates::report_task_pass(task);
    }
    result
}

fn dispatch(task: &str, args: &[String], root: &Path) -> Result<()> {
    match task {
        "build" => build::build(root),
        "build-plugin" => build::build_plugin(root),
        "plugin-refresh" => build::plugin_refresh(root),
        "install" => build::install(root),
        "install-dev" => build::install_dev(root),
        "install-system" => build::install_system(root, args),
        "profile-build" => build::profile_build(root),
        "stage-install" => build::stage_install(root).map(|_| ()),
        "dist" => build::dist(root),
        "brew-formula" => brew::brew_formula(root),
        "hooks" => hooks::install(root),
        "prune" => prune::run(root, args),
        "fmt" => match args {
            [] => gates::fmt(root),
            [arg] if arg == "--fix" => gates::fmt_fix(root),
            [arg] if arg == "--staged" => hooks::fmt_staged(root),
            _ => bail!("usage: cargo xtask fmt [--fix | --staged]"),
        },
        // Standalone `lint` is the per-commit signal, so it checks formatting
        // across the whole tree first, and runs only the all-feature
        // clippy pass; the composite stacks run `fmt` as their own step and
        // call `gates::lint` for every feature shape.
        "lint" => gates::fmt(root).and_then(|()| gates::lint_all_features(root)),
        "check" => gates::check(root),
        "cross-check" => gates::cross_check(root),
        "test" => gates::test(root, args),
        "stress" => stress::run(root, args),
        "test-archive" => gates::test_archive(root, args),
        "sandbox" => sandbox::run(root, args),
        "deny" => gates::deny(root),
        "deps" => gates::deps(root),
        "vet" => gates::vet(root),
        "coverage" => gates::coverage(root),
        "semver" => gates::semver(root),
        "externals" => gates::externals(root),
        "perf" => gates::perf(root, args),
        "atlas" => atlas::atlas(root, args),
        "invariants" => invariants::invariants(root),
        "docs-links" => docs_links::docs_links(root),
        "loop-tests" => loop_tests::loop_tests(root),
        "doc" => gates::doc(root),
        "gate" => gates::gate(root, args),
        "checks" => gates::checks(root),
        "pricing-refresh" => pricing::pricing_refresh(root, args),
        "theme-refresh" => theme::theme_refresh(root),
        "support-report" => gates::support_report(root),
        "sample-trim" => gates::sample_trim(root, args),
        "support-diff" => gates::support_diff(root, args),
        "capture" => capture::run(root, args),
        "screenshot" => screenshot::screenshot(root, args),
        "palette-latency" => palette_latency::run(root, args),
        "ci" => gates::ci(root),
        other => bail!("unknown xtask `{other}`"),
    }
}

fn task_info(name: &str) -> Option<&'static TaskInfo> {
    TASKS.iter().find(|task| task.name == name)
}

#[expect(
    clippy::print_stdout,
    reason = "xtask help text is the command's stdout contract"
)]
fn print_xtask_help() {
    println!("Contributor task runner");
    println!();
    println!("Usage:");
    println!("  cargo xtask              # run ci");
    println!("  cargo xtask <task>");
    println!("  cargo xtask <task> --help");
    println!();
    println!("Every task runs under a wall-clock budget (15m; 45m for full");
    println!("compile-and-suite passes and atlas). Set RIMZ_XTASK_TIMEOUT=45m or");
    println!("=off to change it for one run.");
    println!();
    println!(
        "Test tasks (gate, test, stress, coverage, ci, loop-tests, support-report, sample-trim,"
    );
    println!("support-diff, capture) run in a session of their own with no controlling terminal;");
    println!("SIGINT, SIGTERM, and SIGHUP are forwarded to the session's process group.");
    println!();
    println!("Tasks:");
    for task in TASKS {
        println!("  {:<15} {}", task.name, task.summary);
    }
}

#[expect(
    clippy::print_stdout,
    reason = "xtask help text is the command's stdout contract"
)]
fn print_task_help(task: &str) -> Result<()> {
    let Some(info) = task_info(task) else {
        bail!("unknown xtask `{task}`");
    };
    println!("cargo xtask {}", info.name);
    println!();
    println!("{}", info.summary);
    println!();
    println!("Runs:");
    println!("  {}", info.runs);
    Ok(())
}
