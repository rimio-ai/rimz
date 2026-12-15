# Multiplexers

RimZ does not implement a terminal. Zellij and tmux already provide persistent sessions, pseudo-terminals, and pane geometry, so RimZ drives one of them through the seam in `crates/rimz/src/mux/` and keeps its own job to durable workspace state, the agent model, and the sidebar, the same on both backends ([DESIGN.md](../../DESIGN.md#invariants)).

This page is the RimZ side of the seam. Upstream surfaces are in [zellij-reference.md](../externals/mux-adapter/zellij-reference.md) and [tmux-reference.md](../externals/mux-adapter/tmux-reference.md), and user configuration is in [configuration → multiplexer room options](../guide/configuration.md#multiplexer-room-options) and the [Zellij and tmux guide](../guide/multiplexer.md).

## The division of labour

| The multiplexer owns | RimZ owns |
| --- | --- |
| Panes, tabs and windows, geometry | The durable store, its event log, and the event schema |
| The pseudo-terminal behind every pane | The agent model, messages, and runs |
| Attach, detach, scrollback, copy mode | Run and wakeup sockets, the trust gate, agent hooks |
| Session resurrection, where it exists | Rebirth: which agents come back and how |

Everything in the right column stays above `crates/rimz/src/mux/mod.rs::MuxBackend` and is identical on both backends. Three rules follow from that split. Read them before any code in this module.

**Parity is the rule, and a push channel is a latency hint.** A backend-only capability always sits over shared truth: the Zellij presence plugin and the tmux control-mode watch both push topology, but a destructive decision never rests on a push channel ([reading the room](#reading-the-room)).

**Cross-backend policy stays pure and above the backends.** The sidebar planner in [`reconcile.rs`](../../crates/rimz/src/mux/reconcile.rs), sizing arithmetic in [`width.rs`](../../crates/rimz/src/mux/width.rs), and the presence projector in [`sidebar/presence/projector.rs`](../../crates/rimz/src/sidebar/presence/projector.rs) take normalized facts and unit-test with no multiplexer installed, while each backend only collects native facts and executes native effects. Geometry convergence stays in the adapters, because Zellij repairs off-spec existing sidebars before structural execution and replaced sidebars after their old panes close, while tmux converges live sidebar geometry only after structural execution succeeds. Events reach renderers over [`wakeup/`](../../crates/rimz/src/wakeup/mod.rs), a leaf below both `mux` and `sidebar`, so `mux` never imports `sidebar`.

**Backends stay ignorant of agents.** `crates/rimz/src/mux/mod.rs::MuxBackend::open_tab` receives backend-neutral argv with agent resolution, prompts, and worktree cleanup already compiled in (`rimz agents exec ...`), so no backend knows what an agent kind or a worktree is ([the layout IR](./harness/fleet.md#the-layout-ir), [who triggers removal](./harness/worktrees.md#who-triggers-removal)).

`mux` owns the path, schema, and freshness rules of every runtime file it writes or dispatches on, even where the writer sits elsewhere: another module publishes through the owning file's helpers and never spells the path. Every bound lives with the module whose behaviour it defines; `sidebar::timing` holds only the sidebar's own cadences.

## Choosing a backend

`crates/rimz/src/mux/selection.rs::auto_detect_backend` settles on the `--mux` flag or the enclosing multiplexer's environment before it reads config, so a command run inside a live room always addresses that room. When neither is present, it reads `crates/rimz/src/config/mux.rs::MuxConfig::default` and passes it to `crates/rimz/src/mux/selection.rs::select_backend`, which treats an uninstalled configured backend as unset and resolves unset from the installed binaries with tmux as the tiebreak.

Room entry without `--mux` does not trust selection alone, because the room may live on the backend selection would not pick: `crates/rimz/src/room/session.rs::pick_mux_for_session` takes the backend that lists the recorded session. So reset tears the room down on its owner but rebirths it on the resolved default, and `crates/rimz/src/cli/reset.rs::run` runs the birth socket preflight against that default before any teardown when rebirthing.

Selection admits nothing: whether a birth may proceed is [room admission](#room-admission).

## The `MuxBackend` trait

`crates/rimz/src/mux/mod.rs::MuxBackend` is the backend-neutral command seam, and a method with a sensible cross-backend answer carries a default, so a backend implements only what it does differently and calling code stays branch-free. `ensure_clean_session` and `purge_resurrection_cache` exist because Zellij resurrects sessions and tmux does not.

### Structure calls

`crates/rimz/src/mux/mod.rs::MuxBackend::append_companion_pane` follows the [pane-zone rules](./harness/subagents.md#pane-zones), which own its uncertain errors and Zellij's accepted shrink-before-spawn edge, and no balancing or geometry confirmation follows its spawn. Placement after an anchor (`crates/rimz/src/mux/mod.rs::TabOptions::after`) is best-effort on both backends: on failure the launch continues with the view appended on tmux, or on Zellij wherever its last successful `move-tab` left it, with no rollback.

`crates/rimz/src/mux/width.rs::split_along_longer_edge` picks side-by-side or stacked for CLI-driven splits on both backends from a cell-count heuristic, while Zellij's native no-direction key path uses the terminal's real pixel ratio.

Closing or killing panes in a view with a docked sidebar leaves a working sibling standing, replaces the view, or closes the whole view (`MuxBackend::close_tab_of_pane`): a sidebar that has seen a sibling and then reads none [closes itself](./sidebar/sidebar.md#self-close), taking a tmux window with it.

### Command discipline

Every control command runs through `crates/rimz/src/mux/command.rs::CommandSpec` under a deadline, and at the bound the child is killed and the caller gets `MuxErr::Timeout`. A healthy command answers in milliseconds and most callers treat a mux failure as best-effort, so a bound degrades the caller instead of blocking it; the start path is the exception, where `rimz start` refuses instead.

`crates/rimz/src/mux/mod.rs::memoized_version`, a once-per-process local version probe that reads stdout even on a nonzero exit, runs through `crates/rimz/src/mux/command.rs::CommandSpec::output_raw_with_timeout` under `crates/rimz/src/mux/command.rs::COMMAND_TIMEOUT`, leaving `CommandSpec` with no unbounded execution method; callers that take `crates/rimz/src/mux/command.rs::CommandSpec::to_command` (such as interactive attach, remote SSH commands, and tmux's palette popup) own their own process lifetime. `crates/rimz/src/mux/command.rs::CommandSpec::output_raw_with_timeout` counts spawns, polls the child's pipes on the calling thread under one deadline, and collects its exit through a short `try_wait` backoff (`crates/rimz/src/proc/bounded.rs::pump_child`), so a fast control command returns within a fraction of a millisecond. `crates/rimz/src/mux/command.rs::CommandSpec::display_line` joins program and arguments unquoted for human status lines, and `crates/rimz/src/remote/mod.rs::display_ssh_command` owns shell-safe, pasteable quoting.

Each bound is sized by what a stuck command costs. `crates/rimz/src/mux/command.rs::COMMAND_TIMEOUT` exists because a `zellij action` client whose server died can spin on EOF instead of exiting on releases before Zellij 0.46 (exact CPU use and the original observation's release tag are unpinned). `crates/rimz/src/mux/zellij.rs::SESSION_BIRTH_TIMEOUT` is the longest because a Zellij birth client forks and boots a server from a cold binary rather than answering from a live one. `crates/rimz/src/mux/mod.rs::TAB_RENAME_TIMEOUT` stays short (far below `COMMAND_TIMEOUT`) because tab status is disposable chrome, so a stuck backend drops the rename instead of holding a worker.

Zellij adds two rules inside these bounds, a rerun of its pre-dispatch refusal and a socket check before trusting its session list ([session liveness and refusals](#session-liveness-and-refusals)).

A runtime record whose lock other writers acquire with a short bound holds no mux subprocess or other I/O of unbounded latency: read first, then lock, reload, and apply.

## Identity

### Pane and view IDs

**A view id is never the view's on-screen label.** `PaneRef.view_id` is a grouping key (tmux window id `@3`, Zellij `tab_<position>`, which shifts when an earlier tab closes), while Zellij's default tab names are number-shaped (`Tab #16`), so matching `tab_15` against a tab named "Tab #15" joins two unrelated id spaces and picks the wrong tab once any tab has closed. Resolve which view holds a pane through the pane id, and a Zellij tab action through the stable tab id (`crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::tab_for_pane_within`).

### Tab names

Tab-name ownership comes from a per-view record (`crates/rimz/src/mux/tab_name.rs::ViewNaming`, carried into `TabFrame.naming`), never from a resemblance between the tab name and pane titles. `crates/rimz/src/sidebar/produce/tab_status.rs::desired_tab_renames` projects every rename from it, and its tests pin the owner classes, founders, and survivor label. Numbered terminal views use `term-1` through `term-9` (`crates/rimz/src/pane.rs::terminal_view_name`), where the name is the view's whole identity.

Every `crates/rimz/src/mux/tab_name.rs::TabNameIntent` except `Claim` is a projection the room host applies off-thread from a frame it observed earlier, so it applies only while the tab still bears the name it was projected from: otherwise a projection from a frame that predates an in-place launch would overwrite that launch's `Claim`, and nothing would converge back. A miss is a silent `Ok`, because the next frame projects again from the current name. tmux runs the check and the rename as one command list (`crates/rimz/src/mux/tmux/window.rs::TmuxBackend::window_name_guarded_command`). Zellij has no conditional rename, so an external user rename can slip between its check and `rename-tab-by-id`.

The tmux pane listing replaces commas in window names with `_` and trims edge whitespace, so a window whose name has a comma or edge whitespace never matches its raw `#{window_name}`: such a tab gets no projected glyph, and its user-chosen name is never rewritten.

The status suffix is chrome rebuilt from projected agent state, never identity: every name comparison (comparing tab and window names on birth and resume, and view lookup by name) strips built-in and configured suffixes through `crates/rimz/src/theme/glyphs.rs::strip_status_glyph_suffix` first. A restart that replaces a founder pane enters follow mode, and the survivor label normally keeps the same profile label.

tmux keeps the ownership record in window options, so it travels with the window. Zellij keeps it in the room-runtime cache owned by [`tab_owner.rs`](../../crates/rimz/src/mux/zellij/tab_owner.rs), keyed by stable tab id, and session birth clears that file because tab and pane ids restart when a session is resurrected ([upstream](../externals/mux-adapter/zellij-reference.md#types)). Layout resume tabs wait for materialization before reading their live panes, and `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::record_layout_tab_owners` records owners once for every live tab matching a planned resume or background-view label regardless of pending-recovery confirmation, even when a namesake group is short. A presence plugin that publishes no `stable_tab_id` reads every Zellij tab as user-owned until `rimz reload` upgrades it.

### The identity pin

Session birth stamps the room's identity (`crates/rimz/src/workspace.rs::pin_env`) and the registry's adapter-enrichment environment into the session, so every pane, agent, and in-pane hook child inherits it. The [room host](./sidebar/state.md#the-room-host-and-its-attachments) is pinned by its spawner from the verified workspace record instead, and a daemon-routed hook recovers the pin from the in-pane agent process ([adapter.md](./agents/adapter.md#hooks-resolve-the-room-they-live-in)).

tmux re-asserts every session environment key on every ensure except keys in `crates/rimz/src/mux/mod.rs::SessionOptions::birth_env_keys` that the session already holds, so panes born later carry current values while a later attach from another shell cannot overwrite a birth-only value such as `crates/rimz/src/remote/browser.rs::USER_BROWSER_ENV`. Zellij ignores `birth_env_keys` because it carries the environment on the spawning client and has no post-birth re-assert, so a live Zellij session keeps its birth environment until rebirth. Birth also supplies fallback terminal environment values: tmux inserts `COLORTERM=truecolor` when `crates/rimz/src/mux/mod.rs::SessionOptions::truecolor` is set (`crates/rimz/src/mux/tmux/backend.rs::session_birth_env`), and Zellij stamps `TERM=xterm-256color` when the spawning environment has no non-empty `TERM`, such as a non-PTY birth (`crates/rimz/src/mux/zellij/sidebar.rs::birth_term`).

Server birth removes the ambient mux identity (`crates/rimz/src/mux/mod.rs::AMBIENT_MUX_ENV`, through `crates/rimz/src/mux/command.rs::CommandSpec::without_mux_context`), so a room started inside another room or multiplexer resolves its own backend, and the remote client context (`crates/rimz/src/mux/mod.rs::REMOTE_CLIENT_ENV`), so a nested `rimz start` cannot reuse the laptop's version, reconnect posture, or attach context ([remote.md](./remote.md#the-command-rimz-runs-on-the-host)). These are birth rules, not chokepoint scrubs: later in-room commands keep their pane context, and the launching `rimz start` and the Zellij attach client keep the remote context because predecessor reaping needs the attach client's lineage. Because the tmux server is shared and outlives any one session, every ensure also marks both sets for removal in its global environment, before and after `new-session` (`crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::ensure_session`).

Both chokepoints (`crates/rimz/src/mux/zellij.rs::ZellijBackend::cmd` and `crates/rimz/src/mux/tmux.rs::tmux_cmd`) give every mux child the user's `TMPDIR` back through `crates/rimz/src/mux/command.rs::CommandSpec::restore_process_user_tmpdir`: without it, a room started from an agent's pane would hand that agent's temp unit, which GC later removes, to every pane its server forks ([sandbox.md](./sandbox.md#environment-pins)). A provider temp-root variable such as `CLAUDE_CODE_TMPDIR` that the user set before the launch is dropped rather than restored, since nothing saves it.

On Zellij, `crates/rimz/src/mux/zellij/socket.rs::normalize_socket_dir` drops a `ZELLIJ_SOCKET_DIR` that names the default socket base, because Zellij 0.46 picks a different session index whenever the variable is set ([upstream session index](../externals/mux-adapter/zellij-reference.md#session-ids-and-the-session-index-046)) and the room server, RimZ's control clients, and a plain user shell must share one index. A shell that itself exports `ZELLIJ_SOCKET_DIR` at the default base reads the hashed index, so raw `zellij ls` and the command `rimz attach --print` prints miss the room there.

Panes also carry a pane-scope pin (`crates/rimz/src/workspace.rs::pane_pin_env`) through `crates/rimz/src/mux/mod.rs::TabOptions::env` and `crates/rimz/src/mux/mod.rs::ResumeTab::env`, so a re-seeded agent or a reborn `#channel` shell starts with the identity a fresh launch gets; the harness builds it from stored fields, and the backends never derive a channel from a tab label. `RIMZ_WORKTREE_PATH` is therefore no proof of an agent: shells, reborn tabs, loop fire commands, and worktree hooks carry it too.

### Pane metadata

**The parity floor for presence is foreground command plus cwd**, which both backends report; a spawn command is optional because Zellij omits it for `action new-pane` panes ([upstream](../externals/mux-adapter/zellij-reference.md#action-catalog)), and how the sidebar uses each field is in [sidebar.md → presence model](./sidebar/sidebar.md#presence-model).

Every Zellij pane source (the authoritative listing, and the plugin cache on ingest) clears a `rimz agents <spec>` launcher command (`crates/rimz/src/pane.rs::command_is_launch_chrome`) before a consumer reads it, because Zellij reports the foreground command as a full argv string. Sidebar chrome is recognized before its renderer publishes anything: on Zellij by its layout-given `rimz-sidebar` title even when Zellij omits the command fields, on tmux by that title or by a `pane_start_command` that decodes to `sidebar serve` (`crates/rimz/src/mux/tmux/options.rs::spawn_command_is_sidebar_serve`).

Neither backend reports a per-pane process start, so RimZ derives `pane_process_start` from the process backend ([`produce/panes.rs`](../../crates/rimz/src/sidebar/produce/panes.rs)) and uses it to refuse a match against a reused id: both multiplexers restart pane ids from zero with a new server ([Zellij](../externals/mux-adapter/zellij-reference.md#types), [tmux](../externals/mux-adapter/tmux-reference.md#targets-and-ids)), so a durable record naming `terminal_3` or `%3` can outlive its pane. The pane PID is only the process-walk root and the metrics binding, because it is the pane's shell, not the agent it launched; agent liveness uses the agent's own PID ([instances.md](./agents/instances.md#session-death)). `crates/rimz/src/mux/zellij/pane_pid.rs::ZellijPaneResolver` recovers a Zellij pane's root PID by matching the pane's foreground command and cwd inside the same-uid `zellij --server <socket>` process forest, climbing to the server's direct child, and claiming each resolved root once so two resolved panes do not share one; avoiding a collision with panes that already carry a PID relies on the caller pre-claiming them through `crates/rimz/src/mux/zellij/pane_pid.rs::ZellijPaneResolver::claim`.

### Outer-terminal titles

Both backends title the attached terminal with the room session and RimZ's pane identity, never a shell's OSC 0/1/2 host-and-path title: on Zellij because a layout or `new-pane --name` pane name wins over an OSC title ([upstream](../externals/mux-adapter/zellij-reference.md#layout-kdl)), and on tmux because RimZ's `set-titles-string` (`crates/rimz/src/mux/tmux/options.rs::tmux_session_options`) reads `@rimz_title`, which escape sequences cannot change, and excludes `#T` and `#{pane_title}`, which applications rewrite.

## Reading the room

Each backend has one authoritative roster (Zellij `action list-panes`, tmux `list-panes` on the managed socket) and, optionally, one push channel that keeps reads fresher (the [presence plugin](#the-zellij-presence-plugin), the [control-mode watch](#the-control-mode-presence-watch)). Client clocks and typing evidence are in [state.md → what presence data drives](./sidebar/state.md#what-presence-data-drives) and [messaging.md → four modes](./harness/messaging.md#four-modes-on-one-timing-axis).

`PaneListOptions.consistency` (`crates/rimz/src/mux/mod.rs::PaneReadConsistency`) says how far a caller trusts the push channel, and only `RequireAuthoritative` licenses a destructive decision from pane absence.

**Absence in a cache is never proof.** A listed pane proves liveness, while a missing id or an unavailable cache only permits escalation to an authoritative read (`crates/rimz/src/mux/mod.rs::MuxBackend::cached_pane_roster`).

Even a single authoritative listing (`PaneListing::authoritative`) may omit whole live tabs, so a pane missing from one listing is not proof it closed: a decision from absence needs a second signal, such as the owner process's liveness or a tab the listing names.

On Zellij a `Cached` read returns the plugin's topology. Zellij 0.46+ unloads non-shared plugins when the last client detaches ([upstream](../externals/mux-adapter/zellij-reference.md#events)), so `crates/rimz/src/mux/zellij/session.rs::ZellijBackend::cached_topology` answers a live room with no client attached from the authoritative listing whenever the cache is absent, stale, or older than `crates/rimz/src/mux/zellij.rs::CLIENT_SCOPED_CACHED_CLIENTS_FRESH`. With a client attached, and on releases before 0.46 also while detached, a `Cached` read fails while the plugin is silent, and only an authoritative read reaches Zellij's own listing.

`crates/rimz/src/mux/zellij/pane_topology.rs::pane_topology_cache_is_fresh` takes no observation floor on a wake-driven verification pull, because that wake already wrote its payload, and takes one only when a caller reacts to a newer local event (`crates/rimz/src/mux/zellij/raw_pane.rs::WidthMemo`, `crates/rimz/src/mux/zellij/session.rs::ZellijBackend::wait_for_fresh_topology`), while structural reconcile reads the live pane list.

During rebirth confirmation, `crates/rimz/src/mux/mod.rs::confirm_resume_tab_shapes` relies on recovery plans keeping team labels unique so every namesake group shares one pane shape (one-pane flat agents), reading only the first planned entry's pane count for the group ([fleet.md → rebirth](./harness/fleet.md#rebirth)).

Both push channels feed the shared projector ([division of labour](#the-division-of-labour)); which room change yields which event is in [state.md → what triggers a mux-derived event](./sidebar/state.md#what-triggers-a-mux-derived-event), and the pane-cache budget in [performance.md](./performance.md#the-fetch-worker).

## Focus

### Who is looking at what

`crates/rimz/src/mux/mod.rs::ClientView` reports which pane each attached client views, and its distinct terminal set, published as `PaneFrame.viewed_panes`, gates every side effect that depends on a human looking at a pane: unread focus clears, tab-view sweeps, notification and reminder suppression, focused-tier cadences, and background paint suspension.

The attached-client sample is the only runtime authority for focus: hidden tabs carry no RimZ focus state, `ViewState::baseline_pane` is only a local highlight and restoration hint, and no pane listing carries a per-pane focus bit, so upstream roster focus marks never enter RimZ's model, diagnostics, binding, or repair decisions.

A floating Zellij palette changes its client's pane while a tmux popup does not, so [`cli/palette/mod.rs`](../../crates/rimz/src/cli/palette/mod.rs) excludes the pane under a tmux palette from typing input (`crates/rimz/src/mux/pane_writer.rs::exclude_pane_input`) before and after the popup job. Any rule in [`typing.rs`](../../crates/rimz/src/mux/typing.rs) that reads pane terminal input (tty `atime` or bytes read) as human typing is checked on both backends against outer-terminal focus-out and focus-in (`?1004`) and against a popup or floating pane opened over the pane.

### Jumping to a pane

On tmux, `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::focus_pane` selects the pane before its window so the presence watch never sees the destination's stale active pane. On Zellij, a jump from a sidebar pane goes through the presence pipe (`crates/rimz/src/mux/zellij/presence.rs::ZellijBackend::focus_pane_via_presence_pipe_within`) because a CLI focus moves only `last_active_client` ([upstream](../externals/mux-adapter/zellij-reference.md)), so only the replica whose client views that sidebar moves.

A RimZ jump that moves an attached client is a two-phase intent in [`focus_anchor.rs`](../../crates/rimz/src/mux/focus_anchor.rs) ([state.md → verdicts](./sidebar/state.md#verdicts)). Two jumps carry no intent: the jump to the new pane after a Zellij focus-taking directional split, because no renderer's roster holds that pane yet ([focus-taking spawns](#versions-and-focus-taking-spawns)), and `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::restore_background_split_focus` when no workspace id resolves.

`crates/rimz/src/mux/focus_anchor.rs::FocusObservation` keeps only pane membership, session and client views, and the pane observation stamp, so a renderer evaluates focus intent without holding a full snapshot. `crates/rimz/src/mux/focus_anchor.rs::FrozenOrder` records the `visible` row ids beside the presentation order, so a peer renderer that adopts a shared hold keeps the same cap exemptions.

### Room keys

The sidebar's in-pane keys fire only while its pane is focused, so a room-scoped chord, which the multiplexer intercepts before the focused pane sees it, reaches the sidebar from any pane ([sidebar keys](./sidebar/sidebar.md)). `crates/rimz/src/mux/keymap.rs::register_room_keys` installs the resolved `crates/rimz/src/config/keys.rs::RoomKeymap` best-effort at room entry and reload, so a convenience key never blocks a room.

Each bundled keymap (`crates/rimz/src/config/keys.rs::BundledKeymap`) names its default prefix `default_prefix` because `prefix` is the prefix-mode table, and uses the `<prefix>` placeholder key in its mode tables so `crates/rimz/src/config/keys.rs::MachineConfig::resolve_room_keymap` substitutes the effective prefix chord after applying user overlays. `crates/rimz/src/config/keys.rs::is_terminal_control` refuses `Ctrl` with `h`, `i`, `j`, `m`, `[`, `{`, `?`, `3`, or `8` (case-insensitively) in `[keys]` prefixes, `[keys.bind]` normal and prefix bindings, `[keys.sidebar]` chords, and native `[sidebar]` `focus_key` and `zoom_key` bindings because those chords reach a program as the terminal's Enter, Esc, Tab, or Backspace byte and cannot be distinguished from that key; native `[sidebar]` `focus_key` and `zoom_key` also require `crates/rimz/src/config/keys.rs::KeyChord::is_modified`. In native room style, `crates/rimz/src/config/sidebar.rs::SidebarConfig` defaults its focus and zoom chords (`Alt+p` and `Alt+g`) to `Alt` because `Alt` chords survive the terminal and Zellij's locked mode.

On tmux, root and copy-table bindings are server-global, so the last apply wins for every room on the server. RimZ style binds each normal-mode key into `copy-mode` and `copy-mode-vi` too, so a global chord wins over a copy-mode binding while `#{pane_id}` still names the copy-mode pane. `send-keys` to a pane in a mode runs that mode table's binding of the key, which in a copy table is the prefix binding itself, so `pane.send_prefix` is guarded by `#{pane_in_mode}`. `crates/rimz/src/mux/tmux/keymap.rs::ON_SIDEBAR` mirrors `crates/rimz/src/mux/tmux/options.rs::spawn_command_is_sidebar_serve` in tmux format syntax, so `pane.split` pressed on the sidebar dispatches `rimz sidebar split` and `pane.close` and `pane.swap` never act on or against a sidebar pane. `keys.help` compiles through the same `display-popup` palette path as `palette.*` with `--mode keys`, `--client`, and `--from-pane`. Accepted gaps: only the global `prefix` and `prefix2` are checked for collisions, so a session-local prefix escapes; an unbound key after the prefix is swallowed; and a user or stock binding that a RimZ binding overwrote returns only when the server restarts.

On Zellij, the keymap travels as one encoded `keymap` configuration value that layout children and the presence pipe carry identically, since it is part of the plugin's replacement identity hash, and the plugin renders every variable string through `crates/rimz-presence-zellij/src/wire.rs::kdl_string`, never raw KDL from the wire. `keys.help` compiles to `crates/rimz-presence-zellij/src/wire/keymap.rs::Step::Palette` with mode `"keys"`, so prefix `?` opens the floating palette in Keys mode through the presence plugin's `palette` pipe handler (`crates/rimz-presence-zellij/src/engine.rs::Engine::on_palette_pipe`). RimZ never writes the user's `config.kdl`, so switching an attached client back to native style restores the stock and user map only at its next attach. Key commands and mode wakes run from the pressing client's replica independently of topology-writer authority and muting ([writer fencing](#writer-fencing)).

Modes reach the frame on the next pane produce, so a mode visit shorter than one produce can go unseen, and a stuck mode stays published until it changes. RimZ does not mask Zellij's 0.44.2 and 0.45.1 load-window mode replay, where events cached while a plugin loads can replay across clients (exact trigger sequence unpinned).

### Palette popups

`crates/rimz/src/mux/mod.rs::MuxBackend::open_popup` passes argv, never a shell command, sizes the popup once through `crates/rimz/src/mux/popup.rs::PopupSize::resolve`, and returns `crates/rimz/src/mux/mod.rs::PopupOutcome` (`Opened` or `Revealed(PaneId)`). The tmux `display-popup` client is an exception to [command discipline](#command-discipline): like attach, it has no deadline, because it lives as long as the interactive job, and tmux always reports `Opened`. Zellij's area read takes the viewport every active tab shares, since a CLI floating pane lands in the last-active client's tab, which the listing cannot name ([upstream](../externals/mux-adapter/zellij-reference.md)).

On Zellij, `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::open_popup` checks the cached pane listing for a floating pane titled `crates/rimz/src/mux/popup.rs::PALETTE_POPUP_TITLE` session-wide so a plain open pays no extra listing. On a cached match, `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::reveal_palette_pane` confirms the live palette pane through `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::find_live_palette_pane` (requiring two live `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::raw_listed_panes` absences under one shared command deadline before treating a cached match as gone) so neither a stale cache (including when another floating pane remains on that tab) nor a single omitted live listing opens a duplicate or hijacks focus. For a live palette pane, it focuses that pane directly without a preceding `show-floating-panes`, because both Zellij's plugin `focus_pane_with_id` and CLI `focus-pane-id` reveal a hidden floating layer and switch to the pane's tab on their own without letting `show-floating-panes` move focus to another last-selectable float first or toggling a visible palette hidden ([upstream](../externals/mux-adapter/zellij-reference.md)). On Zellij, sidebar palette keys (`crates/rimz/src/sidebar_pane/app/key_spawn.rs::palette_argv`) pass the sidebar's own pane via hidden `--focus-pane` alongside any selected card in `--from-pane` (tmux names the pressing client with `--client` and keeps the popup anchored to the opener), and `crates/rimz/src/cli/palette/mod.rs::resolve_palette_panes` places `--focus-pane` ahead of `--from-pane` and own pane on `crates/rimz/src/mux/mod.rs::PopupRequest::anchor_pane` while dropping Zellij plugin panes as openers (`crates/rimz/src/cli/palette/mod.rs::accepted_opener`) and skipping the own-pane opener fallback whenever hidden `--popup-child` or `--focus-pane` is set. When `PopupRequest` supplies `anchor_pane` and `runtime_paths`, focus routes through `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::focus_pane_from_within` and `crates/rimz/src/mux/zellij/presence.rs::ZellijBackend::focus_pane_via_presence_pipe_within` so the requester's client moves rather than `last_active_client`, then `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::confirm_palette_focused` verifies via `action list-clients` that focus landed on the palette and left the source pane; when presence focus did not land (or hit `PresenceBuildSkew`), or when no anchor or runtime paths were supplied, it falls back to CLI `focus-pane-id` inside the same shared deadline, inspecting exit status together with stderr so exit 2 `already focused` counts as success, a classified pane-not-found or tab-not-found exit falls through to open a new floating pane, and non-absence failures return an error without opening a duplicate.

`crates/rimz/src/cli/palette/mod.rs::popup_args` appends hidden `--popup-child` so only a popup child with its own pane id (`crates/rimz/src/mux/mod.rs::own_pane_id`) registers a private Unix datagram endpoint (`crates/rimz/src/cli/palette/tab_select.rs::TabSelectEndpoint`) in `crates/rimz/src/cli/palette/mod.rs::run_terminal` at `crates/rimz/src/disk/paths.rs::RuntimePaths::palette_socket_path` (`sock/palette.<digest>.sock`, within `crates/rimz/src/sock.rs::SockBudget`). In-terminal palettes and pane-less tmux 3.8 modal popups bind no socket, and each Zellij floating popup owns its own pane-keyed path so a second popup child keeps switching if an earlier one exits. Registration probes liveness before clearing a stale same-pane socket, absorbs bind errors so registration never fails or delays the palette, and unlinks its owned socket on drop; stale files left by a killed popup are swept by `crates/rimz/src/store/gc/collect.rs::collect_sock` alongside `wrap.<digest>.sock` and removed on room reset. `crates/rimz/src/cli/palette/mod.rs::LoopDriver::next_palette_event` reads `TabSelectEndpoint::take_latest` ahead of both coalesced pending events and terminal reads after `event::poll` wakes so keys typed after a reveal land on the new tab, and dispatches typed `crates/rimz/src/cli/palette/model.rs::PaletteEvent` selections through `crates/rimz/src/cli/palette/model.rs::PaletteState::handle_event` and `crates/rimz/src/cli/palette/model.rs::PaletteState::switch_tab` (gated by `crates/rimz/src/cli/palette/model.rs::PaletteState::drops_tab_select` so per-tab memory and same-tab no-ops hold while busy or asking requests are dropped). `run_terminal` drains and discards queued datagrams on return from `OpenExternalEditor` and `crates/rimz/src/cli/palette/mod.rs::run_terminal_handoff`, and `LoopDriver::next_palette_event` (paired with `crates/rimz/src/cli/palette/mod.rs::LoopDriver::record_tab_select_gate`) drains and discards whenever `drops_tab_select` transitions from true to false so requests queued during handoffs or busy states never apply afterwards. `crates/rimz/src/cli/palette/mod.rs::run` sends a typed tab request to the pane carried by `PopupOutcome::Revealed` when the invocation names a tab (`--repeat` sends nothing, and `--mode new --new-worktree` and `--mode worktrees` carry only their target tab), absorbing send errors and leaving the live palette's opener intact.

On Zellij the popup is an ordinary user float with no store or frame marker, and opening it reveals the tab's floating layer, so other user floats can stay shown afterward. The palette enables bracketed paste for its lifetime (`crates/rimz/src/tui.rs::TerminalModeGuard::enable_with_paste`), and suspending for the external editor (`crates/rimz/src/tui/editor.rs::edit_text`) clears stdout directly and recreates the ratatui `Terminal` on resume so both tmux popups and Zellij floating panes repaint every cell cleanly without sending an `ESC[6n]` cursor-position query. Off-path loaders keep startup and list actions off the draw path: `crates/rimz/src/cli/palette/mod.rs::LaunchLoader` loads `+`-mode setup data in the background (with non-`--repeat` `+` opens also deferring the first snapshot read past the initial draw), `--mode keys` defers its first snapshot refresh past the initial draw and reads machine config through `crates/rimz/src/config.rs::MachineConfig::load_settings_lenient` without scanning definitions, `crates/rimz/src/cli/palette/mod.rs::ClosedLoader` loads `CLOSED` rows and checks saved sessions and profile/team config on a background thread only after the first Agents frame (skipped while in `#` worktree scope), `crates/rimz/src/cli/palette/actions.rs::TeamSeatLoader` loads trusted team seat definitions for `ACTIONS`, and a lazy worker (`crates/rimz/src/cli/palette/new_draft.rs::PreviewWorker`) resolves the form's preview and queued pending-pin effort previews off the key-handling and draw paths with at most one call in flight, discarding any result for a draft that is not current. Quick settings write per-machine keys through `rimz config set` on the in-frame action runner (`crates/rimz/src/cli/palette/mod.rs::spawn_setting_write_in_frame`), re-resolve the palette's own `crates/rimz/src/cli/palette/ui/mod.rs::PaletteTheme` immediately on scheme highlight preview and after theme writes, and offer a `rimz reload` row when a room-style or keymap write changes bindings under `room.style = "rimz"`. Enter rechecks a stale preview through the same worker under its revalidation bound before launching, and the plan view reads `rimz agents explain --json` from a child (`crates/rimz/src/cli/palette/plan.rs::RunningExplain`) polled like the launch child. A launch child (`crates/rimz/src/cli/palette/launch.rs::RunningLaunch`, serving New launches, `--repeat`, refusal resumes, and card-actions `Continue` seat sequences) runs in-frame in its own Unix process group with `stdin` and `stdout` on `/dev/null`, `RIMZ_PALETTE_LAUNCH=1`, and `stderr` directed to a temp file (unlinked immediately on Unix) rather than a pipe, so `Ctrl-c` closes the palette without killing, stalling, or SIGPIPE-ing a child that outlives it. `crates/rimz/src/cli/palette/launch.rs::launch_command` strips `TMUX_PANE` and `ZELLIJ_PANE_ID` so popup launches open a new tab instead of trying to split or replace the popup; Zellij refuses directional `new-pane` splits while a floating pane is visible (`Cannot split a pane while floating panes are visible`), so `crates/rimz/src/cli/palette/new_draft.rs::validate_blocking` blocks `--new-pane` on both backends for cross-backend parity. A Zellij floating pane stays on the tab it opened in, while a tmux popup stays with its client, so any palette path that can stay open after a launch starts the agent with `--bg` (as `crates/rimz/src/cli/palette/launch.rs::ContinueSeatStep::new` does for each `Continue` seat), or the palette is left hidden on the old tab on Zellij. `crates/rimz/src/cli/palette/launch.rs::RunningLaunch` attaches the launch answer channel (`crates/rimz/src/launcher/answer_channel.rs::AnswerHost::attach`) solely to launch children (never in `crates/rimz/src/cli/palette/mod.rs::child_command`, which non-launch commands and `RunningExplain` share, clearing any inherited answer-channel environment variable, and for commands whose admitted entry forwards the room mux (`crates/rimz/src/cli/catalog/classify.rs::forwards_room_mux`, false on `remote add`, `remote update`, and `setup`, which consume `--mux` as a saved pin or setup answer) stripping root backend flags before `--` and forwarding `--mux <mux>` unless the argv carries a command-level `--mux`), so confirmation prompts, structured work-in-progress refusals, and typed launch receipts (`crates/rimz/src/launcher/answer_channel.rs::LaunchReceipt`) reach the palette in-frame while `stdin` and `stdout` stay on `/dev/null`; closing the palette drops the host end so a waiting child declines (`crates/rimz/src/launcher/mod.rs::LaunchOutcome::DECLINED_EXIT_CODE`) rather than proceeding or leaving the alternate screen. The palette's frame, keys, and launch behaviour are in [Palette](../reference/cli/palette.md).

## One sidebar per view

Every occupied view holds exactly one live sidebar pane, and `crates/rimz/src/mux/mod.rs::MuxBackend::reconcile_sidebars` converges toward that in place, without recreating the session or closing working panes. One pure planner, [`reconcile.rs`](../../crates/rimz/src/mux/reconcile.rs), plans for both backends, which supply only native add, close, and verification effects. A daemon host occupies its view, so the [background views](./rimzd.md) get the same verdicts as a working view and reconcile never closes a managed pane.

Each `crates/rimz/src/mux/reconcile.rs::ReconcileScope` has its callers: `Full` runs on attach with a fresh heartbeat, `rimz sidebar repair`, and `rimz reload --repair`; `AddMissing` runs on a launch into an existing session with no fresh heartbeat, because the heartbeat read before birth may have aged out while a sidebar still shows; `MountMissing` runs on bare `rimz reload`; and `CloseDuplicates` runs on the room host's heal. `MountMissing` skips converging the geometry of any sidebar the pass did not add (and `CloseDuplicates` only closes duplicates), while `Full` and `AddMissing` converge existing sidebars too; docking an added sidebar can still narrow, swap, or stack the work panes of its own view, so any scope that promises to move no existing pane must first list every mux command the backend's add path issues.

Each backend samples its `crates/rimz/src/mux/reconcile.rs::SidebarLivenessSource` once, after the pane listing the planner uses and before any effect, so a sidebar born before the listing returns is judged on evidence read after its birth. Accepted gap: a pane listed before its child finishes starting (tmux registers panes before fork/exec, [tmux-reference.md](../externals/mux-adapter/tmux-reference.md#command-surface), and Zellij can list a pane before its child execs, [zellij-reference.md](../externals/mux-adapter/zellij-reference.md#pane-spawn-and-listing-order)) shows no `sidebar serve` process yet and can be replaced.

Zellij repair judges width only on tabs a live client views, because hidden tabs keep detached geometry until viewed ([upstream](../externals/mux-adapter/zellij-reference.md)); renderers converge hidden tabs themselves.

Attach, explicit repair, and the heal share a per-workspace, per-`(mux, session)` reconcile lock that covers the build read, the whole backend pass, and its liveness sample, so a waiter sees the sidebar its predecessor just mounted. Attach and the heal skip a busy pass, while explicit repair waits and then reports a busy session. A `Replace` holds the lock from its add through mount proof to its closes, so the heal never closes a replacement in flight. Layout births, the tmux new-window hook, renderer self-close, and the orphan-process reap stay outside the lock.

Replacement is add-before-close: [`mount_proof.rs`](../../crates/rimz/src/mux/mount_proof.rs) waits for the new pane's current-build heartbeat, read from the room runtime paths in `SidebarPaneOptions` rather than ambient workspace resolution, before any old pane closes. A failed add leaves the sidebar the user had, a stale binary never counts as the repair, and width handed over by a closed pane never becomes the replacement's target. A pass never escalates a failure to a session rebirth: the next `Full` pass retries, and the heal retries only duplicate closes. `crates/rimz/src/mux/mod.rs::SidebarPaneOptions::refresh_ms` is a one-shot render cadence override that no record persists, so crash recovery rebuilds sidebar argv from workspace state and returns to `[sidebar].refresh_ms`.

**Heal.** The room host closes a duplicate sidebar only after it shows on two produced frames whose observations lie `FRESH_PANE_GRACE` apart, so cached topology repeating one observation never counts as a dwell. It never adds, replaces, or closes a view's last sidebar; a sidebar left alone closes itself ([self-close](./sidebar/sidebar.md#self-close)). `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::close_duplicate_sidebars` restores focus to the tab's work pane whenever attached clients share one viewed terminal pane, because closing the viewed duplicate can drop focus onto the surviving sidebar. A duplicate that cannot be closed costs one listing and one close per interval.

### Width

[`width.rs`](../../crates/rimz/src/mux/width.rs) and [`width_target.rs`](../../crates/rimz/src/mux/width_target.rs) resolve one room target from configured policy and live geometry, and [`sidebar_pane/app/width_control.rs`](../../crates/rimz/src/sidebar_pane/app/width_control.rs) converges each renderer's pane toward it. Every view receives the same permille share; only a `crates/rimz/src/mux/width.rs::SidebarTarget` and the `max_percent` bound cross the backend seam, never the percentage policy. The unpinned default widens while pets are enabled, because the pet dashboard needs the wide default. The unpinned `max_cols` default in `crates/rimz/src/config/display.rs::DisplayConfig::default` sits past the widest card tier so the split does not swallow an ultra-wide terminal.

`crates/rimz/src/mux/width.rs::detect_terminal_size` probes the invoking terminal through stdout, stderr, then stdin, and birth sizing (`crates/rimz/src/room/mod.rs::RoomSizing`) falls back to `crates/rimz/src/mux/width.rs::client_size_from_env` (`RIMZ_CLIENT_SIZE`) over SSH, so a command that can birth a room sizes a detached birth before any client attaches. `crates/rimz/src/mux/mod.rs::SessionOptions::detected_size` sizes a detached tmux birth (`-x`/`-y`) while Zellij adopts the attaching client's viewport; `crates/rimz/src/mux/mod.rs::SidebarPaneOptions::detected_view_size` seeds initial sidebar column width on tmux detached births and reconciles without an attached client and picks the initial `crates/rimz/src/mux/width.rs::SidebarTarget::zellij_step` percentage for Zellij birth and background-view layouts (`crates/rimz/src/mux/zellij/layout.rs::render_session_layout`, `crates/rimz/src/mux/zellij/layout.rs::render_background_view_layout`), while reload passes `None` because the caller's terminal is unrelated to the session's clients.

Each plane shares one width observation per backend (`crates/rimz/src/mux/zellij/raw_pane.rs::WidthMemo` and `crates/rimz/src/mux/tmux.rs::WidthMemo`), checking freshness and each caller's observation floor on every lookup rather than memoizing a verdict; `crates/rimz/src/mux/zellij/raw_pane.rs::WidthMemo` also checks session identity on every lookup, while `crates/rimz/src/mux/tmux.rs::WidthMemo` stores only a timestamped width sample with no session check.

Resolution is read-only except for birth geometry from a real terminal probe or a live viewport proven for the current event, which may rewrite the room share. Without geometry, columns use the bare cap, because a detached layout's eventual view width is unknown.

Zellij resizes only relatively, so every percentage RimZ writes sits on its 5% grid; a drag, or a percentage Zellij reassigned after a neighbouring close or a repair split, can leave an off-grid offset inside the settled band. The renderer controller and reconcile-time repair share that settled band (`crates/rimz/src/mux/width.rs::sidebar_width_off_spec`); reconcile keeps no state between invocations, so it stops after one reverse step and relies on later passes where the renderer parks. An unstamped wake envelope (every tmux event) never serves as non-structural proof evidence.

Adopting a mouse drag as a pin needs positive evidence. Accepted costs: a pure relayout that changes neither pane roster nor sibling count is adopted as a pin (recoverable with `<`, `>`, or `=`); a quiet room pays one extra layout read per manual resize; on tmux, zooming the sidebar pane itself is adopted as a drag, because `crates/rimz/src/mux/tmux.rs::WidthMemo::step` reports no zoom state; and a close plus open that keeps the sibling count and loses both typed wakes is adopted, because pulled truth tracks only the count.

### The fullscreen hold

Zellij fullscreen holds width convergence for its whole tab instead of being geometry to repair: neither repair (`crates/rimz/src/mux/zellij/backend.rs::off_spec_sidebars`) nor the renderer resizes, redocks, or adopts a drag against the fullscreen pane's override geometry or its hidden siblings' stale geometry until a topology observation clears the bit. Structural verdicts (`Add`, `Replace`, `CloseDuplicates`) apply to a fullscreen tab as usual.

## Session lifecycle

[`room/`](../../crates/rimz/src/room/AGENTS.md) owns the order of the room lifecycle; these rules span it, `mux/`, and the sidebar supervisor.

### Room admission

One mux session per project holds the room, and the room claim (`crates/rimz/src/disk/lock.rs::RoomLock` at `crates/rimz/src/disk/paths.rs::RuntimePaths::room_lock`) decides whether a birth may proceed, so a second backend or a renamed session cannot birth a rival room.

`crates/rimz/src/room/birth.rs::admit_birth` runs before hook detection, recovery inspection, and every startup prompt except the first-start multiplexer question (`crates/rimz/src/cli/first_run.rs::ask_first_start_mux`), whose answer picks the backend that admits.

A sidebar supervisor ([`supervise.rs`](../../crates/rimz/src/sidebar_pane/supervise.rs)) takes its `crates/rimz/src/disk/paths.rs::RuntimePaths::sidebar_supervisor_lock` inside its shared room hold and keeps both across host retries, so `crates/rimz/src/room/session.rs::claim_listed_room` admits a listed room whose supervisor lives while its first heartbeat is pending or its host restarts.

Only that poll trusts the supervisor lock: the fast path in `crates/rimz/src/room/birth.rs::claim_birth` and birth's handoff wait read the heartbeat alone, so a start waits behind a birth in progress.

A claimed admission is held across the startup prompts and consumed by birth; a claimless one is decided again at birth, because the sidebar it trusted may have died during the prompts.

Birth downgrades the claim to shared (`crates/rimz/src/disk/lock.rs::RoomLock::share`) right after `ensure_session`, so pane supervisors can hold it too; on Zellij `ensure_session` is a no-op and the sidebar launch creates the session under the shared claim.

A claimed birth whose sidebar launch did not fail waits a bounded time for its own sidebar heartbeat, since only that heartbeat proves the final supervisor holds the room, and the claim drops before birth returns, never across client attach.

Accepted gaps: converting a lock between exclusive and shared releases and retakes the flock on Linux and macOS, and a supervisor exec drops and retakes its hold, each leaving a brief admission gap; separate RimZ homes have separate locks.

Incompatible-room replacement (`crates/rimz/src/room/teardown.rs::IncompatibleRoom`) admits only by a zero-wait exclusive claim, with no heartbeat or supervisor-lock bypass, re-checks the layout under it, and holds it until both roots are removed.

### The pre-attach health gate

`open_sidebar` is best-effort and can be skipped or fail, so it cannot be the only thing between the user and a resurrecting attach: every managed entry gets a `crates/rimz/src/mux/mod.rs::SessionHealth` verdict from `crates/rimz/src/mux/mod.rs::MuxBackend::ensure_clean_session` (or the entry's own live probe) before presence load and attach preparation.

A Zellij session that is live in the roster but fails the native pane probe is `Unresponsive`: RimZ keeps it and refuses to attach before entering the alternate screen. tmux needs no per-session probe, because its session roster and pane queries share one server event loop.

Accepted gap: a gate error other than socket-path overflow or a command timeout attaches as-is with a warning (`crates/rimz/src/room/birth.rs::RoomContext::clean_session`).

A Zellij socket path that overflows is an environment precondition, not a health verdict, so it never offers a reset.

### Reset

`crates/rimz/src/room/teardown.rs::teardown_room` runs each step best-effort and independently, so one failure never blocks the others; it reads `crates/rimz/src/mux/mod.rs::MuxBackend::server_socket_name` before `kill_session`, because Zellij 0.46+ drops the session's index row on delete, and kills the session before the process sweep, so the only server matching that name is the corpse.

The process sweep (`crates/rimz/src/mux/recovery.rs::select_sweep_targets`) is the dangerous step, because it signals processes by heuristic. At teardown it also takes `rimz hooks` writers pinned to the workspace, since hooks can outlive their pane, and `crates/rimz/src/mux/domain.rs::ProcessDomain` is the last guard: a process in a foreign domain, or whose environment cannot be read, is spared.

`crates/rimz/src/mux/recovery.rs::kill_pids` is the shared `SIGTERM`, grace, `SIGKILL`, and bounded exit-confirmation barrier (`crates/rimz/src/mux/recovery.rs::wait_for_exit`) used by `rimz reset` orphan sweeps (`crates/rimz/src/mux/recovery.rs::sweep_orphan_processes`), `rimz reset --hard` temp-unit holder cleanup (`crates/rimz/src/room/birth.rs::RoomContext::reset_with`), `rimz reload` sidebar reaping (`crates/rimz/src/reload.rs::reap_orphan_sidebars`), and failed Zellij sidebar-add cleanup (`crates/rimz/src/mux/recovery.rs::kill_sidebar_serve_for_pane`), and its process identity tokens keep it from waiting on or escalating a reused PID. On Unix, `crates/rimz/src/mux/recovery.rs::SWEEP_GRACE` gives a well-behaved daemon time to exit before `SIGKILL` while staying short enough not to stall `rimz reset`.

Without a terminal, `rimz start` refuses a stuck room with the `rimz reset` fix instead of destroying it unattended.

### Sidebar orphan reaping

Two paths kill a sidebar process whose pane is gone, and both require authoritative absence: a cache omission only nominates a process, and an unavailable lock, a timed-out peer wait, a failed cache write, or a mux failure counts as unknown evidence that never triggers a destructive fallback.

The supervisor's pane watchdog ([`supervise.rs`](../../crates/rimz/src/sidebar_pane/supervise.rs)) exits only after `crates/rimz/src/sidebar_pane/supervise.rs::PANE_GONE_STRIKES` distinct authoritative absences, and reload and repair ([`reload.rs`](../../crates/rimz/src/reload.rs)) signal a paneless sidebar only when two `RequireAuthoritative` rosters a short delay apart both omit its pane and it proves it shares the invoker's mux namespace.

## Zellij backend

One constraint shapes this backend: **a Zellij layout applies only at session birth, and a layout is the only way to create a pane already docked left at a set size.** RimZ therefore owns the birth layout and treats everything after it as convergence: close stray sidebars by id, add a missing sidebar in place, move it left, and converge its width toward the room target.

Zellij has no tab-width query, so RimZ infers the viewport from the rightmost of at least two tiled terminal extents, excluding the detached placeholder width; a lone sidebar would measure itself, so a tab without two complete extents proves no width ([`raw_pane.rs`](../../crates/rimz/src/mux/zellij/raw_pane.rs)).

### Session liveness and refusals

Zellij's session list is not proof of liveness ([session discovery](../externals/mux-adapter/zellij-reference.md#cli-session-discovery)), so `crates/rimz/src/mux/zellij/session.rs::ZellijBackend::session_state_checked` (behind `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::session_liveness`) checks a named session with one nonblocking socket connect (`crates/rimz/src/mux/zellij/socket.rs::ZellijBackend::check_socket_connect`) before trusting `zellij list-sessions` and returns `MuxErr::SocketConnectDenied` on a denied connect (as do `list_sessions_within` and `delete_session`), whereas `crates/rimz/src/mux/zellij/session.rs::ZellijBackend::session_state` folds check errors, denied connects included, to `SessionLiveness::Absent` so birth and probe paths fail open. `crates/rimz/src/mux/zellij/parse.rs::strip_ansi` strips ANSI escape sequences from `list-sessions --no-formatting` lines because raw Unix session names can carry escape bytes and an unpinned observation of formatted output on newer releases remains unverified.

`crates/rimz/src/mux/zellij/sidebar.rs::ZellijBackend::focused_terminal_client_ids` reads a failed `list-clients` as no client for callers that only skip optional work, and a caller that must tell a dead session from a clientless one reads `client_view` through `crates/rimz/src/mux/zellij/parse.rs::terminal_client_ids`.

Every Zellij command reruns Zellij's pre-dispatch refusal of a live but busy session within its own deadline (`crates/rimz/src/mux/command.rs::RefusalRetry`); the refusal comes before anything is dispatched, so a rerun cannot repeat a side effect.

### The birth layout

Every birth tab is a left `rimz-sidebar` pane and a focused terminal, above a one-row bar unless `[mux] status_bar` resolves to `"off"`. Accepted gap: existing tabs and user-opened template tabs keep the birth choice until rebirth, so a live room can be mixed.

These details in [`layout.rs`](../../crates/rimz/src/mux/zellij/layout.rs) are load-bearing:

- The sidebar command names the workspace's stable room-bin path (`crates/rimz/src/disk/paths.rs::StatePaths::room_bin`), not one sweepable build generation, so the immutable `new_tab_template` keeps spawning working sidebars after reloads; `crates/rimz/src/workspace.rs::resolve_recorded_rimz_bin` prefers that stable link, falls back to the recorded `rimz_bin` while it exists for legacy rooms, and then falls back to the current executable.
- The sidebar pane is borderless, so sidebar hit-testing starts at row 0 while work-pane frames stay styleable, and `close_on_exit`, so the pane disappears when its process exits.
- Every sidebar percentage is a multiple of 5, because Zellij pins a fixed-size layout pane against resize and moves percentage panes in 5% steps. Accepted gap: an already-running session keeps its old template until rebirth, so its new tabs can sit off-grid within half a step until a native new-tab-key tab corrects once.
- Each tab and `new_tab_template` in `crates/rimz/src/mux/zellij/layout.rs::render_session_layout` spells an explicit focused terminal pane rather than a nested `children` placeholder, because nested `children` inside a split container leaves the placeholder unfilled beside real sibling nodes and its exact sidebar-focus behaviour on Zellij 0.44.3 remains unpinned.
- Birth holds the `--default-layout` file until `crates/rimz/src/mux/zellij/sidebar.rs::ZellijBackend::wait_for_sidebar_layout` sees the sidebar and a second terminal, because the new server reads that file after the birth client returns ([detached creation](../externals/mux-adapter/zellij-reference.md#command-line-options)).
- `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::wait_for_tab_materialized` holds a `new-tab --layout` temp file until `list-tabs` reports a selectable tiled pane in the tab, within `crates/rimz/src/mux/zellij.rs::NEW_TAB_MATERIALIZE_WINDOW`, because Zellij can publish the tab name before its screen worker mounts the panes.

### Room options and the CLI XOR problem

RimZ sets only the `pane_frames` boolean and leaves `pane_frame_style` to the user's `config.kdl` ([frame-style resolution and readback limits](../externals/mux-adapter/zellij-reference.md#configuration)).

`crates/rimz/src/mux/zellij.rs::zellij_session_options` is the one session option list, and it reaches the room through two KDL channels: the birth layout tail, because a detached birth drops session option flags ([command-line options](../externals/mux-adapter/zellij-reference.md#command-line-options)), and live plugin reconfiguration (`crates/rimz/src/mux/zellij/presence.rs::presence_plugin_identity`). The attaching client carries only client options, and never an XOR boolean as `true`, because Zellij's double merge turns any explicit XOR boolean into `false`.

The birth tail also opens with `default_mode "locked"`, outside the shared list, because Zellij saves it as the session's default mode and a live reconfigure cannot move it; every client therefore lands locked under both room styles, a hand-typed `zellij attach` included. Accepted gaps: a native-style client that presses `Ctrl+g` for Zellij's normal mode sends typed text nowhere until it returns to locked, and a running room born without the line keeps its saved default until its next birth.

[`room_settings.rs`](../../crates/rimz/src/mux/room_settings.rs) records what RimZ asserted, not confirmed Zellij readback. Accepted gaps: an absent reconfigure key keeps its live value, so removing an optional session key restores `config.kdl` control only at the next birth, and `mouse_mode` is resolved in each client's own process, so RimZ's `true` cannot override a `config.kdl` `false`.

**Serialization off by default.** Resurrection does not help a room of agents: agents and scripts cannot restore their running state, so a resurrected room comes back as a wall of suspended command panes with a dead mouse. With serialization off, a crashed server's session vanishes, the next start births a clean running room, and RimZ owns rebirth ([resume on rebirth](./sidebar/sidebar.md#resume-on-rebirth)); attach purges the room's resurrection cache as well, because a corrupt serialized layout blocks attaching to a live session.

**Session metadata off by default.** `[zellij] disable_session_metadata` stops Zellij's periodic metadata rewrite and command-discovery `ps` loop, which at roughly 100 panes on 0.44.3 costs a visible share of server CPU; `Absent` and `Exited` sessions converge through the same clean-rebirth gate, so the setting changes CPU cost, not room semantics.

### In-place repair

Zellij repair keys every view by stable tab id and verifies every step against direct `list-panes --all --json` reads, never the presence roster, because Zellij answers an action before the pane mounts ([CLI surface](../externals/mux-adapter/zellij-reference.md#top-level)); an add commits, or a replaced sidebar closes, only after the new pane mounts in the intended tab and publishes a current-build heartbeat.

`crates/rimz/src/mux/zellij/sidebar.rs::ZellijBackend::session_has_attached_client` counts a client only when one client id persists across `crates/rimz/src/mux/zellij/sidebar.rs::CLIENT_CONFIRM_WINDOW`, so transient `--create-background` bootstrap and action clients read as detached, because a false negative defers one recoverable add pass while a false positive can leak an unmounted sidebar serve pair.

`crates/rimz/src/mux/zellij/raw_pane.rs::sidebar_dock_verdict` judges a full-height left dock by a column band (every other tiled terminal in the tab starts at or right of the sidebar's width, and any pane left of it proves `SidebarDock::NestedRow`), because Zellij topology carries column extents and no split tree.

A `RequireAuthoritative` read never falls back to the topology cache, so stale truth never drives a close or a spawn; a `PreferAuthoritative` read (the producer's shrink confirmation) takes Zellij's live listing, with its `pane_command` and `pane_cwd`, and falls back to the cache only when the query fails.

RimZ pins `auto_layout=false` and `stacked_resize=true`, so `Alt+n` uses Zellij's native focused-pane split and closing a pane returns its space to the sibling it split from, and `stacked_pane_list=false`, because list mode reports a collapsed stack's full rectangle for every member and would hide each agent's own geometry. Accepted gap: repair of an arbitrary pre-existing multi-column layout only reports.

### The background views and resumed births

What fills `dashboard` and `rimzd`, how their panes are identified, and how repair reopens them are in [rimzd.md](./rimzd.md#how-managed-panes-are-identified). On Zellij 0.46+ (`crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::births_focused_tab_first`) a detached birth ignores `tab focus=true` and first attach lands on `tab_id = 0` ([layout KDL](../externals/mux-adapter/zellij-reference.md#layout-kdl)), so the birth layout puts the focused working tab first and moves `dashboard` to the front while detached; earlier releases are born in visual order.

On tmux a reopened `dashboard` moves to the front of the session while preserving the prior active window, and `rimzd` opens with `new-window -a` after the session's highest-indexed window, so it appends even when slot 0 is free.

A pane born into a background stack can start with a 0x0 tty ([action catalog](../externals/mux-adapter/zellij-reference.md#action-catalog)), so the `rimz agents exec` wrapper runs `crates/rimz/src/mux/winsize.rs::repair_zero_winsize` before any provider starts.

### Tab-switch focus repair

Zellij can restore focus to the sidebar when the user switches tabs, leaving them on chrome, so the plugin publishes a settled `switch-settled` client observation and the host judges a strand; a healthy switch never pulls a bystander off the sidebar, and automatic repair never overrides an explicit cross-tab jump ([sidebar.md](./sidebar/sidebar.md#selection-and-jump)).

### Versions and focus-taking spawns

The floor, `crates/rimz/src/mux/zellij.rs::MIN_ZELLIJ_VERSION`, is the first release with the `CommandChanged` event the plugin's foreground command needs; each later feature is gated by a `MIN_*_ZELLIJ_VERSION` constant in [`zellij.rs`](../../crates/rimz/src/mux/zellij.rs) behind a named `ZellijBackend` predicate. Session-index lookups stay ungated, because an absent index falls back to the session name.

No option key carries a version gate: every one travels as KDL, and Zellij ignores an option key it does not know instead of rejecting the document.

Accepted gap: on 0.44.x a spawn can take focus for a moment; RimZ restores the single pre-spawn client pane when it resolves one, and otherwise falls back to the lead tab or the split's target pane.

`crates/rimz/src/mux/zellij/backend.rs::confirm_tab_action` polls a tab-position probe up to `crates/rimz/src/mux/zellij.rs::FOCUS_RESTORE_ATTEMPTS` times, and `crates/rimz/src/mux/zellij/backend.rs::execute_focus_restoration` runs all configured retry attempts through `crates/rimz/src/mux/focus_anchor.rs::execute_action_with` unless superseded rather than stopping on the first `Ok` or treating a client sample that has not moved as acknowledgement, because a freshly materialized tab's screen worker can reject an immediate return action.

On Zellij 0.45+, a focus-taking directional split without `--tab-id` or `--near-current-pane` prefers the last-active client over `ZELLIJ_PANE_ID`, so a focus-taking split of a named session pane (`rimz agents resume '#lane'`, `rimz agents restart`) spawns with `--no-focus` against the exact `ZELLIJ_PANE_ID` anchor and then jumps to the printed pane id; a missing id or a failed jump costs the focus, never the placement. On 0.44.x, which has no `--no-focus`, the same split passes `--tab-id` and lands beside the client's focused pane in the anchor's tab.

### Zellij backend caveats

These are the upstream quirks the backend works around. The upstream surfaces are in the [reference](../externals/mux-adapter/zellij-reference.md).

- **Every action reply is a hint.** A printed pane or tab id precedes the mount and stdout can belong to another client, so RimZ acts on topology proof and stdout only breaks ties; cleanup closes only a live-listed new `rimz-sidebar`, and a stdout-only hint can authorize killing its attributed serve pair, never closing a pane.
- **`new-pane` can mount into a nested row.** Every add verifies the full-height left column. Accepted gaps: when the fallback split misses, the sidebar can remain misdocked at a tall view and is reported, as a lone-pane add can on 0.44.x, and a kept sidebar already nested beside a lone work pane is not replaced: close it once with floating panes hidden, then repair or attach to add a docked one on 0.45+.
- **`new-tab` drops under load.** `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::run_new_tab_confirmed` attempts `new-tab` up to `crates/rimz/src/mux/zellij.rs::NEW_TAB_ATTEMPTS` times in total, re-checking before each rerun and stopping as soon as the tab appears, because Zellij can accept the action client and drop the mutation under load.
- **A named-session action against a missing session can exit 0** (when multiple other live sessions exist and `list_sessions` succeeds). RimZ classifies the session-not-found banner on stdout or stderr as `MuxErr::SessionNotFound`, and sidebar reconcile and background-view launch defer quietly on it while the pre-attach gate owns rebirth.
- **An action that names no session cannot prove it acted**, which is why every action RimZ builds names its session (`crates/rimz/src/mux/zellij.rs::ZellijBackend::zellij_action`).
- **A pane write or capture must prove the pane is in the room.** Every pane I/O call takes the room's session; `rimz pane send` and `rimz pane capture` also check the room's authoritative listing (`crates/rimz/src/mux/mod.rs::MuxBackend::require_pane_in_session`) because a raw pane id reaches them with no lookup: on Zellij, the underlying `dump-screen -p`, `write-chars --pane-id`, and `write --pane-id` actions exit 0 when no pane holds that id ([action catalog](../externals/mux-adapter/zellij-reference.md#action-catalog)), and tmux shares the check because its pane ids reach every room on the server. On Zellij, `crates/rimz/src/mux/zellij/pane_topology.rs::PaneTopologyPane::holds_terminal` admits held and exited terminals and excludes plugin and suppressed panes, because pane I/O must target a visible terminal pane Zellij reads and writes, and the room's `stacked_pane_list false` leaves in-place replacement as the only source of a suppressed pane.
- **Paste writes are chunked.** `crates/rimz/src/mux/zellij.rs::ZELLIJ_WRITE_CHUNK` bounds each `zellij action write` call, because the action takes the payload as decimal byte arguments and a large paste would otherwise exceed the argv limit.
- **Zellij reports no pane pid**, so the presence plugin probes a terminal's root pid (`get_pane_pid`) when it joins the manifest and follows `CommandChanged` and `CwdChanged`; while the command or cwd is missing, RimZ derives it host-side from the root pid ([pane admission](./sidebar/sidebar.md#the-binding-ladder)).
- **`new-pane --direction left` places the new pane on the right** (0.45.0 source, 0.46.1 live probe), so `crates/rimz/src/mux/zellij/backend.rs::split_direction` maps `SplitDirection::Left` to a `right` split of the following pane: recreating a missing leading background host lands `sidebar | claude | broker` on Zellij where tmux lands `sidebar | broker | claude` ([rimzd.md](./rimzd.md#repair)).
- **Lead-tab focus skips plugin-only clients.** `crates/rimz/src/mux/zellij.rs::ZellijBackend::go_to_lead_tab` skips `go-to-tab` when no client is focused on a terminal pane, accepting that a client parked on a plugin UI keeps its own focus.
- **Read-only attach, detach, and fullscreen quirks.** `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::attach_readonly_command` is an ordinary attach, because Zellij has no read-only attach and web broadcast relies on `ttyd` dropping client input. `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::detach` detaches a client of the caller's own session whatever session it names, because naming another session would detach someone else's client. `crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::toggle_fullscreen` issues one server action rather than a presence pipe, because a pipe reaches every plugin copy and each unmuted copy would toggle the pane again.
- **A detached server can skip tab-cleanup lifecycle processing until the next attach**, so reconcile defers adds on detached sessions and the renderer's empty-tab self-close relies on its [unwatched backstop](./sidebar/sidebar.md#self-close).
- **A server with no config file births a setup wizard that drops `new-pane` mounts.** In production a first-time user dismisses the wizard once and reconcile retries the mount.
- **New sessions use the state directory name.** New slugs are capped (`crates/rimz/src/disk/paths.rs::WORKSPACE_DIR_SLUG_MAX`) to fit both RimZ's runtime socket directory and Zellij's macOS AF_UNIX socket budget. Accepted gap: the web relay port hashes the session name, so a birth that takes a new name can change the local port.

## The Zellij presence plugin

tmux offers a control-mode stream any process can attach to, but Zellij reports pane changes as they happen only to plugins running inside its server, so [`crates/rimz-presence-zellij/`](../../crates/rimz-presence-zellij/AGENTS.md) is a headless wasm32-wasip1 plugin loaded into every Zellij session RimZ manages.

Self-suppression is level-triggered (`crates/rimz-presence-zellij/src/engine.rs::Engine::on_pane_manifest`, `crates/rimz-presence-zellij/src/engine.rs::Engine::on_permission_granted`): Zellij can create the plugin pane only at first attach, drops a hide sent before the pane exists, and reports a fresh manifest after every hide, so the plugin hides whenever the roster shows its own pane unsuppressed and at no other time ([upstream lifecycle](../externals/mux-adapter/zellij-reference.md#commands-host-functions)).

### The boundary: observations, never verdicts

The plugin publishes Zellij facts, and the host derives every meaning.

| The plugin owns | The host owns |
| --- | --- |
| Merged topology snapshots from Zellij's pane and tab manifests | Pane roles: which pane is a sidebar, which is an agent card |
| Attached-client observations, including the settled sample after a tab switch | Focus-repair decisions and the `SidebarEvent` taxonomy |
| Poke timing that Zellij's event model requires | Launch-chrome filtering and topology-writer authority |
| Capabilities that need plugin-only APIs: runtime keybinds, session-option `reconfigure`, hiding or closing itself | Durable cache publication |

The split keeps product policy out of plugin releases: what counts as chrome, when focus is stranded, or how an event maps ships in the `rimz` crate alone. The plugin carries only facts that originate in Zellij's server state; a fact derivable from the OS goes through `pane_pid` on the host, which owns `/proc`. A new wake shape is added only for a fact that an accepted snapshot diff cannot produce.

One session uses one presence-plugin identity, replicated per client, because splitting control features across plugins would multiply lifecycle, permission, and writer-coordination work.

### What it publishes

Every publication is a one-way, fire-and-forget fork of `rimz sidebar wake` (`crates/rimz-presence-zellij/src/wire.rs::WakeRequest`): only an announced `panes-changed` snapshot broadcasts sidebar events, an `alive` snapshot refreshes the cache silently, and `input` and `mode` wakes carry one client's clock or mode and no topology. The fork's exit status is a protocol channel, so `rimz sidebar wake` keeps diagnostics off it, and the host and plugin constants `crates/rimz/src/sidebar/presence.rs::STALE_WRITER_EXIT_CODE` and `crates/rimz-presence-zellij/src/wire.rs::STALE_WRITER_EXIT_CODE` must stay equal (no cross-crate test pins them together).

Topology travels as repeated bounded `--topology` arguments because Linux limits each argv entry (`crates/rimz-presence-zellij/src/wire.rs::TOPOLOGY_ARG_CHUNK_BYTES`); a payload above `crates/rimz-presence-zellij/src/wire.rs::TOPOLOGY_MAX_BYTES` is dropped while the wake still stamps presence.

Input publication ignores topology writer election, so a muted losing copy still publishes its own client's clock. The clock reads `UserAction` rather than `InputReceived`, which Zellij also emits for RimZ's own polling and writes; the conversion-log noise `UserAction` adds on Zellij 0.45.1 is accepted and never counts as input ([upstream events](../externals/mux-adapter/zellij-reference.md#events)).

The viewed-tab latch exists because hidden Zellij tabs keep detached geometry until viewed, and its zero-client clear publish is load-bearing through Zellij 0.45.x, where the detached birth client's plugin instance survives at 50x50 and the first attach usually rebinds it ([upstream events](../externals/mux-adapter/zellij-reference.md#events)). Between the birth observation and the clear, no width decision acts because the host refuses the 50-column placeholder as a viewport ([Zellij backend](#zellij-backend)), so a real client exactly 50 columns wide gets no width convergence or divider-drag snapback.

A topology without `clients` says nothing about focus: [`sidebar/presence.rs`](../../crates/rimz/src/sidebar/presence.rs) compares the next observed sample with the last observation from the same writer, kept in a sidecar that only wake ingestion reads, while the pane-frame focus ladder reads the canonical cache.

The plugin carries no pane roles. Guarded keys (`rimz:guard`) learn the sidebar only from the keymap's `sidebar` title (`crates/rimz/src/pane.rs::SIDEBAR_CHROME_TITLE`), and focused keys (`rimz:focused-key`) append the pressing client's focused pane and leave the verdict to the configured command (such as `rimz sidebar close --from-pane`). In `crates/rimz-presence-zellij/src/engine.rs::Engine::on_guard_pipe`, a press with no focused pane does nothing, a guarded close does nothing when the plugin cannot place the focused pane in its manifest or has no sidebar title, and a guarded left swap is blocked only when the focused pane is a manifest-known tiled pane and a same-tab sidebar meets its left edge (or either pane's geometry is missing), falling through to `MovePane` when the focused pane is absent from the manifest or no sidebar title is configured; because the sidebar docks left at full height, only a left swap is checked.

Zellij samples focus when the plugin handles the pipe, so a focus move between the press and that handling acts on the newly focused pane; tmux expands the pane in the key's command at the press.

### Poke discipline

Unthrottled, a busy room would fork `rimz` on every keystroke-driven event, so `crates/rimz-presence-zellij/src/policy.rs::PokePolicy` publishes the first change at once and coalesces the rest behind `crates/rimz-presence-zellij/src/policy.rs::POKE_FLOOR_MS`.

A client sample after a focus-moving `UserAction` waits `crates/rimz-presence-zellij/src/policy.rs::ACTION_FOCUS_SETTLE_MS`, because Zellij's router enqueues `UserInput` for plugins before routing the action to its screen thread (concurrent receipt order is not guaranteed by source). Only one `ListClients` query is in flight at a time, because its replies carry no `Context` to match them to a request ([upstream events](../externals/mux-adapter/zellij-reference.md#events)).

Host forks run from `/` (`crates/rimz-presence-zellij/src/main.rs::shell::run_host_command`), so the session-lifetime plugin never depends on the cwd of the CLI that loaded it, which may be a since-deleted worktree.

### Loading and permissions

A top-level `load_plugins` block replaces Zellij's whole background-plugin list ([upstream](../externals/mux-adapter/zellij-reference.md#options-catalog)), so the birth layout carries the user's resolved entries over verbatim before appending the presence entry ([`background_plugins.rs`](../../crates/rimz/src/mux/zellij/background_plugins.rs)); the user's config is never written.

Only owner flows launch the plugin, through the idempotent `pipe --plugin --skip-plugin-cache` (`crates/rimz/src/mux/zellij/presence.rs::ZellijBackend::pipe_to_presence_plugin`); generic readers broadcast the name-only `rimz:dump_topology` and never launch one. On Zellij 0.46+ a clientless `--plugin` pipe spawns a duplicate instead of deduplicating against parked metadata, so birth skips it when its layout carried `load_plugins`, and ensure, convergence, and upgrade skip it while the session is clientless and the desired identity already matches (`crates/rimz/src/mux/zellij/presence.rs::PresenceEnsure`).

Every plugin-addressed pipe skips Zellij's compiled-module cache, because the canonical artifact path is stable across upgrades and Zellij keys that cache by path. Background layout loads cannot bypass it, so a birth immediately after a build swap can load stale compiled bytes.

The artifact path is canonicalized (`crates/rimz/src/mux/zellij/presence.rs::presence_plugin_path`) because Zellij keys the permission grant on the exact path string ([upstream](../externals/mux-adapter/zellij-reference.md#permissions)). The grant and its security boundary are in [security.md](../guide/security.md#the-zellij-presence-plugin).

A plugin that fails to load after birth never refuses the room: presence is latency, and readers fall back as [reading the room](#reading-the-room) describes.

### Build identity and embedding

Every `rimz` build embeds the plugin: release binaries embed a fresh `cargo xtask build-plugin` artifact (`xtask/src/build.rs::presence_plugin_embed_env`), and the crates.io crate embeds the vendored wasm in `crates/rimz/presence/`.

The embedded wasm digest is the plugin's build identity (`crates/rimz/src/mux/zellij/presence.rs::presence_plugin_build`), so each build is a distinct Zellij plugin identity, which lets an owner flow upgrade a clientless session. The configuration names the room's stable `rimz` pointer rather than a build path, so a worktree build that asks for topology leaves the configuration string identical. `crates/rimz/src/mux/zellij/presence.rs::presence_plugin_identity` adds `launch_scope=background` to the plugin configuration, so a host running a plugin loaded through an older tab-scoped action fallback sees a different identity and re-converges once.

Owner flows materialize the one shared artifact (`crates/rimz/src/mux/zellij/presence.rs::ensure_presence_plugin_artifact`), so it tracks the last owner build, and another session can run those bytes until its own owner refreshes them; [writer fencing](#writer-fencing) makes that harmless.

The vendored source digest (`xtask/src/build.rs::presence_plugin_source_digest`) covers every tracked file in the plugin crate, tests and `AGENTS.md` included, so an edit that leaves the wasm byte-identical needs `cargo xtask plugin-refresh`, which then rewrites only `source_sha256`. After a plugin source edit, run `plugin-refresh` before committing the source, leave the artifact unstaged for that commit, then commit the artifact and provenance on their own.

### Writer fencing

Zellij runs one plugin instance per client and can keep instances for departed clients ([upstream events](../externals/mux-adapter/zellij-reference.md#events)), so one plugin id can have both the current clone and an older same-id clone. Overlapping writers are normal, and the host arbitrates in [`sidebar/presence.rs`](../../crates/rimz/src/sidebar/presence.rs) under the topology writer lock.

A writer whose own client is attached outranks every other (`crates/rimz/src/sidebar/presence.rs::writer_rank`), because a departed client's copy can keep publishing; desired identity and generation only break attachment ties. A sole non-matching writer therefore keeps refreshing its own cache, while attachment takes priority during overlap.

A losing copy mutes its topology publications and client queries rather than calling `close_self()`, which would unload every copy sharing the plugin id, the current one included. A connected-client drop revives a muted copy because Zellij 0.46+ unloads a departed writer without a final publish; when a non-writer client detached instead, the losing copies stay unmuted until `crates/rimz-presence-zellij/src/engine.rs::STALE_WRITER_MUTE_THRESHOLD` post-drop rejections re-mute them.

A cached topology read that finds its known writer detached from the attached roster broadcasts `rimz:dump_topology` (`crates/rimz/src/mux/zellij/session.rs::detached_writer_dump_due`), which revives attached copies that a newer departed copy muted and that no client-count drop reached. A production pass can spend up to `crates/rimz/src/mux/zellij.rs::PRESENCE_PIPE_TIMEOUT` on this recovery, and separate CLI processes each keep their own limiter.

### Retirement

Retirement requires proof that the replacement is alive: a topology cache whose writer matches the expected build and configuration and was loaded at or after the owner flow began (`crates/rimz/src/mux/zellij/presence.rs::wait_for_presence_replacement`). When a detached or degraded session cannot prove it, RimZ skips retirement and retries on a later owner flow. The retire broadcast carries that writer identity, and each instance decides for itself (`crates/rimz-presence-zellij/src/engine.rs::Engine::on_retire_pipe`): a same-id clone mutes, staying revivable as [writer fencing](#writer-fencing) describes, and any other outranked instance closes itself.

After the broadcast, the host closes every other `rimz-presence-zellij` plugin id under a bounded listing (`crates/rimz/src/mux/zellij/presence.rs::ZellijBackend::sweep_stale_presence_plugins`), which unloads later old-wasm instances and command-path zombies while keeping every same-id clone of the accepted writer, then sends the boot pipe again to restore a writer if a retire closed the whole plugin id. A failed listing leaves only the cooperative retire, with a manual session restart as the fallback.

Explicit repair checks the plugin's roster against a live pane list read first (`crates/rimz/src/mux/zellij/session.rs::ZellijBackend::probe_presence`): a published terminal id that is absent but no higher than the largest live terminal id proves staleness, because terminal ids never repeat, while higher ids and omitted live panes prove nothing. A silent or stale plugin warns but never gates structural repair, which uses the live pane list independently.

### Telemetry and failure reporting

The plugin keeps the newest wake failure (`crates/rimz-presence-zellij/src/wire.rs::CommandFailure`) through later successes and stale-writer rejections (`crates/rimz-presence-zellij/src/wire.rs::fold_failure`): wakes run far more often than telemetry is sampled, so clearing on success would drop an intermittent failure's cause before any sample carried it, and a rejection is the fence working rather than a cause. The host decides whether that cause explains the window its counters measure ([`plugin_presence.rs`](../../crates/rimz/src/diag/plugin_presence.rs)).

The keepalive telemetry in `audit/plugin-presence.log.jsonl` is the leak-investigation surface, because it separates plugin linear-memory growth from Zellij-native RSS growth.

## tmux backend

### Collapsed stacks

tmux has no native stack, so RimZ builds one from pane options and two indexed global hooks (`crates/rimz/src/mux/tmux/options.rs::stack_hook_commands`); the hooks run inside the tmux server, so focus from keys, the mouse, or a RimZ jump opens a member without a RimZ process or changes to the user's bindings.

A stack's `@rimz_stack` id is its founding pane's raw id, opaque and never reassigned after that pane dies (`crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::split_pane_phased`). `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::split_pane_phased` logs a failed post-split stack mark and returns the pane, because the pane already runs its command and an error would send the caller to fallback placement and orphan it. Closing the open member while focus is elsewhere leaves the stack with no open member until focus enters one.

A directional neighbour is placed by rewriting the window layout, and `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::apply_stack_beside` compares and applies in one tmux invocation, only while the post-split layout still equals the one it read, because legacy `select-layout` binds panes by pane-list order ([layout strings](../externals/mux-adapter/tmux-reference.md#layout-strings)).

Kept differences: when a member is added while another member has focus, tmux keeps the focused member open and Zellij opens the newcomer; keeping focus on Zellij would need presence-plugin coordination. Restart and lane resume use `Rejoin`, which stays in the stack on tmux and opens beside it on Zellij.

Switching a live room's `[tmux] pane_border_status` from `inherit` or `off` to `top` or `bottom` can take the only row of an already collapsed member on tmux before 3.8; new stacks are born into windows that already carry the border policy.

Accepted edges: a directional neighbour the layout cannot carry falls back to a member join with a warning (`crates/rimz/src/mux/tmux/layout.rs::Refusal`), and a fallback after the split places the newcomer after the last member rather than beside the requested one. A manual split off a member is not adopted, and the restore can hold it at minimum height (zoom reaches it). Dragged borders snap back on the next layout change. When one of several stacks shrinks to a lone member, its container dissolves, and restoring it can resize a foreign container while another stack has collapsed members. A horizontal `Rejoin` split of a lone survivor preserves surrounding rows at birth, but focus or restore before the old pane closes can expand the side-by-side members against a foreign container. Re-sourcing an unindexed assignment to either hook clears RimZ's indexed entry ([hooks](../externals/mux-adapter/tmux-reference.md#hooks)) until room ensure or stack birth reasserts it.

A change to placement is tested with a split from each state the stack hooks leave and no RimZ command writes (a stack with no open member, a lone flagged survivor while a marked pane is collapsed), and with a member exiting during the split.

### The managed server endpoint

RimZ owns one tmux server per runtime domain (`crates/rimz/src/mux/tmux.rs::managed_server_socket_path`), holding one session per workspace, so `%pane` ids stay unambiguous across RimZ and server-global options and root key bindings stay off the user's own tmux server. Deriving the endpoint from the resolved runtime root alone gives every disposable `XDG_RUNTIME_DIR` (a sandbox, a test) a private server. `crates/rimz/src/mux/tmux.rs::TmuxBackend::cmd` creates no socket directory, so a read-only caller such as `rimz doctor` never touches the runtime tree, and `crates/rimz/src/mux/tmux.rs::TmuxBackend::ensure_endpoint_ready` creates it and checks the `AF_UNIX` path limit at birth, because RimZ chooses the socket path under the runtime root.

Socket identity and the environment stamped into every managed session are two projections of one runtime domain (`crates/rimz/src/disk/paths.rs::runtime_domain_env`), so a pane resolves the same store and endpoint as the client that created it.

The user's default server serves only recordless external sessions and the exact endpoint a process inherits through `$TMUX`; managed commands clear `$TMUX` so an ambient session cannot capture them, and [session birth](#the-identity-pin) strips the outer pane's mux identity.

Workspace reset and cleanup use `kill-session`; `kill-server` is reserved for explicit recovery of every RimZ tmux room at once, and is safe to suggest because it is scoped to the RimZ socket. Server-global options and root key bindings are shared by every RimZ workspace on the server and die with its last session, so every `ensure_session` reasserts them.

### Every managed client runs from `/`

Every managed tmux client runs from `/` (`crates/rimz/src/mux/tmux.rs::MANAGED_SERVER_CWD`), because a server inherits its working directory from the client that births it and, since tmux 3.7, strands later panes in that directory once it is deleted ([server model](../externals/mux-adapter/tmux-reference.md#server-model-and-invocation)). `/` cannot be deleted or unmounted.

The one managed tmux client built outside `crates/rimz/src/mux/tmux.rs::tmux_cmd` is the [control-mode watch](#the-control-mode-presence-watch): `crates/rimz/src/mux/tmux/presence.rs::PresenceWatch::attach` sets `-S <socket> -u` and removes `$TMUX` itself, and inherits the room host's working directory, which is safe because it attaches only to a live session and never births a server.

Session birth proves the property by reading the birth pane's `pane_current_path` back (`crates/rimz/src/mux/tmux.rs::TmuxBackend::verify_birth_cwd`), because that tests where panes land on every host, while the daemon's own working directory is only a proxy and cannot be read on some platforms.

### Room options

Per-window values, rather than global window writes, keep the user's inherited settings (`crates/rimz/src/mux/tmux/options.rs::tmux_window_options`), while server options (clipboard, extended keys, focus events) are global to the RimZ server because tmux has no per-session equivalent. `crates/rimz/src/mux/tmux/options.rs::tmux_server_options` and `crates/rimz/src/mux/tmux/options.rs::tmux_session_options` skip writing `escape-time` or `history-limit` when `escape_time_ms` or `history_limit` exceeds `crates/rimz/src/config/mux.rs::TmuxConfig::INT_MAX` (`i32::MAX`), which is the largest integer tmux accepts.

`rimz reload` reapplies room options to live tmux rooms (`crates/rimz/src/reload.rs::upgrade_live` via `crates/rimz/src/mux/tmux.rs::TmuxBackend::apply_room_options`) and also re-asserts the sidebar's `after-new-window` hook (`crates/rimz/src/mux/tmux/options.rs::after_new_window_hook_set_cmd`) through `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::reconcile_sidebars` (called by `crates/rimz/src/reload.rs::mount_missing_sidebars` on bare reload and by `crates/rimz/src/reload.rs::repair_live` on `rimz reload --repair`), so updated window settings embedded in that hook reach future windows unless the reconcile pass is skipped (no verified room build or a busy reconcile lock).

With `extended_keys` on, root-table `S-Enter` and `M-Enter` bindings guard delivery with `if-shell -F '#{pane_in_mode}'` so modified Enter sends the configured sequence into normal panes for soft newlines without requesting modifyOtherKeys and is silent in pane modes such as copy mode (`crates/rimz/src/mux/tmux/options.rs::tmux_extended_key_bindings`). The root `User240` binding is unguarded so normalized `ESC[27u` Escape exits copy mode, while a tmux menu or command prompt reads keys before any table and cannot be closed by it.

`compact` keeps the stock tmux 3.5 status layout with RimZ's cached strip in place of the window loop and tmux 3.7+'s expanded `#{E:window-status-separator}`, so on 3.5 a separator holding a format renders expanded where the stock bar prints it literally. The strip is cached so a redraw does not expand it again. Its refresh hooks are never removed, so another compact session keeps working, and their `@rimz_status == compact` gate leaves other sessions untouched; the accepted stale-content cases are in [large rooms](../guide/multiplexer.md#large-rooms), and no periodic writer converges them.

tmux borders are separators plus an optional status row, and tmux draws no outer window edge, so a closed four-edge pane frame exists only on Zellij. Releasing a window leaves the pane's `@rimz_kind` (`crates/rimz/src/mux/tmux.rs::TmuxBackend::set_pane_kind`) in place: the border reads it only beside `@rimz_title`, and a later wrapper overwrites it.

Per-option semantics are in the [reference → options](../externals/mux-adapter/tmux-reference.md#options); the config model is in [configuration.md](../guide/configuration.md#multiplexer-room-options).

### Attach and the terminal

tmux defers a client-driven resize of a hidden window until the window is selected, so the room host fits stale hidden windows ahead of time through `crates/rimz/src/mux/mod.rs::MuxBackend::lagging_views` and `crates/rimz/src/mux/mod.rs::MuxBackend::fit_views` ([state.md → the room host](./sidebar/state.md#the-room-host-and-its-attachments)); other backends keep the no-op defaults.

An attach launched by RimZ saves, disables, and restores the outer terminal's alternate scroll (mode 1007) around the client process (`crates/rimz/src/cli/room/attach_exec.rs::ALTERNATE_SCROLL_SAVE`), because tmux turns outer mouse reporting off in `tty_start_tty` before its first repaint restores it, and a terminal with alternate scroll turns wheel ticks in that gap into arrow keys. A `client-detached` hook cannot reliably restore it, since tmux queues the hook as the client tears down without guaranteeing the departed tty in the hook's later format context ([hooks](../externals/mux-adapter/tmux-reference.md#hooks)). Ghostty 1.3.1 implements XTSAVE and XTRESTORE for mode 1007; a terminal that ignores them is left with alternate scroll off. The SSH split of that bracket is in [remote.md](./remote.md#the-output-relay).

Inside a pane, RimZ requests only click and wheel tracking with SGR encoding (`?1000` and `?1006`, `crates/rimz/src/tui.rs::ENABLE_CLICK_WHEEL_CAPTURE`) rather than crossterm's `EnableMouseCapture` (`?1000h`, `?1002h`, `?1003h`, `?1015h`, and `?1006h` in crossterm 0.29.0), so a RimZ pane never triggers tmux's outer all-motion mouse mode ([tmux reference → outer terminal mouse mode](../externals/mux-adapter/tmux-reference.md#outer-terminal-mouse-mode)).

The waiting RimZ parent mirrors a client's `SIGTSTP` stop and resumes the child with its foreground job, keeping tmux's `prefix` + `C-z` suspend, and passes the child's exit code through after terminal restoration.

### The sidebar and the `after-new-window` hook

tmux has no tab template, so `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::open_sidebar` docks the first window's sidebar and installs a session-scoped `after-new-window` hook (`crates/rimz/src/mux/tmux/options.rs::after_new_window_hook_set_cmd`) that repeats the split in every later window, reading its width from a session option so width changes reach future windows without rebuilding the hook. `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::open_sidebar` ignores `background_views`, because tmux moves a leading background view into the `base-index` slot through `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::open_background_view` and `swap-window` rather than a birth layout. `crates/rimz/src/mux/tmux/window.rs::TmuxBackend::add_sidebar_to_window` splits a full-height leftmost pane directly so work columns keep their widths, and falls back to `split-window -f` when no full-height leftmost pane is found (either because the left edge is split vertically or because the `list-panes` probe fails).

Sidebar splits pass `-c '#{session_path}'` explicitly, because the client runs from `/` and `#{pane_current_path}` inside the hook resolves against the session's current window rather than the new one. Zellij sidebars likewise start in the session's default directory. An existing sidebar keeps its directory until it is re-created.

Two first-prompt repairs are tmux-only, because Zellij births terminals from the layout at their final size: the hook respawns a plain default-shell work pane after the sidebar split narrows it, and pristine birth installs a one-shot `client-attached` hook (`crates/rimz/src/mux/tmux/options.rs::birth_shell_cleanup_hook_set_cmd`) that respawns the birth shell after the first real attach, since a resize during zsh's first prompt draw leaves its `PROMPT_SP` `%` marker.

A quick kill-and-restart takes the pristine birth path too: once the room transition proves the session absent, birth purges sidebar heartbeat files (`crates/rimz/src/sidebar/mod.rs::purge_rebirth_heartbeats`), so a fresh heartbeat from the dead sidebar cannot send the new shell through the reconcile split that leaves the `%` marker.

For supervised agent panes the producer derives the wrapper spawn command from the process backend, as it derives `pane_process_start`, so lazily registering agents bind and panes group by worktree as they do on Zellij.

### The control-mode presence watch

The room host's one control-mode client (`crates/rimz/src/mux/tmux/presence.rs::PresenceWatch`) follows the [control-mode contracts](../externals/mux-adapter/tmux-reference.md#control-mode) and writes only its subscription and pane-seed commands (`crates/rimz/src/mux/tmux/presence.rs::SUBSCRIPTION_COMMAND`, `crates/rimz/src/mux/tmux/presence.rs::SEED_COMMAND`) to stdin, since a writable control client can change server state. It refreshes the presence stamp on attach and on each classified line, which puts tmux on the same event-mode pane TTL as Zellij while the stream is alive; event mapping is in [state.md](./sidebar/state.md#what-triggers-a-mux-derived-event).

A layout notification marks no floating pane in a zoomed window or in tmux 3.8 legacy output ([layout strings](../externals/mux-adapter/tmux-reference.md#layout-strings)), so floating panes there arrive as tiled leaves, and the consumer skips panes the subscription reported as floating.

A dead or refused watch degrades to the producer's poll, and `crates/rimz/src/sidebar_pane/app/tmux_watch.rs::watch_loop` reattaches after `crates/rimz/src/sidebar_pane/app/tmux_watch.rs::RESPAWN_BACKOFF`. An idle watch is never respawned: its read blocks with no deadline, so its presence stamp ages until the poll takes over.

### tmux backend caveats

- **Minimum version is `crates/rimz/src/mux/tmux.rs::MIN_TMUX_VERSION`**, set by `extended-keys-format` (3.5) among the room options `ensure_session` applies, since a packed batch fails whole at an unknown option; the command surface alone needs only 3.2.
- **The sidebar supervisor pins its own retention rather than the spawn commands** ([self-close](./sidebar/sidebar.md#self-close)): two of the four tmux sidebar-creation sites (the non-pristine fallback split in `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::open_sidebar` and the `after-new-window` hook in `crates/rimz/src/mux/tmux/options.rs::after_new_window_hook_set_cmd`) hold no id for the new pane, and a `set-option -p` after `split-window -d` addresses the still-current work pane (only `crates/rimz/src/mux/tmux/options.rs::birth_split_commands` and `crates/rimz/src/mux/tmux/window.rs::TmuxBackend::add_sidebar_to_window` hold the sidebar pane id).
- **The [background views](./rimzd.md#repair) pin retention at window scope** (`crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::pin_background_window`), so their exited commands close under user retention rather than remaining as dead panes. A user's pane-level retention inside the view wins over the window pin, and a command that exits between window birth and the pin can leave a dead pane until the next start.
- **At `rimz start`, a background window whose only live pane is sidebar chrome is reborn before the old window is removed** (`crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::sweep_dead_background_panes`), because a docked sidebar would self-close once its dead siblings were swept, before repair restores them; with live work remaining, the dead panes are swept first, guarding each `kill-pane` with `if-shell` on `#{&&:#{pane_dead},#{>:#{window_panes},1}}` so losing a sibling mid-sweep never kills the window's last pane.
- **Moving a leading background view keeps the user's focus.** `crates/rimz/src/mux/tmux/window.rs::TmuxBackend::lead_window` reads the active `@window_id` before `swap-window` and restores it best-effort afterward, so moving `dashboard` into the base slot keeps the user's focus.
- **Resumed agents open as owned windows without retiling sidebars.** `crates/rimz/src/mux/tmux/window.rs::TmuxBackend::owned_window_names` reads `#{@rimz_tab_base}` directly in `list-windows -F`, relying on `@rimz_tab_base` being a RimZ-private option that RimZ writes only at window scope (`set-option -w`); as a `list-windows` format lookup it resolves the window's active pane first, so an external pane-local `@rimz_tab_base` override on that pane would shadow the window value. `crates/rimz/src/mux/tmux/window.rs::TmuxBackend::seed_resume_windows` splits the work area directly rather than calling `select-layout`, which would retile the fixed-width sidebar pane. Both `seed_resume_windows` and `crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::confirm_resume_tabs` count only RimZ-owned windows (`@rimz_tab_base` set) per sanitized, glyph-stripped name so a pristine birth's unowned automatic shell window cannot suppress or falsely confirm a same-named resume tab, same-named tabs in one plan each open their own window, and a whole-plan replay opens none; the first opened window is selected so attach lands on it.
- **A test that pairs a live server with `rimz` subprocesses builds both from one runtime root**, because the subprocess resolves its own endpoint instead of inheriting `$TMUX`.
- **Fake `tmux` shims in tests step past the builders' three-word `-S <socket> -u` prefix by position**, so a change to it in [`tmux::managed_cmd`](../../crates/rimz/src/mux/tmux.rs) or `crates/rimz/src/mux/tmux.rs::TmuxBackend::cmd` moves every shim in the same commit.
