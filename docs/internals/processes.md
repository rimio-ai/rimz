# Processes and child lifecycles

This page holds the design rationale, accepted platform gaps, and cross-module rules for `crates/rimz/src/proc/` and `crates/rimz/src/child_process.rs`. Related process surfaces live with the subsystems that own them: system memory and pressure admission in [lsp.md](./lsp.md) and [loops.md](./harness/loops.md), temp-environment restoration in [sandbox.md](./sandbox.md#environment-pins), hosted-CLI walks in [instances.md](./agents/instances.md#recognizing-a-hosted-cli), and command-line label parsing in [sidebar.md](./sidebar/sidebar.md#process-rows).

## Spawning and detached helpers

A change that moves a child onto another spawn path under `crates/rimz/src/child_process.rs` must keep every `Command` setting the old path made: session, process group, stdin, and environment.

`crates/rimz/src/child_process.rs::spawn_detached_reaped` leaves a detached child in the caller's process group by default, so any helper that must outlive the pane its caller runs in leaves that group: either its `configure` callback sets `process_group(0)` (such as `crates/rimz/src/child_process.rs::spawn_detached_program`, `crates/rimz/src/harness/run.rs::wake_workflow_run`, `crates/rimz/src/cli/agents_cmd/exec.rs::spawn_detached_worktree_cleanup`, `crates/rimz/src/web/ttyd.rs::spawn_detached`, and workflow host starts under `crates/rimz/src/launcher/workflow_host.rs`), or the helper calls `setsid` at its own entry (such as `crates/rimz/src/sidebar_pane/host.rs::run`). A helper that calls `setsid` must not also be spawned with `process_group(0)`: `setsid` fails for a process-group leader, so the helper would keep the pane's controlling terminal.

On Linux, `crates/rimz/src/child_process.rs::spawn_hook_drainer` requests a transient systemd helper scope with `CPUWeight=1000` (`crates/rimz/src/child_process.rs::DRAINER_SCOPE_PROPERTIES`) so the hook drainer outranks busy siblings in `app.slice` without starving interactive agents, falling back to an unscoped spawn if the scope move fails or times out.

A git command bound for `crates/rimz/src/proc/bounded.rs::run_bounded_output` must be built with `crates/rimz/src/proc/mod.rs::git_command_uncounted`, because the bounded runner counts each spawn attempt itself; any other git spawn is built with `crates/rimz/src/proc/mod.rs::git_command` so subprocess performance guards count it.

## Bounded subprocesses and group kills

`crates/rimz/src/proc/bounded.rs::pump_child` leaves the child unreaped until all pipes close or the deadline expires so the kernel cannot recycle its pid before the deadline `kill` or `killpg` lands.

After all pipes close, `crates/rimz/src/proc/bounded.rs::pump_child` begins polling `try_wait` in microseconds and doubles up to its cap because an exiting child typically closes its pipes moments before becoming reapable, so a fixed millisecond sleep would penalize most successful runs.

On timeout, `crates/rimz/src/proc/bounded.rs::pump_child` drains only already-buffered pipe bytes (bounded to one default pipe buffer per stream) without waiting for EOF so a descendant that escaped the killed process group cannot hold the return past the deadline.

`crates/rimz/src/proc/mod.rs::kill_owned_group` kills a process group only when the leader's start token matches in the current PID namespace or, when the leader's start token is unreadable, a live member carries the expected environment marker, with `crates/rimz/src/proc/mod.rs::process_group_has_env` re-checking `getpgid` after reading the environment and liveness so a member that left the group while its environment and liveness were read cannot qualify. When `killpg` returns `ESRCH` and the leader's start token matched, `crates/rimz/src/proc/mod.rs::kill_owned_group` falls back to `kill` on the leader pid so a child that has not yet reached `setsid` or formed its process group is still stopped; env-only group authorization skips that fallback so a recycled leader pid is never signaled.

## Process readers and platform gaps

`crates/rimz/src/proc/mod.rs::with_read_memo` shares Linux `/proc` reads on the calling thread for one pass (`crates/rimz/src/proc/memo.rs::scope`) and clears the cache on exit or unwind so stale process state never leaks into confirmation re-pulls or callers outside a memoized pass.

On Linux, `crates/rimz/src/proc/mod.rs::read_children` relies on `CONFIG_PROC_CHILDREN` (`/proc/<pid>/task/<tid>/children`) to avoid scanning all of `/proc`, reading only the leader task when single-threaded and unioning every task thread when multi-threaded because the kernel lists each child under the thread that forked it.

On Linux, `crates/rimz/src/proc/mod.rs::parse_stat_metrics` derives `crates/rimz/src/proc/mod.rs::StatMetrics`'s `rss_kb` from `/proc/<pid>/stat`'s resident-page counter rather than opening `/proc/<pid>/status` for `VmRSS`, accepting a few-page difference invisible at display granularity to avoid a second file read per process.

On Linux, `crates/rimz/src/proc/mod.rs::real_uid` reads `/proc/<pid>/status` because `status`, `cmdline`, `comm`, and `stat` remain readable across uids (unless `/proc` is mounted with `hidepid`) while `cwd` and `environ` do not, letting elevation probes label another user's descendant without access to its private environment.

On Linux, `crates/rimz/src/proc/mod.rs::io_bytes` sums VFS `rchar` and `wchar` so page-cache reads still surface build activity, whereas `crates/rimz/src/proc/macos.rs::io_bytes` reports `sysinfo` disk totals only (excluding cached VFS, pipe, and terminal I/O) and `crates/rimz/src/proc/macos.rs::write_bytes` returns `None`.

`crates/rimz/src/proc/mod.rs::stdio_terminal` stats `/proc/<pid>/fd` links without opening them because opening another process's pty or pipe has side effects and can block, and macOS omits a descriptor reader rather than adding an `unsafe` FFI site.
