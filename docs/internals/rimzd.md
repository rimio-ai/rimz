# The background views (`dashboard` and `rimzd`)

RimZ owns two background views in a managed room, kept out of the user's focus:

- `dashboard`: a tmux window or Zellij tab holding the sidebar beside one build-following stats pane. It leads the tab order at birth (`lead: true`), and `Alt+0` or `rimz tab dashboard` shows it. A wholly closed `dashboard` stays closed under automatic repair until `rimz tab dashboard`, `rimz sidebar repair`, `rimz reload --repair`, or a later `rimz start` from outside the room.
- `rimzd`: a tmux window or Zellij tab holding the sidebar beside the room's scheduled daemon hosts (the Codex app-server broker and the Claude remote-control host), tiled side by side. It exists only while at least one daemon host is scheduled, trails the birth tabs (`lead: false`, never leading), and is reached with `rimz tab daemons` (no default keybinding). While at least one host is scheduled, automatic repair reopens an absent `rimzd` tab ([Repair](#repair)).

tmux moves a leading view (`dashboard`) back to the front on every later `rimz start` or explicit reopen while leaving `rimzd` appended; a Zellij tab added to a running session is always appended without moving the attached client's focus ([multiplexers.md](./multiplexers.md#the-background-views-and-resumed-births)).

[`daemon_view.rs`](../../crates/rimz/src/daemon_view.rs) builds both pane specifications, matches live panes against them, and repairs the difference. [`daemon_content.rs`](../../crates/rimz/src/daemon_content.rs) supervises the dashboard stats pane and wraps the Claude host. Shared build watching and in-place exec live in [`reload.rs`](../../crates/rimz/src/reload.rs). Both views have fixed panes with no `[daemon]` configuration surface ([configuration.md](../guide/configuration.md#dashboard-and-daemons-tabs)).

## What the views contain

Each view is a flat horizontal row with the sidebar on the left and its managed panes tiled side by side to the right:

```text
dashboard:  ┌─────────┬────────────────────────────────────────┐
            │ sidebar │ stats supervisor (rimz stats --refresh)│
            └─────────┴────────────────────────────────────────┘

rimzd:      ┌─────────┬──────────────────┬─────────────────────┐
            │ sidebar │ Codex broker     │ Claude host         │
            └─────────┴──────────────────┴─────────────────────┘
```

The sidebar is the room's ordinary renderer, kept to one per view by [sidebar reconcile](./multiplexers.md#one-sidebar-per-view). This module manages the other three kinds of pane, each launched from a fixed argv (`rimz` is the room's resolved RimZ binary):

| Pane | View | Argv | Present when | Runs from |
| --- | --- | --- | --- | --- |
| Stats supervisor | `dashboard` | `rimz daemon content --workspace-id <id>` | Always | Worktree root |
| Codex app-server broker | `rimzd` | `rimz codex app-server serve --workspace-id <id> --session-name <name>` | The Codex binary resolves: a non-empty `RIMZ_CODEX_BIN`, else `codex`, looked up through `PATH` | Worktree root |
| Claude remote-control host | `rimzd` | `rimz daemon host --workspace-id <id> -- env CLAUDE_CONFIG_DIR=<home> claude remote-control --spawn worktree`, or the same wrapper over `env -u CLAUDE_CONFIG_DIR claude remote-control --spawn worktree` when the room's Claude login sets no config directory | Remote control is on for Claude in this room and the readiness probe reports ready | Project root |

The broker keeps one handshaked `codex app-server` warm for context enrichment ([adapter_codex.md](./agents/adapter_codex.md#app-server-enrichment)), whatever `[remote_control] codex` says. The Claude host runs from the project root so the worktrees `--spawn worktree` creates for phone sessions hang off the canonical repository, never the room's current checkout ([remote.md](../guide/remote.md#answer-asks-from-your-phone)). Its argv and readiness checks are in [adapter_claude.md](./agents/adapter_claude.md#readiness). When neither host is scheduled, `rimzd` is omitted at birth and closed down once its managed panes exit.

## Building the specifications

Two pure functions build the `DaemonView` values the mux consumes, so birth and every repair path construct the same specifications from the same resolved facts:

- `dashboard_view_spec(rimz_bin, workspace_id, worktree_root)` returns `DaemonView { name: "dashboard", panes: [stats], lead: true }`.
- `daemons_view_spec(DaemonsViewSpecParams)` returns `Option<DaemonView>`, producing `Some(DaemonView { name: "rimzd", panes, lead: false })` when at least one host is scheduled and `None` when none is scheduled. Repair paths represent an unscheduled `rimzd` tab with `empty_daemons_view()` so disabled hosts still close.

| Input | Decides | Callers take it from |
| --- | --- | --- |
| `codex_present` | The broker pane in `rimzd` | `agents::runtime_control::installed_broker_bin` is `Some` |
| `claude_host_argv` | The Claude host pane and its argv in `rimzd` | `ReadinessSnapshot::claude_host_argv`, `Some` only when Claude remote control is on for the room and the probe returned ready |
| `project_root` | The Claude host's working directory | The workspace record |
| `worktree_root` | The dashboard stats supervisor and Codex broker working directory | The workspace record, falling back to `project_root` |
| `rimz_bin`, `workspace_id`, `session_name` | Argv tokens | The room |

Hosts are ordered broker first, then Claude, and that order is `rimzd`'s left-to-right placement order. A host is on for the room under `remote_control::room_config`: machine `[remote_control]` minus the hosts listed in the workspace record's `remote_control_off`. So a host that room birth waived gets no pane on any later repair, even though machine config enables it.

### Where start gets its readiness

At room birth, only `rimz start` and detached start request the background views (`RoomBirth::Normal`'s `background_view`). Attach and web-session entry request none and inherit whatever views exist.

Room judgment ([`room/judgment.rs`](../../crates/rimz/src/room/judgment.rs) `judge`) produces the readiness the specifications are built from. It runs `remote_control::prepare_hosts`, probes `ReadinessSnapshot`, and for each installed host that `ReadinessSnapshot::start_gate` reports blocked, it warns, turns that host off, and probes again. A fresh room records the hosts it turned off in `remote_control_off`, so they stay off for this run without asking. A live room keeps its applied policy and only warns. `RoomContext::background_views` then builds the ordered slice: `dashboard` first, followed by `rimzd` when `daemons_view_spec` returns `Some`. A `crates/rimz/src/blocker.rs::Fix` command runs later in the user's own shell rather than under the start that judged it, so it carries that start's path, named accounts, and provider home (such as `CLAUDE_CONFIG_DIR`) explicitly instead of resolving them from the working directory or defaults.

## How managed panes are identified

Managed panes are matched by their launch command, scoped strictly to the target view's name (`view.name`). A pane id names a live pane, not its managed role, and the foreground command alone cannot serve either, because the stats supervisor or the Claude host puts a child in the foreground. A pane listing offers three strings per pane, and `matching_managed_panes` accepts a pane in `view.name` when any one of them matches a marker. It does not look at whether the pane floats:

| String | Zellij | tmux |
| --- | --- | --- |
| Spawn command | The command Zellij launched the pane with | `pane_start_command` |
| Foreground command | The presence plugin's last observed command | `pane_current_command` |
| Title | The layout's pane name, set to the joined argv at birth and at repair | `@rimz_title`, set to the joined argv when repair spawns the pane |

The markers are the variants of `ManagedPaneMarker` (`command_matches_marker`). `command_marker` tries them in this order, so the first match classifies a command:

| Marker | Matches a command that | View |
| --- | --- | --- |
| `DashboardStats` | runs `rimz daemon content` with a non-empty `--workspace-id` argument, read through wrappers (`effective_argv`) | `dashboard` |
| `CodexAppServer` | has a token equal to `app-server` (`pane::APP_SERVER_MARKER`) | `rimzd` |
| `ClaudeRemoteControl` | runs `claude remote-control`, through wrappers and the `rimz daemon host ... --` envelope (`pane::command_is_claude_host`) | `rimzd` |

Token and argv matching keep commands such as `nvim remote-control.md` and `nvim daemon content` out of the managed set, and view-name scoping keeps a pane in `dashboard` from matching `rimzd` (or vice versa). It is still a trap for a user's own pane inside the same view: a command with an `app-server` token or a run of `claude remote-control` inside `rimzd`, or a `rimz daemon content --workspace-id <id>` invocation inside `dashboard`, counts as a managed pane. Reconciliation closes it as a duplicate when it is newer than the real one, and keeps it as the real one when it is older.

## How the rest of the room treats the views

Four predicates in [`pane.rs`](../../crates/rimz/src/pane.rs) classify background views and daemon hosts outside this module:

| Predicate | True when | Used by |
| --- | --- | --- |
| `is_background_view_name(name)` | `name` is `DASHBOARD_VIEW_NAME` (`"dashboard"`) or `DAEMONS_VIEW_NAME` (`"rimzd"`) | `pane_is_host`, Zellij `is_daemon_host_pane`, `pane_admits_card`, `tab_status.rs`, `sidebar/cards.rs` (`closes_nothing`), `DaemonRepairTracker` |
| `command_is_host(command)` | The command runs a daemon host: `claude remote-control`, `codex` (or a JS launcher script whose path names `codex`, such as `node .../codex/bin/codex.js`) on its `app-server` or `remote-control` subcommand, or `rimz codex app-server`, read from the program and its first argument through wrappers, JS launchers, and the `rimz daemon host ... --` envelope. A prompt or worktree path that only mentions a marker stays an agent, and the stats supervisor never matches | Zellij's `is_daemon_host_pane` (`mux/zellij/raw_pane.rs`), which also counts every pane in `dashboard` or `rimzd` and checks the spawn command for hosts that re-exec. Tab status (`sidebar/produce/tab_status.rs`), to drop hosts from a tab's work panes |
| `pane_runs_daemon_host(pane)` | The pane's spawn or foreground command passes `command_is_host` | Card admission (`pane_admits_card`) and the host reap (`store/snapshot/view/reap.rs`), to skip a daemon host wherever it sits |
| `pane_is_host(pane)` | The pane runs a daemon host, or it sits in `dashboard` or `rimzd` | The sidebar frame (`sidebar/frame.rs`), to tell a background view from a working one. tmux `reconcile_sidebars`, to mark a view occupied. `only_daemon_view`, to tell a room that has nothing but background views left |

Card admission ([`store/snapshot/panes.rs`](../../crates/rimz/src/store/snapshot/panes.rs) `pane_admits_card`) reads `pane_runs_daemon_host` and adds one rule for both background views: a pane in `dashboard` or `rimzd` admits a card only when an agent or a launched child is durably stamped on it. Both views' own infrastructure stays chrome, while an agent a user starts there remains addressable. Admission feeds rows, `rimz agents list`, and `agent_panes`, which is where message delivery binds a receiver's pane, so a pane dropped there is also a pane no message can reach.

Tab status, the sidebar bell, and sidebar close protection stay view-level across both views. `tab_status.rs` skips both `dashboard` and `rimzd`, a sidebar whose own view is either returns `BellDecision::DaemonView`, and `closes_nothing` (`cli/sidebar/cards.rs`) makes `rimz sidebar close` and `rimz sidebar close --tab` no-ops on every pane in either view. A stamped agent in either view is addressable and rendered, but gets no tab-status glyph or bell from that view.

The sidebar's remote-control health reads one fact from this module: `claude_host_present` over the frame's panes (`sidebar/enrich.rs`), which looks for `ClaudeRemoteControl` specifically in `rimzd`, the same marker repair uses.

## The stats supervisor

The dashboard pane runs `rimz daemon content --workspace-id <id>`, a hidden subcommand ([`cli/daemon.rs`](../../crates/rimz/src/cli/daemon.rs)) that runs one child, `rimz stats --refresh --hold` ([stats.md](./stats.md)), and follows verified room builds (`daemon_content::run_supervisor`). Its range and reload keys work normally, while `--hold` omits quit from the hint and makes `q` and `Ctrl-C` no-ops.

Termination uses a descendant-aware ladder (`stop_child_tree`): a child whose cgroup scope hibernation froze is thawed first (a failed thaw only warns), then `SIGTERM` goes to the child and its remembered descendants, a 300 ms grace (`CHILD_SIGNAL_GRACE`), then `SIGKILL` to survivors and their descendants. The shared stop helper remembers process start tokens before signalling, checks them before each signal to reject reused pids, and waits for the child to be reaped and descendants to stop. Orphaned descendants have no child-exit wakeup, so the helper polls them every 25 ms. It never signals the wrapper's own process group. `SIGHUP` or `SIGTERM` to the supervisor uses the same ladder. The supervisor ignores `SIGINT`, while its child shares the pane's foreground process group and ignores `Ctrl-C` under `--hold`.

When the child exits, the supervisor does not restart it; it exits with the child's exit code, or 1 when a signal killed it (`crates/rimz/src/cli/daemon.rs::run_content`). Managed panes close with their command on both backends. If another pane keeps `dashboard` open, the next repair pass respawns the stats pane; otherwise the docked sidebar self-closes as the sole remaining pane, closing the `dashboard` tab until an explicit reopen (`Alt+0`, `rimz tab dashboard`, `rimz sidebar repair`, `rimz reload --repair`) or a later `rimz start` from outside the room ([Repair](#repair)).

## Following the room build

The dashboard stats supervisor (`daemon content --workspace-id`), Codex broker (`codex app-server serve`), and Claude `daemon host` wrapper share `reload::RoomBuildFollower` (standalone `rimz loop watch` and `rimz mcp serve` use the same follower outside the background views). It watches `workspace.json` through the same `reload::RecordWatch` as the sidebar, polling its mtime once per second. It seeds the last verified build at startup and only yields an exec target when a record change names a different verified build that also differs from the running image. Ordinary record writes therefore leave even a deliberately off-target process alone. An initial mismatch, an unchanged build, an unavailable target, or a running image without a build id does nothing. Exec preserves the process and pane ids and the original OS-string arguments. A failed exec keeps the current image serving, with a freshly spawned child where needed.

The stats supervisor stops its child's process tree through the shared ladder before exec; the new image starts `rimz stats --refresh --hold` fresh from its own executable. It resolves stats from its running image's immutable staged path when it exists, rather than the room's relinkable binary, so a failed exec respawns stats on the old build. The stats signal sweep (`crates/rimz/src/mux/recovery.rs::stats_reload_candidate`) skips that child when its parent carries `daemon content` and `--workspace-id`, preventing a premature restart onto the old build. Standalone `rimz stats --refresh` dashboards still receive `SIGUSR1`.

The broker stops accepting, rejects queued requests after taking the child's lock, then kills and reaps its warm app-server and removes the socket before exec. Requests already using the child finish first. The new image starts a fresh app-server and binds the socket again.

The Claude wrapper (`daemon_content::run_host`) inherits cwd, environment, and stdio and starts Claude in the wrapper's foreground process group, so terminal input and `Ctrl-C` reach the child. The wrapper ignores `SIGINT`; each `SIGHUP` and `SIGTERM` delivery is relayed to the child's pid, followed by an unbounded wait and the child's exit code (1 for signal death). A build move uses the same descendant-aware stop helper as the stats supervisor, without the thaw: `SIGHUP` to Claude and its remembered descendants, up to ten seconds of grace (`HOST_STOP_GRACE`), then `SIGKILL` to survivors and their descendants before exec and fresh spawn. The grace allows Claude to shut down cleanly. One probe with Claude Code 2.1.312 on a logged-in Max account backs that for the host: on a build move the connected host, hosting no session, exited within about 2.2 s of `rimz reload` returning, with no `SIGKILL`, and the fresh host connected. A move while the host holds a session was not probed; a pane close with one hosted session left no process behind. An open phone session drops on reload.

A room born on an older single-`rimzd` build still carries the combined tab, and panes from before build following never follow. After upgrading, close that `rimzd` tab (RimZ reopens a clean `rimzd` tab when a room daemon is scheduled), then press `Alt+0` or run `rimz tab dashboard` to open the `dashboard` tab. A process deliberately launched from another build stays on it until the next record change; neither build following nor reload changes agent wrappers, loop runs, or `rimz shell` watchers.

## Reconciliation

`managed_pane_reconciliation` diffs one view's specification against a pane listing and returns a spawn list and a close list. For each pane in the specification, it collects the live panes in `view.name` matching that marker, ordered by pane creation ordinal:

- No match: the pane goes on the spawn list.
- One match: nothing to do.
- Several matches: the oldest survives and the rest go on the close list.

Keeping the oldest makes repeated passes stable, so two racing passes converge on the same survivor. Panes that match no marker in the specification are left alone, so a shell a user opened in the view stays.

One rule sits outside that loop. When the `rimzd` specification carries no Claude host (including `empty_daemons_view()`), every live pane in `rimzd` that matches `ClaudeRemoteControl` goes on the close list, so turning remote control off removes the pane. A `claude remote-control` session the user started inside `rimzd` is closed with it. Once the last managed pane in `rimzd` closes and no foreign pane remains, its docked sidebar self-closes and the `rimzd` tab disappears.

## Repair

`repair_daemon_view` applies one view's diff one pane at a time and returns `Converged` or `Retry`. It plans each step from an authoritative pane listing (`PaneReadConsistency::RequireAuthoritative`, with the 3-second `REPAIR_LIST_TIMEOUT`). A listing that fails or times out returns `Retry`, so cached topology never drives a close or a spawn.

### Absent-view policy

When an authoritative listing has no pane in `view.name`, `auto_open_when_absent` decides whether automatic repair opens the view or treats closure as deliberate:

- `dashboard`: returns `Converged` without opening. Closing the whole `dashboard` tab is treated as deliberate until explicit reopen (`rimz tab dashboard` / `Alt+0`, `rimz sidebar repair`, `rimz reload --repair`) or a later `rimz start` from outside the room.
- `rimzd` with at least one scheduled daemon: calls `open_absent_view`, which acquires the session's sidebar reconcile lock (2-second `AUTO_OPEN_LOCK_WAIT`), re-lists authoritatively, and calls `backend.open_background_view` if the view is still absent. A lock timeout, failed or deferred open (for example, a detached Zellij session), or `AlreadyRunning` race returns `Retry` so the next pass tries again; `Launched` returns `Converged`. If the view appeared while waiting on the lock, the pass continues into normal pane reconciliation.
- `rimzd` with no scheduled daemon (`empty_daemons_view()`): returns `Converged` without opening.

Explicit reopen runs through `reopen_daemon_view` with a `ReopenTarget`: `Dashboard` (`rimz tab dashboard`), `Daemons` (`rimz tab daemons`), or `All` (`rimz sidebar repair` and `rimz reload --repair`, which reopens a closed `dashboard` and any closed scheduled `rimzd`). Before taking the sidebar reconcile lock, resolving the workspace record, verifying the staged build, or probing readiness, it checks the cheap machine upper bound (whether Codex is installed or `machine.remote_control.enabled_for("claude")` is true): when neither can be scheduled, `ReopenTarget::Daemons` returns `ReopenOutcome::NoDaemons` immediately and `ReopenTarget::All` narrows to `ReopenTarget::Dashboard` without touching the record or build for `rimzd`. Otherwise it takes the sidebar reconcile lock, resolves the record, probes Claude readiness only when `remote_control::room_config` enables Claude for the room, re-checks absence authoritatively, then rereads the workspace record and resolves the record's staged build (the caller's binary for a record without one). An unreadable record or unverifiable build fails an active reopen (`ReopenOutcome::Failed`). For `ReopenTarget::Daemons` when no daemon is scheduled after room checks, it returns `ReopenOutcome::NoDaemons` so `rimz tab daemons` refuses with a clear message. A detached Zellij session defers the reopen without creating a tab or sidebar (`ReopenOutcome::Deferred`); repair reports the deferred reopen separately and exits 1, asking the user to attach and retry. tmux can reopen while detached. A Zellij late add during room birth uses the same deferral, logged at debug level.

### Pane repair and placement

When the view is present, closes run first, then spawns. Before closing a surplus pane that hibernation froze, `close_surplus_panes` thaws it (`harness::hibernate::thaw_pane_at`). A failed thaw or a failed close ends the pass with `Retry` before any spawn. Each spawn is then its own round trip: place one pane, wait for its marker to appear in a fresh listing (`SETTLE_ATTEMPTS`, 5 attempts, `SETTLE_POLL`, 100 ms apart), and plan the next placement from that listing. Each restored pane is an anchor for the next, so missing hosts come back side by side in specification order. A failed split or a pane that never settles ends the pass with `Retry`.

Each repair split targets the anchor and direction chosen by `spawn_anchor` in specification order:

1. `SplitDirection::Right` of the oldest live pane matching the nearest preceding marker in the view's specification.
2. With no preceding live managed pane, `SplitDirection::Left` of the oldest live pane matching the nearest following marker in the view's specification, so recreating a missing leading host (such as the Codex broker while the Claude host survives) splits the surviving host at full height instead of the narrow sidebar. tmux inserts the split left of the anchor (`split-window -h -b`, landing `sidebar | broker | claude`); Zellij's `new-pane --direction left` still places the new pane on the right (Zellij 0.45.0 source and 0.46.1 live probe), so Zellij maps `Left` to a `right` split of that following host (`sidebar | claude | broker`, preserving the surviving host without restarting it).
3. With no live managed pane in the view, `SplitDirection::Right` of the sidebar in the view.
4. With no sidebar either, `SplitDirection::Right` of the first pane in the view.

Managed panes close with their command on both backends, whether born with the view or split by repair. On tmux, `open_background_view` pins the view window (`dashboard` or `rimzd`) to `remain-on-exit off` immediately after birth, before further splits, and re-asserts the pin when `rimz start` finds an existing view. All panes in that window inherit it, including a shell the user opens there; other windows and the global setting stay untouched. The `close_on_exit` option `split_managed_pane` sets also pins a repair split's printed pane id at pane scope. A failed pin only warns.

At `rimz start`, tmux reads one pane listing before removing any retained dead panes in an existing background window. When a live pane other than sidebar chrome remains, the dead panes are swept before repair restores the missing commands. Otherwise, including when only the docked sidebar is live, the replacement window is born before the old window is removed, preserving even a session whose only window is that view. A sidebar cannot hold the old view up: removing its dead siblings would let it self-close before repair restores them. A failed sweep only warns. A user's pane-level retention inside the view still wins over the window pin, so such an exited pane stays dead until the next start sweeps it. A command that exits between window birth and the pin can likewise leave a dead pane until the next start.

## Who repairs, and when

Four callers drive repair:

| Caller | When | Scope | On `Retry` |
| --- | --- | --- | --- |
| Room birth (`room/birth.rs`, `launch_background_views`) | `rimz start` or detached start opens each requested view through `open_background_view_for_birth` (taking `sidebar_reconcile_lock` only for views `auto_open_when_absent` covers, so `rimzd` serializes against the tracker's `open_absent_view` while `dashboard` opens unlocked even when the lock is busy), then repairs any view already running (`BackgroundViewLaunch::AlreadyRunning`) after dropping the lock, or retires stale hosts on a pre-existing room with no scheduled daemons | Every requested view (`dashboard`, plus `rimzd` when scheduled); on a pre-existing room with no scheduled daemons, also runs `repair_daemon_view` with `empty_daemons_view()` to retire any stale Claude host | Discarded |
| Host tracker (`DaemonRepairTracker`) | A pass of the sidebar host's cache refresher, at most once per 30 seconds (`DAEMON_VIEW_REPAIR_TTL` in `sidebar_pane/app/cache_refresh.rs`), after that pass's cache work. The refresher skips passes while no sidebar subscribes to the host. | Both `dashboard` and `rimzd` (`repair_background_views`) | Kept pending for the next pass |
| Remote-control toggle (`remote_control::apply_runtime_toggle`) | `rimz config set remote_control.claude <bool>`, for every known workspace with a live session | The `rimzd` view, through `ensure_daemon_view_with_readiness`, so the Claude host appears (opening `rimzd` if absent) or closes at once | Discarded |
| Explicit repair (`reload::repair_live`) | `rimz sidebar repair` or `rimz reload --repair`, after sidebar reconciliation in every live room, including Supervised-born rooms, and skipped when that reconciliation found the session lock busy | Reopens wholly closed `dashboard` and scheduled `rimzd` views through `reopen_daemon_view` (`ReopenTarget::All`) | Reopen failures and lock timeouts are reported and fail the command; an unavailable listing makes no change |

The tracker and explicit reopen share `daemon_readiness`, which runs `remote_control::prepare_hosts` before `ReadinessSnapshot::probe`. When the room's host logins cannot be resolved at all (`HostLoginEnvs::for_room` fails), it warns and returns `ReadinessSnapshot::disabled()`, so `rimzd` carries no Claude host. The toggle and room judgment use the same prepare-then-probe order. Probing first would read a precondition the pass can restore, and close a working host over a gap that lasts only until the pass refills it.

### The host tracker

The tracker makes the common tick free: it rebuilds `BackgroundViewSpecs` only when its `DaemonViewInputsStamp` changes. Readiness is probed inside that rebuild, so a host whose readiness changes while every stamped input stays the same keeps its pane, or its absence, until a stamp change, a host restart, or the next `rimz start`. The shared data plane it runs on is in [state.md](./sidebar/state.md#the-room-data-plane).

| Stamp field | Source |
| --- | --- |
| `config_generation` | `MachineConfig::load_stamp_generation`, a hash over the stamped `config.toml`, `theme.toml`, and `loop.toml` and the Markdown definition, pack, and skill library paths the config loader reads |
| `workspace` | The workspace record's `project_root`, `worktree_root`, and `remote_control_off`, leaving out `updated_at`, which ordinary CLI and hook traffic rewrites |
| `rimz_bin` | Stamped path of the RimZ executable |
| `claude_bin` | Stamped path of `claude` as resolved on `PATH` |
| `codex_bin` | Stamped path of the binary `installed_broker_bin` resolves |
| `claude_settings` | Stamped path of Claude's settings file under the room's Claude login |

A rebuilt specification always gets one authoritative repair. With a stable stamp and no repair outstanding, the tracker reads the host's retained pane frame instead of the backend. The tick ends with no work and no child processes when the frame:

- is for this session
- is fresh within `EVENT_PANE_TTL` (10 seconds)
- satisfies both `specs.dashboard` and `specs.daemons` (`classify_daemon_frame`, including auto-opening an absent `rimzd` when daemons are scheduled)
- has the same set of pane ids across `dashboard` and `rimzd` as the last pass

Anything else escalates to `repair_background_views`, and a `Retry` outcome on either view keeps the repair outstanding until a later tick converges. When the workspace's state paths or record cannot be read, the tick is skipped.

## Where the code lives

| File | What it holds |
| --- | --- |
| [`daemon_view.rs`](../../crates/rimz/src/daemon_view.rs) | `dashboard` and `rimzd` specifications, markers and matching, reconciliation, absent-view policy, repair and placement, explicit reopen, shared readiness, the host tracker |
| [`daemon_view/tests.rs`](../../crates/rimz/src/daemon_view/tests.rs) | Specification, planner, reconciliation, view-scoped identity, absent-view policy, explicit reopen, thaw-before-close, and tracker tests |
| [`daemon_content.rs`](../../crates/rimz/src/daemon_content.rs) | Stats supervisor (`run_supervisor`), Claude host wrapper (`run_host`), child termination ladder, and build following |
| [`cli/daemon.rs`](../../crates/rimz/src/cli/daemon.rs) | The hidden `rimz daemon content` and `rimz daemon host` entry points and their exit codes |
| [`cli/tab.rs`](../../crates/rimz/src/cli/tab.rs), [`room/views.rs`](../../crates/rimz/src/room/views.rs) | `rimz tab dashboard` and `rimz tab daemons` CLI entry points and room-view show/reopen helpers |
| [`reload.rs`](../../crates/rimz/src/reload.rs) | Shared record watcher, room-build follower, same-process exec helper, and explicit reopen reporting |
| [`reload/tests.rs`](../../crates/rimz/src/reload/tests.rs) | Record-change verification, executable staging, and reload convergence tests |
| [`pane.rs`](../../crates/rimz/src/pane.rs) | `DASHBOARD_VIEW_NAME`, `DAEMONS_VIEW_NAME`, `is_background_view_name`, host markers, `command_is_host`, `command_is_claude_host`, `pane_runs_daemon_host`, `pane_is_host` |
| [`remote_control.rs`](../../crates/rimz/src/remote_control.rs) | `room_config`, `ReadinessSnapshot`, `prepare_hosts`, `apply_runtime_toggle` |
| [`room/judgment.rs`](../../crates/rimz/src/room/judgment.rs) | Start-time readiness and the hosts a fresh room turns off |
| [`room/mod.rs`](../../crates/rimz/src/room/mod.rs), [`room/birth.rs`](../../crates/rimz/src/room/birth.rs) | Start-time `background_views` assembly and birth-time launch and repair |
| [`sidebar_pane/app/cache_refresh.rs`](../../crates/rimz/src/sidebar_pane/app/cache_refresh.rs) | The host pass that calls `DaemonRepairTracker::maintain` |
| [`mux/mod.rs`](../../crates/rimz/src/mux/mod.rs) | `DaemonView` (`lead`), `HostPane`, `BackgroundViewOptions`, and `BackgroundViewLaunch` |
| [`mux/tmux/backend.rs`](../../crates/rimz/src/mux/tmux/backend.rs), [`mux/zellij/backend.rs`](../../crates/rimz/src/mux/zellij/backend.rs) | `open_background_view` and birth tab placement on each backend |

## Tests

The specification, planner, and reconciliation tests in `daemon_view/tests.rs` build specifications, hand them synthetic listings, and assert the next step. They cover `dashboard` leading with its `--workspace-id` stats supervisor, `rimzd` ordering the broker before Claude and omitting an empty tab, missing daemons chaining side by side in spec order (including restoring a missing leading broker with `SplitDirection::Left` against a surviving following Claude host with or without a sidebar), view-scoped identity surviving foreground command churn and requiring managed `rimz daemon content --workspace-id` argv, surplus panes thawing and closing down to the oldest, a closed `dashboard` staying closed under automatic repair while an absent scheduled `rimzd` auto-opens, birth and tracker auto-open serializing `rimzd` under `sidebar_reconcile_lock` while `dashboard` still opens at birth when the lock is busy, and `claude_host_present` staying scoped to `rimzd`. Explicit reopen tests inject the listing and opener to cover `Dashboard`, `Daemons`, and `All` targets across closed, present, `NoDaemons` (including skipping record/build resolution and readiness when no daemon can be scheduled), unavailable, failed-open, and already-running outcomes. The tracker tests drive `maintain_with` directly with injected build and repair closures, covering stamp invalidation, pane-id changes across both views, and frame classification. Unit tests in `daemon_content.rs` cover `stats_argv`, signal delivery to an unreaped child, and keeping the stats wrapper out of host markers. Integration tests in `crates/rimz/tests/integration/daemon_content.rs` prove same-pid build moves with one fresh child, fallback respawn on exec failure, off-target supervisors ignoring ordinary record writes, and host signal forwarding and bounded shutdown. `codex_broker.rs` proves the old app-server is reaped and the new socket serves; `loop_schedule.rs` proves standalone `rimz loop watch` build moves and repainting. These followers use two real executable generations with different build ids.

Run them with `cargo xtask test 'daemon_view::'` and `cargo xtask test 'daemon_content::'`, which matches both the unit and integration modules. The live-backend tests in `crates/rimz/tests/integration/backend/zellij/daemon.rs`, `crates/rimz/tests/integration/backend/tmux/layout.rs`, and `crates/rimz/tests/integration/backend/tab_commands.rs` prove leading `dashboard` and trailing side-by-side `rimzd` birth order, side-by-side repair (including restoring a missing leading broker against a surviving Claude host on tmux with and without a sidebar and on Zellij without splitting the sidebar), tmux trailing `rimzd` append after the last window with `renumber-windows off`, absent scheduled `rimzd` auto-open while closed `dashboard` stays closed, explicit reopen with focus preserved, tmux retention sweeping, and `rimz tab dashboard` / `rimz tab daemons` across both backends. Run them with `cargo xtask test -P live -E 'binary(integration) & test(/^backend::zellij::daemon::/)'`, the same filter on `backend::tmux::layout::`, and `tab_commands`. Backend placement belongs to the live-backend tier ([multiplexers.md](./multiplexers.md)).

## See also

- [configuration.md](../guide/configuration.md#dashboard-and-daemons-tabs): the fixed `dashboard` and `rimzd` views and removal of `[daemon]`.
- [tab.md](../reference/cli/tab.md): `rimz tab dashboard` and `rimz tab daemons`.
- [multiplexers.md](./multiplexers.md#the-background-views-and-resumed-births): how each backend births both views and lays out their panes.
- [stats.md](./stats.md): the dashboard stats pane.
- [adapter_codex.md](./agents/adapter_codex.md#app-server-enrichment): the broker's place in Codex enrichment.
- [adapter_claude.md](./agents/adapter_claude.md#remote-control): the Claude host and its readiness.
