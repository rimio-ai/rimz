# Zellij upstream reference

This page mirrors the Zellij surfaces RimZ binds to: the wasm plugin API (lifecycle, events, host commands, types, permissions, workers, pipes, keybind actions), the CLI control surface, configuration options and their merge rules, mouse handling, the kitty graphics protocol, layout KDL, and session serialization. It records what upstream ships. How RimZ maps these surfaces onto its own backend, including which events, host commands, and verbs it wires, is in [multiplexers.md](../../internals/multiplexers.md): the [Zellij backend](../../internals/multiplexers.md#zellij-backend), its [caveats](../../internals/multiplexers.md#zellij-backend-caveats), and [the Zellij presence plugin](../../internals/multiplexers.md#the-zellij-presence-plugin). Browser access is in [web.md](../../internals/web.md).

**Baseline.** Zellij **0.45.1** (tag [`v0.45.1`](https://github.com/zellij-org/zellij/releases/tag/v0.45.1), commit `efd8fd5a89a20c07a111d248ad7fce53848d2c18`, released 2026-08-28). Checked 2026-10-12 against the [latest stable release](https://github.com/zellij-org/zellij/releases/latest) and tagged source. Unreleased fixes below are explicitly marked. Source anchors are paths under <https://github.com/zellij-org/zellij/tree/v0.45.1/> plus a symbol. Claims marked "observed on 0.44.3" are live captures from that release that the 0.45.1 source does not contradict. Version boundaries that matter below 0.45: `CwdChanged` exists at 0.44.0, `CommandChanged` first ships in 0.44.2, and `new-pane --no-focus` and the `stacked_pane_list` option first ship in 0.45.0.

## Upstream sources

The type definitions live in `zellij-utils/src/data.rs` and the plugin shims in `zellij-tile/src/shim.rs`, published as [`zellij-tile` on docs.rs](https://docs.rs/zellij-tile/0.45.1/zellij_tile/). This page flags website disagreements at each affected claim and follows the tagged source.

| Surface | Source |
| --- | --- |
| Release and changelog | <https://github.com/zellij-org/zellij/releases/tag/v0.45.1>, [`CHANGELOG.md`](https://github.com/zellij-org/zellij/blob/v0.45.1/CHANGELOG.md) |
| Plugin events | <https://zellij.dev/documentation/plugin-api-events.html>, `zellij-server/src/plugins/wasm_bridge.rs` `check_event_permission` |
| Plugin commands | <https://zellij.dev/documentation/plugin-api-commands.html>, `zellij-tile/src/shim.rs`, `zellij-server/src/plugins/zellij_exports.rs` `check_command_permission` |
| Plugin types | <https://zellij.dev/documentation/plugin-api-types.html>, <https://docs.rs/zellij-tile/0.45.1/zellij_tile/> |
| Plugin workers | <https://zellij.dev/documentation/plugin-api-workers.html> |
| Plugin lifecycle | <https://zellij.dev/documentation/plugin-lifecycle.html> |
| Plugin permissions | <https://zellij.dev/documentation/plugin-api-permissions.html>, `zellij-utils/src/plugin_api/plugin_permission.proto` |
| Plugin loading and aliases | <https://zellij.dev/documentation/plugin-loading.html>, <https://zellij.dev/documentation/plugin-aliases.html> |
| Pipes | <https://zellij.dev/documentation/zellij-plugin-and-pipe.html>, <https://zellij.dev/documentation/plugin-pipes.html> |
| CLI control | <https://zellij.dev/documentation/controlling-zellij-through-cli.html>, <https://zellij.dev/documentation/cli-actions.html>, <https://zellij.dev/documentation/zellij-run-and-edit.html>, <https://zellij.dev/documentation/cli-recipes.html>, `zellij-utils/src/cli.rs` |
| Configuration and options | <https://zellij.dev/documentation/configuration.html>, <https://zellij.dev/documentation/options.html>, <https://zellij.dev/documentation/command-line-options.html>, `zellij-utils/src/input/options.rs` |
| Kitty graphics | `zellij-server/src/panes/kitty_graphics/`, `zellij-integration-tests/tests/kitty_graphics.rs` |
| Layout KDL | <https://zellij.dev/documentation/creating-a-layout.html>, `zellij-utils/src/kdl/kdl_layout_parser.rs` |
| Session resurrection | <https://zellij.dev/documentation/session-resurrection.html>, `zellij-server/src/background_jobs.rs` |

## CLI session discovery

On Unix, `get_sessions` scans the socket directory and keeps only socket files whose `assert_socket` probe connects and receives a `Connected` reply. `ConnectionRefused` removes the stale socket file; every other connect error, including `PermissionDenied`, silently omits it. `send_action_to_session` ([`src/commands.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/src/commands.rs)) runs this socket probe (`get_active_session` via `get_sessions` and `assert_socket`) before dispatching any action; a failed connect or failed or unexpected reply omits the socket and yields the missing-session banner, and on `v0.45.1` a server that accepts without replying can block the probe until `v0.46.0` (commit [`fa131c8b`](https://github.com/zellij-org/zellij/commit/fa131c8b)) adds a 5-second receive timeout (`set_recv_timeout`). The [client-id reuse race](#cli-action-reply-association) can also lose a probe's reply, omitting a connectable live session. `list_sessions` merges that result with the `session_info` resurrection cache, so a denied or racing live session with a cached layout appears as `(EXITED - attach to resurrect)`. Without live or resurrectable sessions it prints `No active zellij sessions found.` to stderr and exits 1. An unreadable socket directory instead prints `Error occurred: PermissionDenied` and exits 1. From 0.46.0 onward socket filenames are 12-character session IDs translated back to display names through the SQLite session index ([below](#session-ids-and-the-session-index-046)). Source: [`get_sessions`, `assert_socket`, and `list_sessions`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/sessions.rs).

### Session IDs and the session index (0.46+)

From Zellij 0.46.0 (verified against tag [`v0.46.1`](https://github.com/zellij-org/zellij/tree/v0.46.1)), every new session is assigned a random 12-character lowercase hex session ID (`SESSION_ID_LENGTH = 12` in [`zellij-utils/src/consts.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/consts.rs)). Both on-disk paths use that ID rather than the display name:

- The IPC socket lives at `<socket-base>/contract_version_1/<id>`, accompanied by a regular lock file `.<id>.lock` beside it and internal dot-prefixed entries (`.desk/`, `.zj-panel`) plus `web_server_bus`. The server runs as `zellij --server <socket-base>/contract_version_1/<id>`.
- The serialized resurrection cache lives at `<zellij-cache-dir>/contract_version_1/session_info/<id>/`.
- From 0.46.1, terminal panes inside the session also receive `ZELLIJ_SESSION_ID=<id>` in their environment alongside `ZELLIJ_SESSION_NAME` ([`zellij-utils/src/envs.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/envs.rs)).
- Client startup checks the socket directory length against a 12-character ID rather than the session name (`sock_dir_ipc_pipe_length_error` in [`zellij-client/src/lib.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/lib.rs)). Fresh generated IDs are 12 ASCII characters (`SESSION_ID_LENGTH = 12`, introduced by commit [`aa242c0b`](https://github.com/zellij-org/zellij/commit/aa242c0b) and registered by [`SessionIndex::register`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/session_index.rs)); retained pre-0.46 legacy names can be shorter or longer, and `create_ipc_pipe` / `ipc_pipe_length_error` check the full actual socket path (`new_session_socket_path_in` in [`zellij-utils/src/consts.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/consts.rs)) on creation or resurrection with no 12-byte floor (verified at `v0.46.0` and `v0.46.1`).

The name-to-ID mapping lives in a WAL-mode SQLite database under `<zellij-cache-dir>/contract_version_1/` ([`zellij-utils/src/session_index.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/session_index.rs)):

- **Cache directory.** Resolved via `directories::ProjectDirs::from("org", "Zellij Contributors", "Zellij").cache_dir()`: `$XDG_CACHE_HOME/zellij` (when `XDG_CACHE_HOME` is absolute) else `$HOME/.cache/zellij` on Linux, and `$HOME/Library/Caches/org.Zellij-Contributors.Zellij` on macOS (where `XDG_CACHE_HOME` is ignored).
- **Index file name.** `session_index.sqlite` when `ZELLIJ_SOCKET_DIR` is unset; `session_index-<12-hex>.sqlite` whenever `ZELLIJ_SOCKET_DIR` is present in the process environment, even when its value equals the platform default socket base. The 12 hex characters are the first 6 bytes of `SHA-256` over the encoded bytes of `<ZELLIJ_SOCKET_DIR>/contract_version_1` (`index_file_name` and `default_index_path` in [`zellij-utils/src/session_index.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/session_index.rs)).
- **Schema and fallback.** Table `sessions(name TEXT PRIMARY KEY, ..., id TEXT)` with unique index `sessions_id` on `id`. Lookups read `COALESCE(id, name)`, so rows migrated from pre-0.46 sessions (`id IS NULL`) keep their display name as their on-disk ID. A missing, unreadable, or pre-ID index yields no mapping, which callers treat as "the ID is the name".
- **Deletion.** `delete-session` resolves the ID, sends `KillSession` under `--force`, deletes the `sessions` row by `name` from the index, and removes `session_info/<id>` ([`delete_session`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/sessions.rs), [`src/commands.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/src/commands.rs)). Under `--force`, `send_kill_session` errors (including a denied socket connect) are ignored (`let _ = send_kill_session(...)`), so cleanup still attempts best-effort index-row (0.46.0+, verified at `v0.46.0` and `v0.46.1`) and resurrection-directory removal without guaranteeing either succeeds or proving the server exited (`v0.45.1` likewise ignores the kill connect error and attempts cache removal only; `assert_dead_session` in [`zellij-utils/src/sessions.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/sessions.rs)).

## CLI action reply association

On supported releases through 0.45.1, `SessionState::new_client` reuses the lowest free client id. A `ConnStatus` probe is removed on reply and again at route exit; an action client is also removed at `ClientExited` and route exit. A delayed `RemoveClient` can therefore remove a different client's sender after that id is reused, and a `Log` reply addressed by the bare id can reach another client. Action stdout can be empty or belong to another action. Upstream [55d077a5](https://github.com/zellij-org/zellij/commit/55d077a5), merged as [81f56e1a](https://github.com/zellij-org/zellij/commit/81f56e1a) in [#5630](https://github.com/zellij-org/zellij/pull/5630), retires client ids instead of reusing them and removes the probe's immediate cleanup; that change shipped in 0.46.0 (verified against [`v0.46.1/zellij-server/src/lib.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/lib.rs)). Sources: [`SessionState::new_client` and `ConnStatus`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/lib.rs), [`ClientExited` and route cleanup](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/route.rs), [issue #5270](https://github.com/zellij-org/zellij/issues/5270), [PR #5272](https://github.com/zellij-org/zellij/pull/5272) (closed in favor of #5630).

The same stale removal can drop a newly attached client with `Disconnect` ("lost connection", exit 0), or lose its session probe ("No session", exit 1). With `--create`, a missed live session can instead start a second server ([local attach selection](#attach)). A raw 0.45.1 experiment under four concurrent missing-plugin pipe loops saw 2 disconnects and 7 no-session exits in 40 attaches; quiet and action-only traffic each saw none. A clean 40-attach-per-revision A/B under the same pipe load saw 6 no-session exits before 81f56e1a and none after it. Neither A/B sample had an explicit disconnect, and the merge includes other changes, so that comparison does not isolate the cause of the dropped clients.

An answered `dump-screen` always prints at least one byte: the server sends `Log { lines: vec![dump] }`, and `individual_messages_client` prints each entry with `println!`. A never-written pane therefore prints `\n`, not zero bytes (`--ansi` also emits a reset). Zero-byte stdout with exit 0 means the reply was lost, not that the pane is blank. Besides client-id reuse, the one-second `ACTION_COMPLETION_TIMEOUT` in `wait_for_action_completion` can release the action client before its dump arrives. Likewise, on a freshly started detached session before `FirstClientConnected` initializes `session_data` (and before `ApplyLayout` creates tab 0), `ClientToServerMsg::Action` silently drops incoming actions (`if let Some(...) = session_data.read().unwrap().as_ref()` with no `else`), so `action query-tab-names`, `action list-panes --all --json`, and `action new-pane` all exit 0 with empty stdout without taking effect (verified against [`v0.46.1/zellij-server/src/route.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/route.rs)). Sources: [`ScreenInstruction::DumpScreen`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs), [`individual_messages_client`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-client/src/cli_client.rs), [`wait_for_action_completion`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/route.rs).

At RimZ's 0.44.2 floor, `list-tabs --json` serializes `TabInfo`, including its stable `tab_id`, sorted by visual `position` (`collect_tab_list`); `list-panes --json` serializes `PaneListEntry`, also including `tab_id`. By contrast, `query-tab-names` iterates `screen.tabs.values()` in `tab_id` map order rather than visual `position` order, so its lines diverge from visual tab order after `move-tab`. Sources: [`TabInfo` and `PaneListEntry`](https://github.com/zellij-org/zellij/blob/v0.44.2/zellij-utils/src/data.rs), [`format_tabs_as_json`](https://github.com/zellij-org/zellij/blob/v0.44.2/zellij-server/src/route.rs). Both list replies are JSON arrays, not scalar ids or objects.

`list-clients` always starts with the whitespace-separated header `CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND`, including on a clientless session. Each subsequent row names a numeric client id, its focused `terminal_N` or `plugin_N` pane, and its running command. The issuing action client is omitted. Source: [`ClientMetadata::render_many`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/session_layout_metadata.rs#L662-L682) (unchanged from the 0.44.2 floor through 0.45.1).

## Plugin API

Plugins are wasm32-wasip1 binaries that run inside the Zellij server's plugin host.

### Lifecycle

A plugin implements the `ZellijPlugin` trait from `zellij_tile::prelude::*` and registers it with `register_plugin!(MyPlugin)`; Zellij constructs the value through `Default`.

```rust
fn load(&mut self, configuration: BTreeMap<String, String>)  // init; subscribe and request_permission here
fn update(&mut self, event: Event) -> bool                   // subscribed events; true = re-render
fn render(&mut self, rows: usize, cols: usize)               // print UI to STDOUT; rows/cols exclude the frame
fn pipe(&mut self, pipe_message: PipeMessage) -> bool        // pipe messages; true = re-render
```

Events arrive asynchronously with no ordering guarantee. `render` runs after `update` or `pipe` returns `true`, and on startup and resize.

### Events

[`Event`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/data.rs#L955-L1051) has 48 variants, all listed below. A plugin receives an event only after `subscribe`, and the gate column names the permission required by [`check_event_permission`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/wasm_bridge.rs#L2071-L2118). Built-in plugins (`zellij:` URLs) bypass every gate.

| Event | Payload | Delivery gate |
| --- | --- | --- |
| `ModeUpdate` | `ModeInfo` | ReadApplicationState |
| `TabUpdate` | `Vec<TabInfo>` | ReadApplicationState |
| `PaneUpdate` | `PaneManifest` | ReadApplicationState |
| `Key` | `KeyWithModifier`, keys sent to the plugin's own pane | none |
| `Mouse` | `Mouse`, events on the plugin's own pane | none |
| `Timer` | `f64` seconds elapsed, the reply to `set_timeout` | none |
| `CopyToClipboard` | `CopyDestination` | ReadApplicationState |
| `SystemClipboardFailure` | none | ReadApplicationState |
| `InputReceived` | none (some input arrived; which input is unspecified) | ReadApplicationState |
| `Visible` | `bool` | none |
| `CustomMessage` | `(message: String, payload: String)` from a worker | none |
| `FileSystemCreate`, `FileSystemRead`, `FileSystemUpdate`, `FileSystemDelete` | `Vec<(PathBuf, Option<FileMetadata>)>`, after `watch_filesystem()` | none |
| `PermissionRequestResult` | `PermissionStatus` (`Granted` or `Denied`) | none |
| `SessionUpdate` | `Vec<SessionInfo>`, plus `Vec<(String, Duration)>` resurrectable sessions | ReadApplicationState |
| `RunCommandResult` | `Option<i32>` exit code, `Vec<u8>` stdout, `Vec<u8>` stderr, `Context` | none |
| `WebRequestResult` | `u16` status, `BTreeMap` headers, `Vec<u8>` body, `Context` | none |
| `CommandPaneOpened` | `u32` terminal pane id, `Context` | ReadApplicationState |
| `CommandPaneExited` | `u32`, `Option<i32>` exit code, `Context`; the pane stays open | ReadApplicationState |
| `PaneClosed` | `PaneId` | ReadApplicationState |
| `EditPaneOpened`, `EditPaneExited` | `u32` (plus `Option<i32>` on exit), `Context` | ReadApplicationState |
| `CommandPaneReRun` | `u32`, `Context` | ReadApplicationState |
| `FailedToWriteConfigToDisk` | `Option<String>` file path | ReadApplicationState |
| `ListClients` | `Vec<ClientInfo>`, the reply to `list_clients()` | none at delivery; the `list_clients()` command needs ReadApplicationState |
| `HostFolderChanged` | `PathBuf` new host folder | none |
| `FailedToChangeHostFolder` | `Option<String>` error | none |
| `PastedText` | `String` | none |
| `ConfigWasWrittenToDisk` | none | none |
| `WebServerStatus` | `WebServerStatus` (`Online(url)`, `Offline`, `DifferentVersion(v)`) | StartWebServer |
| `FailedToStartWebServer` | `String` error | none |
| `BeforeClose` | none; fires before the plugin unloads | none |
| `InterceptedKeyPress` | `KeyWithModifier`, consumed instead of processed | none at delivery; `intercept_key_presses()` needs InterceptInput |
| `UserAction` | `Action`, `ClientId`, `Option<u32>` terminal id, `Option<ClientId>` CLI client | InterceptInput |
| `PaneRenderReport` | `HashMap<PaneId, PaneContents>`, periodic pane contents with ANSI | ReadPaneContents |
| `ActionComplete` | `Action`, `Option<PaneId>`, `Context`, the reply to `run_action` | none at delivery; `run_action` needs RunActionsAsUser |
| `CwdChanged` | `PaneId`, `PathBuf` new cwd, `Vec<ClientId>` focused clients | ReadApplicationState |
| `CommandChanged` | `PaneId`, `Vec<String>` argv, `bool` is_foreground, `Vec<ClientId>` focused clients | ReadApplicationState |
| `AvailableLayoutInfo` | `Vec<LayoutInfo>`, `Vec<LayoutWithError>` | ReadApplicationState |
| `PluginConfigurationChanged` | `BTreeMap<String, String>` new configuration | ReadApplicationState |
| `HighlightClicked` | `{ pane_id, pattern, matched_string, context }`; `matched_string` is capture group 1 when present | ReadApplicationState |
| `InitialKeybinds` | `KeybindsVec` | none |
| `HostTerminalThemeChanged` | `HostTerminalThemeMode` (`Dark` or `Light`), from CSI 2031 or DSR 997 | none |
| `SoftKeyboardVisibilityChanged` | `bool` | ReadApplicationState |
| `HintText` | `BTreeMap<usize, StyledText>` | ReadApplicationState |
| `ActivePaneScroll` | `Option<(usize, usize)>` | ReadApplicationState |

`Context` is a `BTreeMap<String, String>` the caller passes to an async command and Zellij echoes on the matching reply event; it is how a plugin correlates replies with requests. `ListClients` has no `Context`, so its replies cannot be matched to a request.

`CwdChanged` and `CommandChanged` come from one server-side probe. Every second (`UPDATE_AND_REPORT_CWDS_INTERVAL_MS` in `zellij-server/src/background_jobs.rs`), `Pty::update_and_report_cwds` in `zellij-server/src/pty.rs` inspects only the terminal panes that produced output since the last tick. It reads each pane's root-process cwd and emits `CwdChanged` when it differs from the last value, then discovers the foreground command (with `post_command_discovery_hook` applied) and emits `CommandChanged` when that differs. Both events broadcast to every subscribed plugin. A pane that prints nothing is not re-probed, so a change in a silent pane surfaces on its next output.

Delivery behaviours that are easy to miss:

- `Visible` fires for plugins in a tab being hidden or shown, and for plugins in the floating layer when floating panes are toggled (`Tab::notify_floating_plugins_of_visibility` in `zellij-server/src/tab/mod.rs`).
- `HostTerminalThemeChanged` replays the last known host mode to a plugin at the moment it subscribes (`WasmBridge::send_host_terminal_theme_mode_to_plugin`), so a plugin loaded after the host reported still learns the mode.
- A cached permission grant produces no `PermissionRequestResult` on later loads; subscribed state starting to flow is the evidence of a grant (observed on 0.44.3).
- A `SessionUpdate` manifest for the current session can arrive transiently partial while `PaneUpdate`, `list-panes --json --all`, and the serialized session metadata still show the full session (observed on 0.44.3). `PaneUpdate` is the complete roster.
- `InputReceived` fires for every non-mouse action taking `route_action` (`if !action.is_mouse_action()` in [`zellij-server/src/route.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/route.rs), `route_thread_main` and `route_action`, delivered via `WasmBridge::update_plugins` at `v0.45.1`), including CLI list, query, and write actions rather than physical keystrokes alone (subject to client targeting, subscription, and `ReadApplicationState`).
- `UserAction` carries no plugin or client target and broadcasts to every subscribed plugin instance holding `InterceptInput` ([`zellij-server/src/plugins/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/mod.rs), `plugin_thread_main`; `WasmBridge::update_plugins` and `check_event_permission` at `v0.45.1`). CLI actions without a `ProtobufAction` encoding (such as `ListPanes` and `ListTabs` in [`zellij-utils/src/plugin_api/action.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/plugin_api/action.rs) and [`zellij-utils/src/plugin_api/event.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/plugin_api/event.rs)) log `Failed to convert Action to protobuf` in `apply_event_to_plugin` to the server log, which rotates at `LOG_MAX_BYTES` = 16 MiB ([`zellij-utils/src/logging.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/logging.rs), `configure_logger`).
- From `v0.45.0` (commit [`8c5bc6f0`](https://github.com/zellij-org/zellij/commit/8c5bc6f0), verified on `v0.45.0` and `v0.45.1`), outer-terminal focus reports (`?1004`) take a dedicated `ClientToServerMsg::HostTerminalFocusChanged` route rather than `UserAction` ([`extract_focus_reports`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-client/src/stdin_handler.rs) through `route_thread_main` to `Screen::host_terminal_focus_changed` in [`zellij-server/src/screen.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs)). Screen tracks outer focus per client (`client_host_focused`) separately from the active pane, and forwards focus transitions to the already-active terminal pane if it enabled `?1004` (`Tab::send_host_focus_event_to_pane` and `Grid::focus_event` in [`zellij-server/src/panes/grid.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/grid.rs)) without changing which pane is active (duplicate states and another host-focused client holding the same pane suppress forwarding).

**Clientless startup replay (0.45.1).** [`WasmBridge::apply_cached_events_and_resizes_for_plugin`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/wasm_bridge.rs) replays cached startup events only to connected clients. A plugin that finishes loading after the detached bootstrap client leaves receives no replay. [`Screen::generate_and_report_pane_state`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs) likewise targets clients in `active_tab_ids`, so no new `PaneUpdate` reaches it while clientless. A late-loading plugin can remain without topology until a client attaches. Upstream [#5706](https://github.com/zellij-org/zellij/pull/5706) replays cached events to existing plugin instances instead (unreleased).

**Client-bound tab state and detached geometry (0.45.1).** [`Screen::generate_and_report_tab_state`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs) builds a `TabUpdate` for each client in `active_tab_ids` and routes it to that client's plugin instance. `Screen::targeted_plugin_ids` includes subscribed background plugins. `TabInfo.active` identifies that client's viewed tab; `other_focused_clients` lists the other viewers and is empty in mirrored sessions, where `active` still identifies the shared tab.

[`start_server_detached`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-client/src/lib.rs) seeds a detached session at 50 columns by 50 rows. The temporary client used by `attach --create-background` counts as a viewer: `Screen::apply_layout` and `Screen::add_client` insert it into `connected_clients` and `active_tab_ids`, so its bound plugin can receive an active tab at that placeholder size. A positive client count does not distinguish detached creation from an attached terminal. `Screen::recompute_tab_size` uses only clients actively viewing the tab and leaves a tab unchanged when there are none. Hidden tabs therefore retain detached geometry until viewed.

On `ScreenInstruction::RemoveClient`, the screen removes the client and calls `Screen::log_and_report_session_state`. That reports `connected_clients` from `active_tab_ids.len()` and broadcasts `SessionUpdate` with no plugin or client target. [`WasmBridge::message_is_directed_at_plugin`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/wasm_bridge.rs) delivers that broadcast to every instance. Through 0.45.1, `WasmBridge::remove_client` removes the connected-client entry, not its plugin instances, so the surviving instance can observe the count returning to zero; `WasmBridge::add_client` starts an instance only for plugins with none already keyed to that client id, and [`SessionState::new_client`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/lib.rs) hands out the lowest free id, so the first terminal to attach after detached creation reuses the temporary client's id and rebinds the surviving instance instead of starting a new one. From 0.46.0 onward, `SessionState::new_client` monotonically advances `next_client_id` instead of reusing ids, and `WasmBridge::remove_client` calls `plugin_map.remove_plugin_clients(client_id)` to unload non-shared plugin instances from `plugin_assets` while retaining `plugin_metadata` to reload them for future clients; while zero clients are attached, no plugin runs to observe the zero-client `SessionUpdate` or answer name-only pipes, and a CLI `pipe --plugin` call through `get_or_load_plugins` cannot deduplicate against unloaded `plugin_metadata` and spawns another plugin entry (verified against [`v0.46.1/zellij-server/src/plugins/wasm_bridge.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/plugins/wasm_bridge.rs)).

### Commands (host functions)

The shims in `zellij-tile/src/shim.rs` are grouped below by the permission `check_command_permission` requires. Signatures are abbreviated. [docs.rs](https://docs.rs/zellij-tile/0.45.1/zellij_tile/shim/index.html) carries the full forms.

**Ungated.** `subscribe(&[EventType])`, `unsubscribe(&[EventType])`, `request_permission(&[PermissionType])`, `set_selectable(bool)`, `show_cursor(Option<(x, y)>)`, `set_self_mouse_selection_support(bool)`, `get_plugin_ids() -> PluginIds`, `get_zellij_version() -> String`, `set_timeout(secs: f64)` (replies with `Timer`), `hide_self()`, `show_self(float_if_hidden)`, `close_self()`, `focus_last_pane()`, `post_message_to(PluginMessage)` (plugin to worker), `post_message_to_plugin(PluginMessage)` (worker to plugin, delivered as `CustomMessage`), `report_panic(&PanicHookInfo)`, `scan_host_folder(&Path)`, `watch_filesystem()` (enables the `FileSystem*` events). `get_focused_tab(&Vec<TabInfo>)` is a local helper that calls no host function. `close_self()` sends `PluginInstruction::Unload(env.plugin_id)`, which unloads every client replica sharing that `plugin_id` (not distinct plugin ids sharing the same path and configuration; [`zellij_exports.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/zellij_exports.rs), `WasmBridge::unload_plugin` in [`wasm_bridge.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/wasm_bridge.rs), `PluginMap::remove_plugins` in [`plugin_map.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/plugin_map.rs), `v0.45.1`).

**Deferred panes and suppression (0.45.1 / 0.46.1).** [`screen_thread_main`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs) defers any `AddPlugin` with `tab_index == None` into `pending_events_waiting_for_client` whenever `active_tab_ids` is empty. On 0.45.x, that affects CLI-pipe `AddPlugin` calls with no client attached, and can also park background `load_plugins` `AddPlugin` instructions after `--create-background` when a `ScreenInstruction::RemoveClient(1)` (from the exiting bootstrap client or a reused-id CLI probe) runs after `Screen::apply_layout` and empties `active_tab_ids` before `AddPlugin` arrives. From 0.46.0 onward, because `Screen::apply_layout` skips `add_client` for the disconnected `--create-background` bootstrap client, background `load_plugins` `AddPlugin` instructions are deterministically parked in `pending_events_waiting_for_client` until the first real client attaches (verified against [`v0.46.1/zellij-server/src/screen.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs)). The plugin can run before its pane exists; attaching re-enqueues the deferred instruction, and `AddPlugin` reports session state after materializing the pane. [`hide_self`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/zellij_exports.rs) sends `SuppressPane` for the plugin id. That screen handler searches only tiled and floating panes (`Tab::has_non_suppressed_pane_with_pid`): if neither contains the pane, the hide is dropped, not retried. It always calls `Screen::log_and_report_session_state`, even when the pane is absent or already suppressed, producing a fresh `PaneUpdate` for subscribed, permitted targets. `Screen::generate_and_report_pane_state` includes every tab; [`Tab::pane_infos`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs) includes suppressed panes with `is_suppressed = true` and `is_floating = false`. A hide-on-manifest rule therefore needs to exclude already suppressed panes to avoid a report loop.

**ReadApplicationState.** `generate_random_name()`, `get_layout_dir()`, `get_focused_pane_info() -> Result<(usize, PaneId)>`, `get_pane_info(PaneId) -> Option<PaneInfo>`, `get_tab_info(tab_id) -> Option<TabInfo>`, `get_pane_pid(PaneId) -> Result<i32>`, `get_pane_running_command(PaneId) -> Result<Vec<String>>`, `get_pane_cwd(PaneId) -> Result<PathBuf>`, `get_session_list() -> Result<SessionListSnapshot>`, `list_clients()` (replies with `ListClients`), `save_session()`, `current_session_last_saved_time() -> Option<u64>` in milliseconds, `dump_layout(name)`, `dump_session_layout()` and `dump_session_layout_for_tab(idx)` (KDL plus `LayoutMetadata`), `parse_layout(&str) -> Result<LayoutMetadata, LayoutParsingError>`.

`get_pane_pid`, `get_pane_running_command`, and `get_pane_cwd` are synchronous round trips to the server's PTY thread. `get_pane_pid` returns the pane's root process id. `get_pane_running_command` returns the discovered foreground command and falls back to the root process's argv; `get_pane_cwd` returns the root process's cwd (`Pty::get_pane_running_command`, `Pty::get_pane_cwd`).

**ChangeApplicationState** covers most of the catalog:

- Focus and navigation: `focus_terminal_pane(id, float_if_hidden, in_place_if_hidden)`, `focus_plugin_pane(...)`, `focus_pane_with_id(PaneId, ...)`, `focus_next_pane()`, `focus_previous_pane()`, `move_focus(Direction)`, `move_focus_or_tab(Direction)`, `switch_tab_to(idx)`, `go_to_tab(idx)`, `go_to_tab_name(&str)`, `focus_or_create_tab(&str)`, `toggle_tab()`, `go_to_next_tab()`, `go_to_previous_tab()`, `switch_to_input_mode(&InputMode)`, `focus_host_session()`.
- Pane lifecycle and shape: `new_pane()`, `close_focus()`, `close_terminal_pane(id)`, `close_plugin_pane(id)`, `close_pane_with_id(PaneId)`, `close_multiple_panes(Vec<PaneId>)`, `rename_terminal_pane`, `rename_plugin_pane`, `rename_pane_with_id`, `undo_rename_pane()`, `toggle_focus_fullscreen()`, `toggle_pane_id_fullscreen(PaneId)`, `toggle_focus_no_ui_fullscreen()`, `toggle_pane_frames()`, `set_pane_frame_style(PaneFrameStyle)`, `toggle_pane_embed_or_eject[_for_pane_id]`, `toggle_pane_borderless(PaneId)`, `set_pane_borderless(PaneId, bool)`, `move_pane[_with_direction|_with_pane_id|_with_pane_id_in_direction]`, `replace_pane_with_existing_pane(replace, existing, suppress_replaced)`, `set_floating_pane_pinned(PaneId, bool)`, `stack_panes(Vec<PaneId>)`, `float_multiple_panes`, `embed_multiple_panes`, `change_floating_panes_coordinates(Vec<(PaneId, FloatingPaneCoordinates)>)`, `group_and_ungroup_panes(group, ungroup, for_all_clients)`, `highlight_and_unhighlight_panes(highlight, unhighlight)`, `set_pane_color(PaneId, fg, bg)`, `hide_pane_with_id(PaneId)`, `show_pane_with_id(PaneId, float, focus)`, `toggle_floating_panes(Option<u64> tab_id)`, `show_floating_panes(tab)`, `hide_floating_panes(tab)`, `set_pane_regex_highlights(PaneId, Vec<RegexHighlight>)`, `clear_pane_highlights(PaneId)`, `set_soft_keyboard(bool)`. For tiled panes, `MovePane` `Left` swaps with the most recently active selectable pane whose right edge directly meets the focused pane's left edge and overlaps vertically (with special stack handling) and does nothing with no wrap-around when no candidate exists; for floating panes, it shifts coordinates instead (`Tab::move_pane_left` and `Pane::is_directly_left_of` in [`zellij-server/src/tab/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs), `TiledPanes::move_pane_left` in [`tiled_panes/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/mod.rs), `TiledPaneGrid::next_selectable_pane_id_to_the_left` in [`tiled_pane_grid.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/tiled_pane_grid.rs), and `FloatingPaneGrid::move_pane_left` in [`floating_pane_grid.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/floating_panes/floating_pane_grid.rs), `v0.45.1`).
- Resize and scroll: `resize_focused_pane(Resize)`, `resize_focused_pane_with_direction(Resize, Direction)`, `resize_pane_with_id(ResizeStrategy, PaneId)`, `scroll_up` and `scroll_down`, `scroll_to_top` and `scroll_to_bottom`, `page_scroll_up` and `page_scroll_down` (each also as `_in_pane_id`), `edit_scrollback[_for_pane_with_id]`, `clear_screen[_for_pane_id]`.
- Tabs: `new_tab(name, cwd) -> Option<usize>`, `new_tab_unfocused(name, cwd) -> Option<usize>`, `new_tabs_with_layout(kdl: &str) -> Vec<usize>`, `new_tabs_with_layout_info(LayoutInfo)`, `close_focused_tab()`, `close_tab_with_index(usize)`, `close_tab_with_id(u64)`, `rename_tab(position, name)`, `rename_tab_with_id(u64, name)`, `undo_rename_tab()`, `toggle_active_tab_sync()`, `break_panes_to_new_tab(ids, name, focus)`, `break_panes_to_tab_with_index`, `break_panes_to_tab_with_id`.
- Sessions: `switch_session(Option<&str>)`, `switch_session_with_layout`, `switch_session_with_cwd`, `switch_session_with_focus(name, tab, (pane_id, is_plugin))`, `rename_session(&str)`, `kill_sessions(&[names])`, `delete_dead_session(name)`, `delete_all_dead_sessions()`, `detach()`, `disconnect_other_clients()`, `quit_zellij()`.
- Plugins, signals, and layouts: `reload_plugin_with_id(u32)`, `load_new_plugin(url, config, in_background, skip_cache)`, `send_sigint_to_pane_id(PaneId)`, `send_sigkill_to_pane_id(PaneId)`, `rerun_command_pane(terminal_id)`, `save_layout(name, kdl, overwrite)`, `delete_layout(name)`, `rename_layout(old, new)`, `edit_layout(name, ctx)`, `override_layout(LayoutInfo, retain_terminals, retain_plugins, active_tab_only, ctx)`, `previous_swap_layout()`, `next_swap_layout()`.

**RunCommands.** `run_command(&[&str], Context)` and `run_command_with_env_variables_and_cwd(cmd, env, cwd, ctx)` (both reply with `RunCommandResult`), the `open_command_pane*` family (`open_command_pane`, `_floating`, `_in_place`, `_near_plugin`, `_floating_near_plugin`, `_in_place_of_plugin(close_after)`, `_in_place_of_pane_id`, `_background`, each `(CommandToRun, [coords,] Context) -> Option<PaneId>`), `open_command_pane_in_new_tab`, and the doc-hidden `exec_cmd(&[&str])`. `run_command` inherits the server's environment and uses the plugin's host directory as cwd. The [shim](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-tile/src/shim.rs#L829-L861) passes `.`. The server [resolves relative paths](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/zellij_exports.rs#L142-L158) against `plugin_cwd`. Use `run_command_with_env_variables_and_cwd` to supply environment variables and a cwd. `run_command` and timers keep working with zero clients attached (observed on 0.44.3).

**OpenFiles.** The `open_file*` family mirrors the command-pane variants, each `(FileToOpen, [coords,] Context) -> Option<PaneId>`, plus `open_edit_pane_in_place_of_pane_id` and `open_editor_pane_in_new_tab`.

**OpenTerminalsOrPlugins.** The [terminal-opening shims](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-tile/src/shim.rs#L492-L588): `open_terminal`, `_near_plugin`, `_floating`, `_floating_near_plugin`, `_in_place`, `_in_place_of_plugin`, and `open_terminal_pane_in_place_of_pane_id`. Each returns `Option<PaneId>`. Other calls: `new_tiled_pane_in_tab(tab_position) -> Option<PaneId>`, `open_plugin_pane_floating(url, config, coords, ctx)`, `open_plugin_pane_in_new_tab`, `start_or_reload_plugin(url)`.

**WriteToStdin.** `write(Vec<u8>)` and `write_chars(&str)` to the focused pane; `write_to_pane_id` and `write_chars_to_pane_id` to a given pane.

**Other gates.**

| Permission | Commands |
| --- | --- |
| WebAccess | `web_request(url, HttpVerb, headers, body, ctx)`, replying with `WebRequestResult` |
| WriteToClipboard | `copy_to_clipboard(text)` |
| Reconfigure | `reconfigure(kdl: String, save_to_disk: bool)`, `rebind_keys(unbind, rebind, save)` |
| FullHdAccess | `change_host_folder(PathBuf)`, `list_windows_volumes()` (Windows only; the result arrives as `FileSystemUpdate`) |
| InterceptInput | `intercept_key_presses()`, `clear_key_presses_intercepts()` |
| ReadCliPipes | `block_cli_pipe_input(pipe_id)`, `unblock_cli_pipe_input(pipe_id)`, `cli_pipe_output(pipe_id, output)` |
| MessageAndLaunchOtherPlugins | `pipe_message_to_plugin(MessageToPlugin)` |
| StartWebServer | `start_web_server()`, `stop_web_server()`, `query_web_server_status()`, `share_current_session()`, `stop_sharing_current_session()`, `generate_web_login_token(label, read_only)`, `revoke_web_login_token(label)`, `list_web_login_tokens()`, `revoke_all_web_tokens()`, `rename_web_token(old, new)` |
| RunActionsAsUser | `run_action(Action, Context)`, replying with `ActionComplete` |
| ReadSessionEnvironmentVariables | `get_session_environment_variables()` |
| ReadPaneContents | `get_pane_scrollback(PaneId, full) -> Result<PaneContents>` |

**Focus actuation.** Focus commands act for the client that owns the calling plugin replica: Zellij runs one replica per `(plugin, client)`, so an attached human client's replica calling `focus_pane_with_id` / `focus_terminal_pane` routes with that human client's `env.client_id` and switches only that client's tab and pane, without needing a prior keystroke (verified on 0.46.1). When the target pane is already focused for that client, Zellij skips the switch and emits no state update. Plugin focus calls and CLI `action focus-pane-id` wait for screen-thread completion before returning, and `ListClients` reads that same state through the FIFO screen queue without lag (verified in source on 0.44.2 to 0.45.1, and live on 0.46.1). From the CLI, `action focus-pane-id` routes to `last_active_client` (set only by `ClientToServerMsg::Key` and cleared on detach), falling back to the ephemeral CLI client id when unset (logging a non-fatal `active tab not found` and exiting 0 without moving any attached client): a CLI focus moves `last_active_client`, or no attached client when none has sent a key, so another client's row keeps its pre-action pane. Switching tabs restores focus to the destination tab's stored or default `focus_pane_id` (or another active pane there) with no special exclusion for non-work panes, so tab arrival can focus a sidebar pane ([`Screen::switch_active_tab`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs), `Screen::move_clients_between_tabs`, `Tab::add_multiple_clients` and `Tab::add_client` in [`zellij-server/src/tab/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs), `v0.45.1`).

### Types

The shapes below are from `zellij-utils/src/data.rs` at the baseline; docs.rs has the rest.

```rust
enum PaneId { Terminal(u32), Plugin(u32) }

struct PaneManifest { panes: HashMap<usize /* tab position */, Vec<PaneInfo>> }
```

Identity fields in [`PaneInfo`, `PaneListEntry`, and `TabInfo`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/data.rs):

| Type | Field | Meaning |
| --- | --- | --- |
| `PaneInfo` | `id: u32`, `is_plugin: bool` | Pane identifier in the terminal or plugin namespace |
| `PaneListEntry` | `tab_id: usize` | Stable containing-tab id within the live session |
| `PaneListEntry` | `tab_position: usize`, `tab_name: String` | Current tab position and display name |
| `TabInfo` | `tab_id: usize` | Stable tab id within the live session |
| `TabInfo` | `position: usize`, `name: String` | Current tab position and display name |

CLI `terminal_<n>` maps to `PaneId::Terminal(n)` and `PaneInfo { id: n, is_plugin: false, ... }`. CLI `plugin_<n>` maps to the plugin variant and `is_plugin: true`.

Terminal ids come from one shared `AtomicU32` counter per server starting at `0` (`fetch_add(1)`), shared across all tabs and tiled and floating panes, and plugin panes use a separate server-wide `next_plugin_id` counter from `0`. Closing a pane removes its entry without recycling the id (the `u32` terminal counter wraps only after 2^32 allocations). Ids are allocated before PTY spawn, including for start-held panes, so allocation order can have gaps when a spawn fails. Sources: [Unix terminal allocation](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_unix.rs#L459-L464) ([constructor](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_unix.rs#L307-L318)), [Windows terminal allocation](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_windows.rs#L661-L666) ([constructor](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_windows.rs#L388-L401)), [spawn and start-held reservation](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/pty.rs#L1063-L1074), [tab tiled and floating layout spawns](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/pty.rs#L1228-L1267), [pane close](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/pty.rs#L1801-L1829), and [plugin allocation](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/wasm_bridge.rs#L307-L318). By contrast, `Screen::get_new_tab_id` computes `*self.tabs.keys().last() + 1`, so closing the highest-id tab (`Screen::close_tab_by_id`) allows the next new tab to reuse that `tab_id`: tab ids are stable while live, not permanently unique across a session's lifetime ([`zellij-server/src/screen.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs), `v0.45.1`).

`PaneInfo` itself has no tab identity. Match each manifest key to `TabInfo.position`, then read that entry's stable `TabInfo.tab_id`. Native `list-panes` returns both fields in `PaneListEntry`. These ids are not resurrection identities. A disposable 0.45.1 session with one remaining tab at id `1` and terminal pane id `1` resurrected with both at `0`, retaining its tab name.

`PaneInfo` fields:

| Group | Fields |
| --- | --- |
| Identity | `id: u32`, `is_plugin` |
| Display | `title` (renamable) |
| State | `is_focused`, `is_fullscreen`, `is_floating`, `is_suppressed`, `is_selectable`, `exited`, `exit_status: Option<i32>`, `is_held` |
| Geometry | `pane_x`, `pane_y`, `pane_rows`, `pane_columns` (including the frame); `pane_content_x`, `pane_content_y`, `pane_content_rows`, `pane_content_columns` (excluding it); `cursor_coordinates_in_pane: Option<(usize, usize)>` |
| Spawn | `terminal_command: Option<String>` (a command pane's launch command, not its live foreground command), `plugin_url: Option<String>` |
| Per-client chrome | `index_in_pane_group: BTreeMap<ClientId, usize>`, `default_fg`, `default_bg` (color strings) |

`PaneInfo` carries no pid, cwd, or live command. Read those through the `get_pane_*` commands or the `CwdChanged` and `CommandChanged` events. `is_held` means a command pane waits for input before its first run or after exit. Check `exited` to distinguish these states ([`TerminalPane::exited`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/terminal_pane.rs#L1182-L1190)). `is_focused` is per layer (tiled and floating separately) and aggregated across clients via `ActivePanes::pane_id_is_focused` (`zellij-server/src/panes/active_panes.rs`), with no uniqueness guarantee: a session with one listed client has reported several `is_focused: true` terminal panes in one tab after SSH reconnect churn (observed on 0.44.3), toggling floating panes flips `TabInfo.are_floating_panes_visible` without changing `PaneInfo.is_focused` on either layer, and `ScreenInstruction::FocusNextPane` (`zellij-server/src/screen.rs`) updates focus without calling `Screen::log_and_report_session_state`. The `(client_id, pane_id)` pairs from `list_clients()` are the per-client focus record, and they include plugin panes.

| Type | Fields (abridged) |
| --- | --- |
| `TabInfo` | `position`, `name`, `active`, `panes_to_hide`, `is_fullscreen_active`, `is_sync_panes_active`, `are_floating_panes_visible`, `other_focused_clients: Vec<ClientId>`, `active_swap_layout_name`, `is_swap_layout_dirty`, `viewport_rows`, `viewport_columns`, `display_area_rows`, `display_area_columns`, `selectable_tiled_panes_count`, `selectable_floating_panes_count`, `tab_id: usize`, `has_bell_notification`, `is_flashing_bell` |
| `SessionInfo` | `name`, `tabs: Vec<TabInfo>`, `panes: PaneManifest`, `connected_clients: usize`, `is_current_session`, `available_layouts`, `plugins: BTreeMap<u32, PluginInfo>`, `web_clients_allowed`, `web_client_count`, `tab_history` and `pane_history: BTreeMap<ClientId, Vec<PaneId>>`, `creation_time` |
| `SessionListSnapshot` | `live_sessions: Vec<SessionInfo>`, `resurrectable_sessions: Vec<(String, Duration)>` |
| `ClientInfo` | `client_id: ClientId` (`u16`), `pane_id: PaneId`, `running_command: String`, `is_current_client` |
| `PluginIds` | `plugin_id: u32`, `zellij_pid: u32`, `initial_cwd: PathBuf`, `client_id: ClientId` |
| `CommandToRun` | `path: PathBuf`, `args: Vec<String>`, `cwd: Option<PathBuf>` |
| `FileToOpen` | `path`, `line_number: Option<usize>`, `cwd: Option<PathBuf>` |
| `FloatingPaneCoordinates` | `x`, `y`, `width`, `height: Option<PercentOrFixed>`, `pinned: Option<bool>`, `borderless: Option<bool>` |
| `PercentOrFixed` | `Percent(usize)` (1 to 100) or `Fixed(usize)` |
| `LayoutInfo` | `BuiltIn(String)` (`"default"`, `"compact"`, `"welcome"`), `File(String, LayoutMetadata)`, `Url(String)`, `Stringified(String)` raw KDL |
| `MessageToPlugin` | `plugin_url: Option<String>`, `destination_plugin_id: Option<u32>`, `plugin_config`, `message_name`, `message_payload`, `message_args`, `new_plugin_args: Option<NewPluginArgs>`, `floating_pane_coordinates` |
| `NewPluginArgs` | `should_float`, `pane_id_to_replace`, `pane_title`, `cwd`, `skip_cache`, `should_focus` |
| `PaneContents` | `viewport: Vec<String>`, `lines_above_viewport` and `lines_below_viewport` (full-scrollback requests only), `selected_text: Option<SelectedText>` |
| `RegexHighlight` | `pattern`, `style: HighlightStyle` (`None`, theme emphasis foreground and background variants, `CustomRgb`, `CustomIndex`), `layer: HighlightLayer` (`Hint` below `Tool` below `ActionFeedback`), `context` (echoed on `HighlightClicked`), `on_hover`, `bold`, `italic`, `underline`, `tooltip_text` |
| `ModeInfo` | `mode: InputMode`, `base_mode`, `keybinds`, `style`, `capabilities`, `session_name`, `editor`, `shell`, web fields |
| `KeyWithModifier` | `bare_key: BareKey` (`Char(c)`, `Enter`, `F(n)`, and others), `key_modifiers: BTreeSet<KeyModifier>` (`Ctrl`, `Alt`, `Shift`, `Super`) |
| `Mouse` | `ScrollUp(usize)`, `ScrollDown(usize)`, `LeftClick`, `RightClick`, `Hold`, `Release`, `Hover` (each `(line: isize, col: usize)`) |
| `InputMode` | `Normal`, `Locked`, `Resize`, `Pane`, `Tab`, `Scroll`, `EnterSearch`, `Search`, `RenameTab`, `RenamePane`, `Session`, `Move`, `Prompt`, `Tmux` |
| `ThemeHue` | `Light`, `Dark`; parses `"light"` and `"dark"` and converts to and from `HostTerminalThemeMode` |

Integer widths differ across tab and pane ids: `TabInfo.tab_id` is `usize`, `close_tab_with_id` and `rename_tab_with_id` take `u64`, `break_panes_to_tab_with_id` takes `usize`, and terminal and plugin ids inside `PaneId` are `u32`.

### Permissions

`PermissionType` has 17 variants ([`plugin_permission.proto`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/plugin_api/plugin_permission.proto)). The website's permissions page lists 14 and omits `WebAccess`, `ReadCliPipes`, and `MessageAndLaunchOtherPlugins`. The pinned docs.rs reference lists all 17.

| Permission | Grants |
| --- | --- |
| `ReadApplicationState` | Most state events and read queries (panes, tabs, sessions, clients) |
| `ChangeApplicationState` | Focus, pane, tab, session, plugin-reload, and layout changes |
| `OpenFiles` | Editor panes |
| `RunCommands` | Background commands and command panes |
| `OpenTerminalsOrPlugins` | New terminal and plugin panes |
| `WriteToStdin` | Writing to a pane's STDIN as the user |
| `WebAccess` | HTTP requests |
| `ReadCliPipes` | Holding, releasing, and writing to CLI pipes |
| `MessageAndLaunchOtherPlugins` | Piping to and launching other plugins |
| `Reconfigure` | Runtime configuration and keybind changes |
| `FullHdAccess` | Changing the host folder beyond the plugin's own |
| `StartWebServer` | The session web server, sharing, and login tokens |
| `InterceptInput` | Intercepting key presses and user actions |
| `ReadPaneContents` | Pane viewport and scrollback |
| `RunActionsAsUser` | Running Zellij actions as the user |
| `WriteToClipboard` | Writing to the clipboard |
| `ReadSessionEnvironmentVariables` | Environment variables present at session creation |

`request_permission(&[...])` raises one floating prompt for the whole batch, and the answer arrives as `PermissionRequestResult`. Zellij caches grants in `<zellij-cache-dir>/permissions.kdl` ([`ZELLIJ_PLUGIN_PERMISSIONS_CACHE`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/consts.rs#L92-L108)), keyed on the exact plugin location string, so two spellings of one path are two plugins. For a `file:` plugin URL, `RunPluginLocation::fmt` emits the bare filesystem path (not the `file:` URL accepted on the CLI), so `request_permission` keys `permissions.kdl` on that bare path string ([`zellij-utils/src/input/layout.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-utils/src/input/layout.rs), `RunPluginLocation::parse`, `RunPluginLocation::fmt`; [`zellij-server/src/plugins/zellij_exports.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-server/src/plugins/zellij_exports.rs), `request_permission`, verified at `v0.44.3`). The file holds one node per plugin location with one child node per granted permission:

```kdl
"/home/user/.local/share/zellij/plugins/session-monitor.wasm" {
    ReadApplicationState
    RunCommands
    Reconfigure
    ChangeApplicationState
}
```

`<zellij-cache-dir>` is Zellij's platform-specific cache directory, resolved through `ProjectDirs`. The cache file is documented only in source. A user revokes grants through the Zellij plugin manager.

### Workers

A worker runs long work off the plugin's main loop, since wasm has no threads. It is declared with `register_worker!(TestWorker, test_worker, TEST_WORKER)`; the namespace is the middle token minus its `_worker` suffix, so this worker is addressed as `"test"`.

```rust
pub trait ZellijWorker<'de>: Default + Serialize + Deserialize<'de> {
    fn on_message(&mut self, message: String, payload: String) {}
}
```

The plugin sends with `post_message_to(PluginMessage { name, payload, worker_name })`. The worker replies with `post_message_to_plugin(...)`, which arrives as a `CustomMessage(message, payload)` event once the plugin subscribes to it. Both directions carry strings, and serialization is the plugin's own choice.

### Pipes

A pipe delivers a message to one or more plugins and launches a named target plugin on the first message, waiting for the load before delivery. The plugin's `pipe` method receives:

```rust
PipeMessage {
    source: PipeSource,        // Cli(input_pipe_id: uuid) | Plugin(source_plugin_id) | Keybind
    name: String,              // user-provided, or a random UUID
    payload: Option<String>,
    args: BTreeMap<String, String>,
    is_private: bool,          // true when targeted at this plugin; false when broadcast
}
```

Pipe routing and flow control follow these rules:

- A pipe with no destination broadcasts to every running plugin. `--plugin <url>` targets one plugin, launching it if absent. The same URL with a different `--plugin-configuration` is a different plugin for destination matching, and a runtime `PluginConfigurationChanged` does not change that identity.
- The server's in-memory compiled wasm module cache is keyed by plugin path rather than content bytes ([`PluginLoader::load_module_from_memory`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/plugin_loader.rs), `v0.45.1`). `--skip-plugin-cache` forces re-reading and recompiling on the load branch (`PluginLoader::start_plugin`), but `pipe_to_specific_plugins` ([`zellij-server/src/plugins/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/mod.rs)) and `WasmBridge::get_or_load_plugins` ([`wasm_bridge.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/plugins/wasm_bridge.rs)) deliver directly to an already-running destination matched by location and configuration without reloading, so `--skip-plugin-cache` does not reload a live matching plugin identity.
- The piping CLI's STDIN is released only after the plugin renders or declines to render. `block_cli_pipe_input(id)` holds the pipeline, `unblock_cli_pipe_input(id)` resumes it, and `cli_pipe_output(id, data)` writes to the CLI's STDOUT independently. Several plugins can hold or feed one pipe by sharing its id.
- When the receiving plugin errors while handling a CLI pipe message, Zellij releases the pipe, so the `zellij pipe` client returns instead of blocking until the plugin unloads (`release_pipe_of_crashed_plugin` in `zellij-server/src/plugins/pipes.rs`).
- `zellij pipe` blocks while a launched plugin's permission prompt is pending.
- Plugin to plugin: `pipe_message_to_plugin(MessageToPlugin)`. The destination `zellij:OWN_URL` expands to the caller's own URL, which lets a plugin launch copies of itself; a configuration-keyed message can then loop.

### Keybind actions

Plugin keybind nodes parse to one variant, `Action::KeybindPipe` in `zellij-utils/src/input/actions.rs`. It carries `plugin: Option<String>`, `plugin_id: Option<u32>` (which takes precedence over `plugin`), `configuration`, `launch_new`, `skip_cache`, optional `cwd`, and pane launch hints. The KDL parser (`zellij-utils/src/kdl/mod.rs`) fills it two ways:

| Node | Fills |
| --- | --- |
| `MessagePlugin "<url>" { ... }` | URL destination, child configuration, optional `cwd`; `launch_new` and `skip_cache` default to `false` unless child nodes set them |
| `MessagePluginId <id> { ... }` | `plugin_id` only; URL, configuration, and cwd stay unset, and `launch_new` and `skip_cache` are always `false` |

A 0.44.x report describes a one-second UI freeze when a keybind dispatches `KeybindPipe` ([zellij #4635](https://github.com/zellij-org/zellij/issues/4635)). This refresh did not reproduce that report on 0.45.1.

## CLI surface

Flags below follow the [0.45.1 CLI definitions](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/cli.rs). Every `--pane-id` accepts `terminal_<n>`, `plugin_<n>`, or a bare number meaning a terminal.

### Top level

```text
zellij [OPTIONS] [COMMAND]
  -s, --session <name>                     name a new session
  -l, --layout <name|path>                 inside a session (or with --session): add the layout's tabs; otherwise start a new session
      --layout-string <kdl>                the same, from a raw KDL string
  -n, --new-session-with-layout <name|path> always start a new session, even from inside one
  -c, --config <file>       [env: ZELLIJ_CONFIG_FILE]
      --config-dir <dir>    [env: ZELLIJ_CONFIG_DIR]
      --data-dir <dir>                     plugin lookup directory
      --max-panes <n>                      opening more panes closes old ones
  -d, --debug
```

| Subcommand | Alias |
| --- | --- |
| `options`, `setup`, `web`, `pipe`, `subscribe` | none |
| `action` | `ac` |
| `list-sessions` | `ls` |
| `list-aliases` | `la` |
| `attach` | `a` |
| `watch` | `w` |
| `kill-session`, `kill-all-sessions` | `k`, `ka` |
| `delete-session`, `delete-all-sessions` | `d`, `da` |
| `run`, `plugin`, `edit` | `r`, `p`, `e` |

`run`, `edit`, `plugin`, `action new-pane`, `action edit`, and `action launch-plugin` print the created pane id (`terminal_<id>` or `plugin_<id>`), and `action new-tab` prints the created tab id. The id is allocated before the screen thread mounts the pane, so a printed id does not prove the pane exists. The YAML converters (`convert-config`, `convert-layout`, `convert-theme`) are gone as of 0.45.0 (release notes, "Breaking Changes for Packagers").

### `attach`

```text
zellij attach [OPTIONS] [SESSION_NAME] [-- <INITIAL_COMMAND>...] [options ...]
  -c, --create               create the session if absent, attached
  -b, --create-background    create the session detached if absent
  -f, --force-run-commands   when resurrecting, run held commands immediately
      --index <n>            pick a session by creation-order index
      --close-on-exit        close the initial command's pane when the command exits
      --start-suspended      hold the initial command until ENTER
  remote and web auth: -t/--token, -r/--remember (4-week re-auth), --forget (delete the saved remote authentication token first), --ca-cert <pem>, --insecure
```

`attach` accepts a trailing `options` subcommand, `zellij attach <session> options --<flag> <value> ...`, which layers option flags onto that client's runtime configuration; the merge rule is in [Command-line options](#command-line-options). `attach` is also the remote client for sessions served by `zellij web`, hence the token and TLS flags. For remote URLs, [`--forget`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-client/src/remote_attach/mod.rs#L44-L50) deletes the saved authentication token for that server. It does not remove local resurrection data. The CLI help calls this "Delete saved session before connecting", which obscures the token-only scope.

For local names, `--create` trusts the session probe: if it misses a live session and no resurrection layout is cached, `start_client` and `attach_with_session_name` start a new server for that same name. Without the creation flag, `match_session_name` selects an exact live name, otherwise a unique live prefix match, otherwise refuses with exit 1. A missed exact name can therefore attach to another live session whose name extends it. A cached layout still causes resurrection without `--create` when the session is not seen live. Sources: [`start_client` and `attach_with_session_name`](https://github.com/zellij-org/zellij/blob/v0.45.1/src/commands.rs), [`match_session_name`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/sessions.rs).

An initial command after `--` runs in the first pane only when `attach` creates the session (`initial_panes_from_cli` in `zellij-utils/src/input/actions.rs`); it becomes a command pane that holds on exit unless `--close-on-exit` is set. With a remote session URL, an initial command exits with status 2 and `Cannot run an initial command on a remote session.`

### `action` catalog

`zellij action <verb>` targets the current session from inside it; `zellij --session <name> action <verb>` targets a session from anywhere.

Session targeting in [`send_action_to_session`](https://github.com/zellij-org/zellij/blob/v0.45.1/src/commands.rs) and [`list_sessions`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/sessions.rs) (verified `v0.44.2` through `v0.46.1`): without `--session` or an inherited `ZELLIJ_SESSION_NAME`, an action targets the sole detected live session, while with several detected live sessions it prints `Please specify the session name to send actions to. The following sessions are active:` to stderr and calls `list_sessions`, exiting 0 on a successful listing before the following `exit(1)` (a listing failure can exit nonzero). With an explicit `--session <name>` absent from detected live sessions (including exited or not-yet-registered sessions), zero live sessions prints `There is no active session!` and exits 1, one other live session prints `Session '<name>' not found. The following sessions are active:` to stderr and exits 1, and several other live sessions print that named stderr banner and call `list_sessions`, normally exiting 0 on a successful listing.

| Group | Verbs |
| --- | --- |
| Query | `list-panes [-t/--tab] [-c/--command] [-s/--state] [-g/--geometry] [-a/--all] [-j/--json]`, `list-tabs [-s/--state] [-d/--dimensions] [-p/--panes] [-l/--layout] [-a/--all] [-j/--json]`, `list-clients`, `current-tab-info [-j/--json]`, `query-tab-names`, `dump-layout`, `dump-screen [--path f] [-f/--full] [-a/--ansi] [-p/--pane-id]` |
| Panes | `new-pane` (flags below), `close-pane [--pane-id]`, `rename-pane [--pane-id] <name>`, `undo-rename-pane [--pane-id]`, `move-pane [--pane-id] [dir]`, `move-pane-backwards`, `resize [--pane-id] <increase\|decrease> [dir]`, `clear`, `toggle-fullscreen [--pane-id]`, `toggle-no-ui-fullscreen [--pane-id]` (covers the UI bars too), `stack-panes -- <id>...` |
| Floating | `toggle-floating-panes`, `show-floating-panes [--tab-id]`, `hide-floating-panes [--tab-id]`, `are-floating-panes-visible` (answers by exit code), `toggle-pane-embed-or-floating`, `toggle-pane-pinned`, `change-floating-pane-coordinates --pane-id [--x --y --width --height --pinned --borderless]` |
| Style | `set-pane-color [--pane-id] [--fg c] [--bg c] [--reset]`, `toggle-pane-borderless`, `set-pane-borderless --pane-id [-b/--borderless]`, `toggle-pane-frames`, `set-pane-frame-style <full\|titles\|none>` |
| Focus | `focus-pane-id <id>` (switches to the tab holding the pane), `focus-next-pane`, `focus-previous-pane`, `focus-last-pane`, `move-focus <dir>`, `move-focus-or-tab <dir>` |
| Tabs | `new-tab [-l/--layout path] [--layout-string kdl] [--layout-dir] [-n/--name] [-c/--cwd] [--initial-plugin url] [--close-on-exit] [--start-suspended] [--block-until-exit[-success\|-failure]] [--no-focus] [-- cmd...]`, `close-tab`, `close-tab-by-id`, `go-to-tab <idx>`, `go-to-tab-by-id`, `go-to-tab-name [--create]`, `go-to-next-tab`, `go-to-previous-tab`, `rename-tab`, `rename-tab-by-id`, `undo-rename-tab`, `move-tab <right\|left>`, `toggle-active-sync-tab` |
| Input | `send-keys [--pane-id] <key>...` (named keys such as `"Enter"`, `"Ctrl c"`, `"Alt Shift b"`), `write [--pane-id] <bytes>...`, `write-chars [--pane-id] <str>`, `paste [--pane-id] <text>` (bracketed paste) |
| Scroll | `scroll-up`, `scroll-down`, `scroll-to-top`, `scroll-to-bottom`, `page-scroll-up`, `page-scroll-down`, `half-page-scroll-up`, `half-page-scroll-down` (all `[--pane-id]`), `edit-scrollback [--pane-id] [--ansi]` |
| Plugins | `launch-plugin <url> [-f/--floating] [-i/--in-place] [--close-replaced-pane] [-c/--configuration k=v,...] [-s/--skip-plugin-cache] [--no-focus] [--tab-id]`, `launch-or-focus-plugin <url> [--move-to-focused-tab] [...]`, `start-or-reload-plugin <url> [-c/--configuration]`, `pipe` (the top-level `zellij pipe` flags plus `-l/--force-launch-plugin`, `-s/--skip-plugin-cache`, `-f/--floating-plugin`, `-i/--in-place-plugin`, `-w/--plugin-cwd`, `-t/--plugin-title`) |
| Layout | `override-layout [path] [--layout-string kdl] [--layout-dir] [--retain-existing-terminal-panes] [--retain-existing-plugin-panes] [--apply-only-to-active-tab]`, `next-swap-layout`, `previous-swap-layout` |
| Session | `detach`, `rename-session <name>`, `save-session` (serialize now), `switch-session <name> [--tab-position] [--pane-id] [-l/--layout] [--layout-string] [--layout-dir] [-c/--cwd]`, `switch-mode <mode>` |
| Theme | `set-dark-theme`, `set-light-theme`, `toggle-theme` |
| Files | `edit <path> [--line-number n] [--direction] [--floating] [--in-place] [--cwd] [--tab-id] [floating geometry]` |

`start-or-reload-plugin` needs a connected client and exits 0 even when the server refuses it (observed on 0.44.3). `dump-screen` has no line-count cap flag; `-f/--full` prepends all retained lines above the viewport bounded by the pane's scrollback buffer and omits lines below a scrolled viewport ([`CliAction::DumpScreen`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/cli.rs), `Action::actions_from_cli`, [`Grid::dump_screen`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/grid.rs), `bounded_push`, `v0.45.1`). Targeting a plugin pane with `write` delivers key events (`Tab::write_to_pane_id`), while its default `dump-screen` returns empty output and `--path` can write that empty file (`Pane::dump_screen`); under in-place replacement (`Tab::suppress_pane_and_replace_with_pid`), the replacement receives its own id and the parked original is keyed by the replacement id, so lookups by the original id miss while writing to or dumping the visible replacement follows its pane type ([`zellij-server/src/tab/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs), `v0.45.1`). For a syntactically valid pane id that no pane in the session holds (verified at `v0.46.1`), `action dump-screen -p`, `action write-chars --pane-id`, and `action write --pane-id` exit 0 without error: `Screen` logs an empty dump (or skips `--path`) for `DumpScreen` and drops `WriteToPaneId` completion without setting an error or exit status, whereas `action focus-pane-id` sets an error message and exits 2 ([`route_action_with_origin`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/route.rs#L513-L706), [`DumpScreen`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L11990-L12045), [`WriteToPaneId`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L14911-L14929), [`FocusPaneWithId`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L14465-L14473), [`individual_messages_client`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/cli_client.rs#L778-L796)).

**`show-floating-panes` and `focus-pane-id` exit matrix (`v0.44.2` to `v0.46.1`).** CLI `--help` states that `show-floating-panes` exits 1 for a missing tab, but source from `v0.44.2` through `v0.46.1` exits 2 with stderr `Tab not found` because `route_action` gives an error message precedence over the numeric exit status, and `focus-pane-id` exits 2 for both missing and already-focused targets; callers must inspect stderr alongside the exit code. `Tab::show_floating_panes_atomic` calls `focus_pane_for_all_clients` on the tab's last selectable floating pane for every client in that tab, so a following `focus-pane-id` on that pane can exit 2 with `already focused`, and when another floating pane is last, showing the layer focuses that pane rather than an earlier float (which also breaks a subsequent source-checked `rimz:focus_pane` because the pressing client's focus moved off its source pane). On a float in a hidden layer, both CLI `focus-pane-id` and the plugin API `focus_pane_with_id(id, false, false)` call `Tab::focus_pane_with_id`, which reveals the hidden floating layer on a successful floating lookup regardless of `should_float_if_hidden`, switches the resolved client to the pane's tab, and focuses that exact floating pane even when another float is last selectable, without hiding an already-visible float (read from source at `v0.44.2` and `v0.46.1`, and observed live at `v0.46.1`).

| Action | Condition | Exit | Stderr | Source (`v0.44.2` to `v0.46.1`) |
| --- | --- | --- | --- | --- |
| `show-floating-panes --tab-id <id>` | Hidden floating layer shown | 0 | empty | `Screen::show_floating_panes_in_tab`, `Tab::show_floating_panes_atomic` |
| `show-floating-panes --tab-id <id>` | Floating layer already visible | 2 | empty | `Screen::show_floating_panes_in_tab` |
| `show-floating-panes --tab-id <id>` | Hidden layer with no selectable float | 1 | empty | `Screen::show_floating_panes_in_tab` |
| `show-floating-panes --tab-id <id>` | Missing tab | 2 | `Tab not found` | `Screen::show_floating_panes_in_tab`, `route_action` error precedence |
| `focus-pane-id <id>` | Target pane focused | 0 | empty | `FocusPaneByPaneId` handler in `screen_thread_main`, `Tab::focus_pane_with_id` |
| `focus-pane-id <id>` | Target pane already focused | 2 | `Pane ... is already focused` | `FocusPaneByPaneId` handler in `screen_thread_main` |
| `focus-pane-id <id>` | Target pane or tab missing | 2 | `Pane with id ... not found` (or tab not found) | `FocusPaneByPaneId` handler in `screen_thread_main` |

**`new-pane` flags.** `-d/--direction <right|down>` (CLI help omits `left`, but [`Direction::from_str`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/data.rs) accepts `left` and both `left` and `right` take the vertical split in `Tab::new_pane` and `TiledPanes::split_pane_id_vertically`, placing the new pane to the right of the anchor; verified `v0.45.0`, `v0.45.1`, and `v0.46.1`; without `-d`, the pane takes the largest free space or splits the focused pane under `stacked_resize`), `-p/--plugin <url>` with `--configuration` and `--skip-plugin-cache`, `--cwd`, `-f/--floating` with `-x`, `-y`, `--width`, `--height` (integer or percent) and `--pinned <bool>`, `-i/--in-place` with `--close-replaced-pane` and `--pane-id` (the pane to replace), `-n/--name`, `-c/--close-on-exit`, `-s/--start-suspended`, `--stacked`, `--near-current-pane`, `--no-focus`, `--borderless <bool>`, `--tab-id`, and the blocking flags below. Placement interacts in these ways:

- `--tab-id` takes precedence over the CLI's pane context and discards its pane anchor. Undirected `new-pane --tab-id` runs `Tab::add_tiled_pane` and `TiledPaneGrid::find_room_for_new_pane` ([`tiled_pane_grid.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/tiled_pane_grid.rs), `v0.45.1`), which can split an eligible unstacked selectable pane inside a nested row rather than inserting at the tab root, and `auto_layout` can reapply a swap layout (`relayout_tiled_panes`). On `v0.44.3`, directional `new-pane --tab-id` spawns the PTY before Screen placement ([`route.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-server/src/route.rs), [`pty.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-server/src/pty.rs), [`screen.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-server/src/screen.rs), [`tab/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-server/src/tab/mod.rs)); if no active-client id is found, the directional arm returns `Ok(())` without mounting or closing the PTY (and on an inactive target tab with another active client, the fallback client id may have no active pane in that tab).
- `--near-current-pane` keeps that anchor for stacked spawns. Combined with `--direction`, it creates nothing while still printing a pane id (observed on 0.44.3).
- `--no-focus` (0.45.0 and later) opens the pane without moving any client's focus, placed relative to the pane the command came from or the explicit tab. On `v0.44.0`, `v0.44.2`, and `v0.44.3`, a successful direction-based split with an active client focuses the newly spawned terminal (`Tab::vertical_split` calling `tiled_panes.focus_pane` in [`zellij-server/src/tab/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.44.3/zellij-server/src/tab/mod.rs)).
- Without tab or pane targeting or a special placement route, a CLI floating pane (`new-pane --floating`) targets `last_active_client` when available, with Screen falling back to another client's tab or the first tab ([`route.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/route.rs), `new_pane_routing`, `route_action`, `v0.45.1`). Bare cell `--width` and `--height` set outer geometry ([`pane_size.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/pane_size.rs), `PaneGeom::apply_floating_pane_position`; `Tab::add_floating_pane`): framed floating panes inset `Offset::frame(1)` from those dimensions (`TerminalPane::get_content_columns`), while borderless panes have no frame offset (`v0.45.1`).

With `stacked_pane_list false`, a `--stacked --no-focus` insert sends the new PTY no resize, leaving its kernel winsize at 0x0 until a frame pass or focus. Observed on 0.45.1 and confirmed in its source: [`TiledPanes::add_pane_to_stack_of_pane_id`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/mod.rs#L476-L509) sets emulator geometry and inserts the pane without resizing its PTY; [`Tab::add_stacked_pane_to_pane_id`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs#L7369-L7395) skips the focus/frame pass when `should_focus` is false. When `add_pane_to_stack_of_pane_id` fails, the PTY payload may already be running (`pty_thread_main`); `Tab::add_stacked_pane_to_pane_id` logs `Failed to add pane to stack` and returns `Ok(())` without mounting or closing the spawned pane and without returning an error to the caller (`v0.45.1`).

**`list-panes` output.** JSON output is an array of [`PaneListEntry`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/data.rs#L2412-L2422): every `PaneInfo` field flattened, plus `tab_id`, `tab_position`, `tab_name`, and, for terminal panes, `pane_command` and `pane_cwd`. With `--command`, `--all`, or `--json`, the server fills those last two per terminal pane through `enrich_panes_with_pty_data` in `zellij-server/src/route.rs`, whichever field flags are set:

| Field | Value | When absent |
| --- | --- | --- |
| `pane_command` | The discovered foreground command joined with spaces, falling back to the root process's argv | The lookup failed or took more than 100 ms |
| `pane_cwd` | The root process's cwd | The lookup failed or took more than 100 ms |
| `terminal_command` | The command a command pane was launched with, unchanged by an in-place re-exec | Not a command pane |

Missing `pane_command` and `pane_cwd` keys are omitted, rather than emitted as `null`. The output has no pid. Each enriched pane costs two sequential round trips to the PTY thread, so a JSON listing of a large session takes time in proportion to its terminal pane count.

`pane_content_rows` and `pane_content_columns` follow the pane's applied frame offsets ([`pane_info_for_pane`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs#L8090-L8103)). A tab's sole framed pane renders without a frame, so its content rectangle equals its outer rectangle. A stacked `--no-focus` newcomer reports the same equality before its first frame pass. Until that pass, the client draws across the outer rectangle. First focus reduces the PTY height by one row with titles or no frames. Full frames reduce height and width by two cells (observed on 0.45.1). `borderless=true` siblings do not lift the framed-pane count. Measuring frame offsets therefore needs two framed panes in the tab and a sized client; content geometry alone cannot distinguish titles from no frames for an expanded stack member.

**Blocking panes.** `--blocking` waits for the command to exit and its pane to close; `--block-until-exit` waits for any exit; `--block-until-exit-success` and `--block-until-exit-failure` return on that status or when the pane closes. `new-pane` and `zellij run` take all four, and `new-tab` takes the three `--block-until-exit` forms. The exit code reaches the caller, so `zellij action new-pane --block-until-exit-success -- cargo test && next-step` chains.

### Targeted tiled splits and close growth (0.45.1)

A directional split targeted by pane id routes to `Tab::vertical_split_of_pane_id` (right/left) or its horizontal counterpart. `Tab::split_of_pane_id` returns successfully without mounting when floating panes are visible or the target is not tiled, leaving the spawned PTY unplaced. It unsets fullscreen and dissolves stack lists when stack-list mode is enabled before splitting. Source: [`Tab` split methods](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs).

A vertical split requires at least twice `MIN_TERMINAL_WIDTH` (10 columns). When the target is narrower, Zellij closes the newly spawned PTY rather than mounting it. Source: [`TiledPanes::can_split_pane_id_vertically`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/mod.rs).

Closing a tiled pane grows aligned neighbours in this order: left, right, above, below. A pane split to the right of a full-height left sidebar is thus the first eligible neighbour when that sidebar closes; work panes farther right do not grow. Source: [`TiledPaneGrid::find_panes_to_grow`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/tiled_pane_grid.rs).

Pane exit handling ([`Pty::spawn_terminal`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/pty.rs) exit callback to `ClosePane` in `screen_thread_main`) and eligible close-time relayout ([`Tab::close_pane`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mod.rs) calling `relayout_tiled_panes`) are not gated on an attached client (`v0.45.1`). Removing a non-pending tab with no remaining selectable tiled panes (`Screen::close_tab_by_id`), however, runs in [`Screen::render_to_clients`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs) under `if has_regular_clients`, so tab cleanup is not necessarily immediate and is deferred while no regular client is attached.

### Pane spawn and listing order

On Unix (verified at `v0.45.1` and `v0.46.1`), [`handle_openpty`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_unix.rs#L227-L235) ([`v0.46.1`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/os_input_output_unix.rs#L250-L258)) registers a `pre_exec` hook that calls `close_fds::close_open_fds(3, &[])` before `.spawn()`, closing file descriptors from 3 upward (including Rust's fork/exec status pipe when it sits at fd 3 or above), so `spawn()` can return before the child calls `exec`. [`pty_thread_main`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/pty.rs#L316-L373) sends `ScreenInstruction::NewPane` once `spawn_terminal` returns, and [`screen_thread_main`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L11153-L11189) inserts the pane via `tab.new_pane` unordered with the child's `exec`, so `list-panes` (`Screen::collect_pane_list`), plugin manifests (`Screen::generate_and_report_pane_state`), and `dump-layout` (`Screen::get_layout_metadata`) can show a pane whose program has not started yet.

### `run`, `edit`, `plugin`

`zellij run [flags] -- <cmd>...` opens a command pane: it stays open after the command exits and shows the exit status on its frame, `ENTER` re-runs it, and `Ctrl-c` closes it. Its flags match `new-pane` without the plugin flags: `-d/--direction` (right or down), `-f/--floating` with geometry and `--pinned` (geometry is ignored for tiled panes; a sized tiled pane needs a layout), `-i/--in-place` with `--close-replaced-pane`, `-c/--close-on-exit`, `-s/--start-suspended`, `-n/--name`, `--cwd`, `-b/--borderless <bool>`, `--near-current-pane`, `--no-focus`, `--stacked`, `--tab-id`, and the blocking flags.

`zellij edit <file>` opens `$EDITOR` or `$VISUAL` (or `scrollback_editor`) in a pane, with `-l/--line-number`, the placement and geometry flags, `--no-focus`, `-b/--borderless`, and `--tab-id`.

`zellij plugin [flags] -- <url>` loads a plugin pane from an `http(s):`, `file:`, or `zellij:` URL, with `-c/--configuration`, `-s/--skip-plugin-cache`, `-f/--floating` with geometry and `--pinned`, `-i/--in-place` with `--close-replaced-pane`, `--no-focus`, `-b/--borderless`, and `--tab-id`.

### `pipe`

```text
zellij pipe [-n/--name n] [-a/--args a=b,...] [-p/--plugin url] [-c/--plugin-configuration k=v,...] [--] <payload>
```

A blank payload reads STDIN line by line, with plugin backpressure, and a plugin's `cli_pipe_output` lands on this command's STDOUT. Without `--plugin` the message broadcasts to every listening plugin. With `--plugin`, the target launches if absent; this path loads a plugin into a session with no client attached, which `start-or-reload-plugin` does not (observed on 0.44.3). `-c/--plugin-configuration` splits entries on `,` with no escape syntax and splits each entry at the first `=` so later `=` characters survive as part of the value ([`PluginUserConfiguration::from_str`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/layout.rs), `v0.45.1`).

### `subscribe` and `watch`

`zellij [--session s] subscribe -p/--pane-id <id>... [-f/--format raw|json] [--ansi] [-s/--scrollback [n]]` streams rendered pane output, the CLI counterpart of the plugin `ReadPaneContents` surface; JSON events are shaped `{ "event": "pane_update", "viewport": [...] }`. A bare `--scrollback` includes all scrollback in the first delivery, and `--scrollback N` the last N lines. `zellij watch [session]` attaches read-only.

### `web`

`zellij web` serves sessions to browsers. The server flags are `--start` (the default), `--stop`, `--status` with `--timeout <seconds>` (default 30), `-d/--daemonize`, `--ip` (default `127.0.0.1`), `--port` (default `8082`), and `--cert` with `--key` (required when not listening on `127.0.0.1`). `--server-startup-timeout` (default 10 seconds) applies only on Windows, where the daemon is polled over TCP; Unix signals startup through a pipe.

Login tokens have their own flags. `--create-token` (shown once) and `--create-read-only-token` (attach as a watcher only) are clap `exclusive(true)`, so neither combines with any other flag, `--token-name` included. `--revoke-token <name>`, `--revoke-all-tokens`, and `--list-tokens` manage existing tokens. The server pairs with the `web_server*` and `web_sharing` options and with `attach`'s token flags.

### `setup` and sessions

`zellij setup` flags: `--check` (print the resolved directories and check the configuration), `--dump-config`, `--dump-layout <name>`, `--dump-swap-layout <name>`, `--dump-plugins [dir]` (write the built-in wasm), `--clean` (ignore the configuration file and use shipped defaults), `--generate-completion <shell>`, `--generate-auto-start <shell>`.

`list-sessions [-s/--short] [-n/--no-formatting] [-r/--reverse]` exits 0 with empty output when no server runs, and marks dead sessions `EXITED - attach to resurrect`. `kill-session <name>` stops a live session, which stays resurrectable. `delete-session [-f/--force] <name>` removes the serialized state, and `--force` kills a live session first. `list-aliases` prints the plugin alias table.

## Configuration

Zellij layers one user KDL file over its built-in defaults. `--config` or `$ZELLIJ_CONFIG_FILE` selects that file directly. Otherwise `--config-dir` or `$ZELLIJ_CONFIG_DIR` selects the directory; without either, Zellij takes the first existing directory among `$HOME/.config/zellij`, the platform default (the XDG path on Linux; `~/Library/Application Support/org.Zellij-Contributors.Zellij` on macOS), and `/etc/zellij`. It uses `config.kdl` inside the selected directory if present, otherwise defaults alone: it does not fall through to the next directory. `zellij setup --dump-config` prints the default file. Zellij watches the active configuration file and applies most changes live ([config resolution](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/config.rs), [directory order](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/home.rs)).

A server that finds no configuration file starts a first-run setup wizard, and while it shows, `action new-pane` mounts are dropped; panes from a layout mount normally (observed on 0.44.3).

### Options catalog

Top-level KDL options are written `option_name value`. `zellij options --help` exposes 54 of them as kebab-case long flags; `env` exists only in KDL, and the web server address and TLS fields are positional `zellij options` arguments (`[WEB_SERVER_IP] [WEB_SERVER_PORT] [WEB_SERVER_CERT] [WEB_SERVER_KEY] [ENFORCE_HTTPS_FOR_LOCALHOST]`). Field names are from `zellij-utils/src/input/options.rs`.

| Option | Values (default first) | Note |
| --- | --- | --- |
| `default_mode` | `normal`, `locked`, or another `InputMode` | Input mode for new clients. Through `v0.45.1` (`v0.44.2` through `v0.45.1`), existing-session attach initializes the current mode from saved config rather than an attach-time `--default-mode` override, and a runtime-only `reconfigure(..., false)` does not update saved config (only a write-to-disk reconfigure via `change_saved_config` can; [`zellij-server/src/lib.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/lib.rs), `start_server_impl`, `reconfigure_runtime_config`). From `v0.46.0` (verified `v0.46.0`, `v0.46.1`), attach reads the merged runtime options ([`SessionConfiguration::get_client_default_input_mode`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/lib.rs)), preserving the saved mode when no override is passed and honouring an override when passed |
| `default_shell` | `$SHELL` | A fresh `attach --create-background` server takes `default_shell` from its config file, never from `attach ... options --default-shell` ([detached creation](#command-line-options)). Without one it runs its own `SHELL` ([`get_default_shell`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/pty.rs)). Either way each spawned pane inherits the server's `SHELL` variable unchanged ([`handle_openpty`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_unix.rs)) |
| `default_cwd` | path | |
| `default_layout` | `default` | Name in the layout directory |
| `layout_dir`, `theme_dir` | path | Default: a subdirectory of the configuration directory |
| `theme`, `theme_dark`, `theme_light` | `default`, or a theme name | The dark and light pair drives `toggle-theme` and switching on host theme reports |
| `explicit_theme_hue` | unset, `dark`, `light` | Pins the session's appearance before the first render and overrides host terminal reports (CSI 2031, DSR 997); unset follows the host |
| `on_force_close` | `detach`, `quit` | Response to SIGTERM, SIGINT, SIGQUIT, SIGHUP |
| `session_name` | string | With `attach_to_session true`, attach when that session exists |
| `attach_to_session` | `false`, `true` | See `session_name` |
| `mirror_session` | `false`, `true` | Multiple clients share one view, or each has its own |
| `mouse_mode` | `true`, `false` | |
| `mouse_click_through` | `false`, `true` | A click on an inactive pane both focuses it and reaches the application; see [Mouse handling](#mouse-handling) |
| `advanced_mouse_actions` | `true`, `false` | Hover effects, pane grouping, mouse resize |
| `mouse_hover_effects` | `true`, `false` | Frame highlight and help text on hover |
| `mouse_hover_tips` | `true`, `false` | Hover tips |
| `mouse_scroll_resize` | `true`, `false` | Ctrl+wheel resizes panes |
| `scroll_mode_sync` | `true`, `false` | Scrolling a pane enters Scroll mode, and leaving the scroll exits it |
| `focus_follows_mouse` | `false`, `true` | |
| `support_kitty_keyboard_protocol` | `true`, `false` | |
| `support_kitty_graphics_protocol` | `true`, `false` | Effective only when the host terminal answers Zellij's startup probe; see [Kitty graphics protocol](#kitty-graphics-protocol) |
| `copy_command` | for example `wl-copy` | Replaces OSC 52 |
| `copy_clipboard` | `system`, `primary` | OSC 52 destination |
| `copy_on_select` | `true`, `false` | |
| `dangerously_enable_paste_buffer_read` | `false`, `true` | Allows reading the paste buffer |
| `osc8_hyperlinks` | `true`, `false` | |
| `osc133_command_selection` | `true`, `false` | OSC 133-aware command selection |
| `word_separators` | `"[]{}<>()"` | Extra characters that end a word selection |
| `host_notification_protocol` | `auto`, `osc9`, `osc99`, `bell`, `off` | How pane notifications reach the host terminal |
| `scroll_buffer_size` | `10000` | Lines per pane |
| `scrollback_editor` | `$EDITOR` or `$VISUAL` | |
| `styled_underlines` | `true`, `false` | |
| `pane_frames` | `true`, `false` | Frame look: `ui { pane_frames { rounded_corners true; hide_session_name true } }` |
| `pane_frame_style` | `titles`, `full`, `none` | Pane frame presentation |
| `simplified_ui` | `false`, `true` | No arrow fonts in plugins |
| `auto_layout` | `true`, `false` | New panes follow the predefined swap layouts |
| `stacked_resize` | `true`, `false` | A pane opened with no direction splits the focused pane, and closing returns the space to that sibling |
| `stacked_pane_list` | `true`, `false` | `list-panes` marks collapsed stack members `is_suppressed` and gives every member the stack's full rectangle (0.45.0 and later) |
| `visual_bell` | `true`, `false` | |
| `show_startup_tips`, `show_release_notes` | `true`, `false` | |
| `session_serialization` | `true`, `false` | See [Session serialization and resurrection](#session-serialization-and-resurrection) |
| `serialize_pane_viewport` | `false`, `true` | The website calls the KDL key `pane_viewport_serialization`; the parser reads `serialize_pane_viewport` (`zellij-utils/src/kdl/mod.rs`). Gates `Grid::serialize` (`zellij-server/src/panes/grid.rs`) inside `Screen::get_layout_metadata` (`zellij-server/src/screen.rs`, including `list-clients`) and is read at session birth (`Screen::reconfigure` in `zellij-server/src/screen.rs` ignores it) |
| `scrollback_lines_to_serialize` | integer; `0` means all | Applies only with viewport serialization |
| `serialization_interval` | seconds; default 60 | See [Session serialization and resurrection](#session-serialization-and-resurrection) |
| `disable_session_metadata` | `false`, `true` | Stops the once-a-second session metadata writer |
| `post_command_discovery_hook` | shell snippet | Rewrites each discovered command (`$RESURRECT_COMMAND`) |
| `env` | `env { KEY "value" }` | Set in every terminal pane; KDL only |
| `web_server` | `false`, `true` | Start the web server with the session; with `web_server_ip` (`127.0.0.1`), `web_server_port` (`8082`), `web_server_cert`, `web_server_key`, `enforce_https_for_localhost` |
| `web_sharing` | `"off"`, `"on"`, `"disabled"` | `disabled` cannot be turned on at runtime |
| `client_async_worker_tasks` | `4`; `0` means the physical core count | Async workers per active client; used by web clients |
| `nested_session_handling` | `ask`, `fullscreen`, `descend`, `never` | Policy when a Zellij client runs inside a Zellij pane |

Frame style resolves as follows: `pane_frames false` gives none; otherwise `pane_frame_style full` gives full, and anything else gives titles ([`PaneFrameStyle::from_options`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/options.rs#L93-L100)). The live style is exposed to pane plugins through `ModeInfo::pane_frame_style`, not through a `zellij action` query. `set-pane-frame-style` re-applies frames and resizes every tiled PTY in every tab even when the requested style is unchanged ([`ScreenInstruction::SetPaneFrameStyle`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs#L9712-L9720)).

Set one pane's frame independently with `--borderless true` on `new-pane`, `run`, `edit`, or `plugin`. Existing panes accept `action set-pane-borderless`. Layout panes accept `borderless=true`.

The file also takes `keybinds`, `themes`, `plugins` (aliases), and `load_plugins` blocks. A top-level `load_plugins` block starts background plugins when a session starts. Layout files can carry it too: the layout is also parsed as configuration and merged over the client's config. The block replaces the background-plugin list rather than extending it; without an override, the built-in list contains `zellij:link` through 0.45.1 and `"zellij:bars" { role "link" }` from 0.46.0 onward (`zellij:link` was removed in 0.46.0; verified against [`v0.46.1/zellij-utils/assets/config/default.kdl`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/assets/config/default.kdl)). Observed on 0.45.1 and 0.46.1; the same layout-to-config and replacement paths exist in 0.44.2+ ([layout loading](https://github.com/zellij-org/zellij/blob/v0.44.2/zellij-utils/src/input/layout.rs), [configuration merge](https://github.com/zellij-org/zellij/blob/v0.44.2/zellij-utils/src/kdl/mod.rs)).

Nested-session detection negotiates over the terminal stream: every client announces itself to the host client whether or not `ZELLIJ` is set in its environment, so `nested_session_handling` also applies across SSH.

### Command-line options

Options from the command line merge into the configuration at two points, with different rules (`Setup::from_cli_args` in `zellij-utils/src/setup.rs`, `Options::merge` and `Options::merge_from_cli` in `zellij-utils/src/input/options.rs`):

| Source | Merge | Effect |
| --- | --- | --- |
| Top-level `zellij options --<flag>` | `Options::merge` | A set flag replaces the configuration value |
| Layout options | `Options::merge` | Between the configuration file and the top-level flags in precedence |
| `zellij attach ... options --<flag>` | `Options::merge`, then `Options::merge_from_cli` | Most options: a set flag replaces the value. Any explicit value of nine booleans becomes `false` (below) |

[`Options::merge_from_cli`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/options.rs#L674-L745) XORs these nine booleans when both operands are present: `simplified_ui`, `mouse_mode`, `pane_frames`, `auto_layout`, `mirror_session`, `session_serialization`, `serialize_pane_viewport`, `focus_follows_mouse`, `mouse_click_through`. On the attach path, [`Setup::from_cli_args`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/setup.rs#L302-L329) has already applied the flags through plain `merge` before [`start_client`](https://github.com/zellij-org/zellij/blob/v0.45.1/src/commands.rs#L748-L753) applies them again through `merge_from_cli`. Each explicit flag is therefore XORed against itself: either `true` or `false` becomes `false`, regardless of `config.kdl`. Omitting the flag preserves the configured value. Every other option, including `support_kitty_keyboard_protocol`, `disable_session_metadata`, and `stacked_pane_list`, takes the flag value. The XOR arm in [`merge_attach_command_options`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/setup.rs#L674-L695) is unreachable from the real CLI: top-level `Options` and `Sessions::Attach` are mutually exclusive commands, so attach always takes the direct-adoption arm there.

Detached creation keeps the layout an `attach` option selects and drops the session options. `zellij attach --create-background <s> options ...` on a fresh name builds the new server's `CliAssets` in `start_server_detached` (`zellij-client/src/lib.rs`) with two separate fields. `layout` carries the layout the launcher resolved from `--default-layout`, which the server reads again with the options that layout sets, so that flag takes effect. `start_server_detached` sends that layout reference (`send_to_server`) and returns without waiting for a parsing acknowledgement, so `start_server_impl` calls [`CliAssets::load_config_and_layout`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/cli_assets.rs) asynchronously (scheduling relative to launcher exit is not guaranteed), whereas `action new-tab --layout` reads and parses the layout file in the CLI client before dispatch ([`Action::actions_from_cli`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/actions.rs), `v0.45.1`). `configuration_options` comes from `CliArgs::options()`, which reads only a top-level `zellij options` command, so it is empty and the server runs on its configuration file and the layout's options. `--default-shell` and `--default-cwd` therefore do nothing: the first pane runs the server's `SHELL` in the directory of the process that ran the command (all three observed on 0.45.1). On Unix, the server inherits its process environment from the spawning client (`spawn_server` and `start_server_detached` in [`zellij-client/src/lib.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-client/src/lib.rs)) and spawned panes inherit the server's environment (`handle_openpty` in [`zellij-server/src/os_input_output_unix.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/os_input_output_unix.rs), subject to KDL `env` or the pane's command); later attaching clients do not update pane `TERM`, and missing a controlling PTY does not make this spawn code set `TERM=unknown` (verified `v0.44.0` through `v0.46.1`). A name with a resurrection cache takes the `Resurrect` arm of the same function, which forwards the options. For detached creation, place session options in the layout.

### Runtime reconfigure

`reconfigure(kdl, save_to_disk)` parses the supplied KDL on top of the client's current configuration (`Config::from_kdl` in `zellij-utils/src/kdl/mod.rs`), then applies `Options::merge`, where a supplied key wins and an absent key keeps its live value. No XOR applies. `propagate_configuration_changes` in `zellij-server/src/lib.rs` pushes the result to every tab. With `save_to_disk` false, the configuration file is untouched. Both layout-embedded configuration ([`Layout::from_layout_info_with_config`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/layout.rs), [`Config::from_kdl`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/kdl/mod.rs), `Options::from_kdl`) and runtime `reconfigure` ([`SessionConfiguration::reconfigure_runtime_config`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/lib.rs)) extract known top-level options and ignore unknown top-level keys (`v0.45.1`; unknown nodes or properties inside `layout`, `tab`, or `pane` blocks are not generally ignored).

### Keybinds

- Inside a mode's `bind` block, later duplicate binds overwrite earlier ones before the subsequent `unbind` pass runs ([`Keybinds::bind_keys_in_block`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/kdl/mod.rs), `bind_actions_for_each_key`, `v0.45.1`).
- Unbound keys write through to the focused pane in the base mode and in `Locked` mode; in other modes (such as prefix modes), an unbound key maps to `Action::NoOp` rather than leaving the mode, while stock `default.kdl` binds `Enter` and `Esc` to return to `Normal` ([`Keybinds::default_action_for_mode`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/input/keybinds.rs), [`default.kdl`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/assets/config/default.kdl), `v0.45.1`). `InputMode` (`zellij-utils/src/data.rs`) has no dedicated keyboard text-selection mode.
- From `v0.45.0` (verified `v0.45.0` and `v0.45.1`), focusing a scrolled pane transitions a client from its base (`default_mode`) input mode into `Scroll` mode, and leaving a scrolled pane returns it to `default_mode`, without overriding arbitrary prefix modes (`Screen::switch_active_tab` and [`Screen::sync_scroll_mode_on_focus`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs)); `v0.45.1` (commit [`748a6fa9`](https://github.com/zellij-org/zellij/commit/748a6fa9)) honours `scroll_mode_sync false` to opt out.

### Mouse handling

The client enables mouse reporting from `mouse_mode`, converts terminal mouse events, and forwards them to the server as `Action::MouseEvent` (`zellij-client/src/input_handler.rs`). Input-mode handling sits on the keyboard path only, so locked mode still forwards mouse events.

On the server, `determine_mouse_action` in `zellij-server/src/tab/mouse_handler.rs` decides a plain left press on an inactive pane:

| `mouse_click_through` | `focus_follows_mouse` | Result |
| --- | --- | --- |
| `true` | `false` | `FocusPaneAndClickThrough`: the pane takes focus and the application receives the click |
| any other combination | | The press only focuses the pane; a second click reaches the application |

`advanced_mouse_actions` gates the hover, grouping, and resize branches and has no effect on click-through.

Wheel input tries the application's mouse report first: [`MouseHandler::handle_scrollwheel_up` and `handle_scrollwheel_down`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mouse_handler.rs#L1685-L1748) forward one report when the pane has mouse tracking enabled, including on the main screen. Without tracking, an alternate-screen pane receives arrow keys; otherwise Zellij scrolls its own scrollback. With SGR encoding, [`Grid::mouse_scroll_up_signal` and `mouse_scroll_down_signal`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/grid.rs#L4211-L4253) emit `ESC[<64;C;RM` and `ESC[<65;C;RM`, with one-based pane-relative coordinates. The [`determine_mouse_action`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/tab/mouse_handler.rs#L1356-L1424) value `lines: 3` affects the fallback, not the report count. Ctrl+wheel resizes panes, or does nothing with `mouse_scroll_resize=false`. Alt+wheel over the tracking pane selected for mouse passthrough is forwarded with SGR button codes 72/73 ([modifier encoding](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/grid.rs#L3978-L4045)); outside that passthrough case it navigates prompts when `advanced_mouse_actions` is enabled, otherwise does nothing.

### Client keyboard input (0.46+)

From Zellij 0.46.0 onward ([PR #5655](https://github.com/zellij-org/zellij/pull/5655), verified against tag [`v0.46.1`](https://github.com/zellij-org/zellij/tree/v0.46.1)), `zellij-client` promotes a buffered lone Esc from the 50 ms `LONE_ESC_FLUSH_INTERVAL` to the 1000 ms `PARTIAL_REPLY_FLUSH_GUARD` while `awaiting_replies()` is true, which stays active for an unanswered terminal-query batch until `UNANSWERED_BATCH_EXPIRY` (5 s). Through 0.45.1 `awaiting_replies` is absent, so a lone Esc flushes at the 50 ms tick. On 0.46+, a key written during that 1 s hold is joined to the held Esc, so a test driver over an unanswering PTY must answer the client's terminal queries or wait for the mode change after a lone Esc before writing the next key. Sources: [`zellij-client/src/stdin_handler.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/stdin_handler.rs), [`zellij-client/src/stdin_ansi_parser.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/stdin_ansi_parser.rs).

### Synchronized output

Application mode 2026 holds pane rendering between `lock_renders` (`ESC[?2026h`) and `unlock_renders` (`ESC[?2026l`) in [`Grid::csi_dispatch` / `Grid::render`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L6003-L6119). Through 0.45.1 it had no timeout; at 0.46.1 `SYNCHRONIZED_UPDATE_CAP` caps a lock at 150 ms ([`Grid::render`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L2310-L2319), [`SYNCHRONIZED_UPDATE_CAP`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L1161)), and `CSI ?2026$p` is answered locally with `\x1b[?2026;2$y`. Mode 2026 is a pane paint lock, not a parsing pause: [`TerminalPane::handle_pty_bytes`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/terminal_pane.rs#L235-L341) flushes preceding cell bytes through VTE before executing each captured kitty APC in ingestion order.

### Kitty graphics protocol

Zellij terminates the kitty graphics protocol inside the server instead of passing APC sequences through (`zellij-server/src/panes/kitty_graphics/`). It base64-decodes payloads and, when asked, decompresses them. It decodes PNG input to RGBA and holds images in a session-wide 320 MiB LRU store, and it assigns its own image ids on the host terminal while keeping pane image ids local to each pane's active buffer ([`KittyGrid`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L121-L132)). When a pane becomes invisible, including a collapsed member of a stack, Zellij removes its placements from the host terminal (`a=d,q=2,d=i,i=...,p=...` in [`serialize_kitty_frame`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/output/mod.rs#L1334-L1352)) and places them again when the pane returns; the decoded image stays in the store.

Placement is cursor-addressed (verified against tag [`v0.46.1`](https://github.com/zellij-org/zellij/tree/v0.46.1)):

| Accepted | Rejected |
| --- | --- |
| Transmit (`a=t`), transmit-and-place (`a=T`), place (`a=p`), delete (`a=d`), and query (`a=q`), with cell spans (`c`, `r`), source crop (`x`, `y`, `w`, `h`), pixel offsets (`X`, `Y`), z-index (`z`), quiet level (`q`), and cursor-motion suppression (`C=1`) | Unicode placeholders (`U=1`, or any nonzero `U`, rejected with `ENOTSUPPORTED:unicode placeholders are not supported` in [`parse_control_data`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/parser.rs#L495-L506)), animation actions (`a=f`, `a=a`, `a=c`), and shared-memory transport (`t=s`) |

Limits: one unchunked APC is capped at 1 MiB, a decoded image at 100 MiB (`MAX_DECODED_BYTES`), and either image axis at 10,000 pixels (`MAX_DIMENSION`).

Placement, delete, crop, and clear semantics at 0.46.1:

- **Cursor suppression (`C=1`).** `C=1` sets `suppress_cursor_movement` ([`parse_control_data`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/parser.rs#L480-L488)) and skips [`advance_cursor_after_kitty_placement`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L4541-L4545), so the cursor stays put and a bottom-row placement does not scroll the viewport.
- **Same nonzero `(i, p)` replaces in place.** Placing with a nonzero `i` and nonzero `p` removes the prior matching placement via `remove_placement_ref` and reuses its internal UID ([`KittyGrid::place`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L396-L424)). Omitted or zero `p` adds a new placement instead of replacing.
- **Retransmit drops prior placements.** `a=t` and `a=T` both call [`KittyGrid::transmit`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L195-L245), which removes and frees every existing placement of a mapped nonzero pane image id and frees the old store entry before storing the new image. `a=T` then creates one fresh placement; `a=t` creates none.
- **Source crop (`x`/`y`/`w`/`h`) with `c`/`r`.** Both key groups parse independently ([`parse_control_data`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/parser.rs#L427-L456)). Zero `w` or `h` selects the remainder of the image on that axis, and an out-of-bounds `x` or `y` fails with `EINVAL`. When both `c` and `r` are nonzero, Zellij crops first (`crop_rgba`) and scales the cropped rectangle (`scale_rgba`) to `c * cell.width` by `r * cell.height` pixels ([`KittyGrid::place`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L286-L389)).
- **Delete specifiers and scope (`d=i` vs `d=a`).** All specifiers (`a/A`, `i/I`, `n/N`, `c/C`, `p/P`, `q/Q`, `x/X`, `y/Y`, `z/Z`, `r/R`) are scoped to the current pane's active buffer ([`KittyGrid::delete`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L442-L606)). `d=i,i=N[,p=P]` deletes matching placements (including offscreen ones) while keeping image data (`remove_placement_ref`), and `d=I` also frees the stored image via `store.free` when no placement of that id survives (including transmitted-only images). `d=a` (the default when `d` is omitted) and `d=A` delete only placements intersecting the pane's current viewport, not scrollback placements.
- **Which commands clear placements (and text overwrite does not).** Ordinary text overwritten onto cells an image covers does not remove the placement ([`kitty_placement_survives_text_overwrite_and_erase`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/unit/grid_tests.rs#L7389-L7409)). Placements are cleared by `CSI 2 J` (`clear_visible_placements`, keeping placements completely above the viewport in scrollback), `CSI 3 J` (`clear_all_placements`, clearing all placements in the active buffer), `RIS` (`ESC c`, `reset_terminal_state`, clearing both active and saved screen placements and resetting `KittyGrid`), and `DEC 1049` alternate-screen entry and exit (swapping in an empty `KittyGrid` on entry and clearing alternate placements before restoring primary on exit) ([`Grid::csi_dispatch`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L5958-L6035), [`Grid::csi_dispatch` 1049h](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L6147-L6160), [`Grid::reset_terminal_state`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L3258-L3298)). Both [`clear_visible_placements` and `clear_all_placements`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L929-L958) call [`KittyImageStore::free`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/store.rs#L138-L149) rather than `remove_placement_ref`, so clearing every placement of an image drops its refcount to zero and removes the image data from `KittyImageStore` (a subsequent `a=p` without `a=t` fails with `ENOENT:unknown image id` in [`KittyGrid::resolve_display_target`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L246-L268)).
- **Session-wide store and refcount-0 eviction.** One [`KittyImageStore`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/store.rs#L36-L49) lives on [`Screen::kitty_image_store`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L2074) and is shared across every tab and pane in the session with a 320 MiB default quota ([`DEFAULT_KITTY_STORE_QUOTA_BYTES`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/store.rs#L9), `335_544_320` bytes). When storing a new image or scaled variant would exceed that quota, [`KittyImageStore::evict_to_fit`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/store.rs#L267-L280) drops entries whose `refcount == 0` in least-recently-used order (`lru_stamp`) while leaving entries with active placements intact. Images transmitted without a placement (`a=t`) or whose last placement was removed with `d=i` (`remove_placement_ref`) sit at `refcount == 0` and can be evicted when any pane in the session fills the store, so a later `a=p` without `a=t` fails with `ENOENT:unknown image id` in [`KittyGrid::resolve_display_target`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/grid_state.rs#L265-L267).
- **Client capability reporting and optimistic pane `a=q` answers.** Native clients emit [`build_startup_query_string`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/stdin_handler.rs#L409-L436) on stdin startup, probing `a=q,i=31` (graphics) and `a=q,i=32` (zlib) ahead of a trailing Primary DA barrier (`ESC[c`) that resolves unanswered probes to `false` ([`StdinAnsiParser::extract_kitty_probe_reply`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/stdin_ansi_parser.rs#L812-L858), [DA fallback](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/stdin_ansi_parser.rs#L630-L642)); structured web clients declare `supported: true` on connect ([`structured_client_declarations`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-client/src/web_client/server_listener.rs#L342-L348)). On each report or client detach, [`Screen::kitty_host_support_aggregate`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L3546-L3566) computes whether any reporting client supports graphics and pushes the cached enum to tabs; when the capability map is empty (before any client reports or after the last reporting client detaches) it returns `None` and leaves cached state unchanged, and a fresh [`Grid::new`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L1413-L1414) defaults to `KittyHostSupport::Supported`. A pane's own `a=q` is answered locally from that cached enum (`i=<id>;OK` when supported, `ENOTSUPPORTED:kitty graphics not supported by host terminal` when unsupported, silence when `support_kitty_graphics_protocol` is disabled; `q=1` suppresses `OK` and `q=2` suppresses both in [`replies.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/kitty_graphics/replies.rs#L18-L50)), so an early or post-detach query reads `OK` optimistically. From inside a pane, silence cannot be told apart from an older server or a lost reply. An attaching client receives stored images only on a render after its capability report arrives, and `SetKittyGraphicsSupport` does not itself force a redraw ([`screen_thread_main`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L13127-L13133), [`Output::serialize`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/output/mod.rs#L2350-L2385)).
- **Unknown cell size and pixel winsize resize.** Placement fails with `ENOTSUPPORTED:cell size unknown` while the shared `character_cell_size` is `None` ([`Grid::execute_kitty_command`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/panes/grid.rs#L4509-L4523); `a=T` still stores the image before this check). [`Screen::update_pixel_dimensions`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L3472-L3495) updates cell pixels from a client's `CSI 16 t` cell-size report or derives them from `CSI 14 t` text-area pixels divided by the client's cols and rows. When the effective cell size changes, [`Screen::resize_pty_all_panes`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L3497-L3503) ([call site](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs#L13111-L13117)) reissues PTY resizes for all panes with their existing program cols/rows and pixel widths/heights ([`resize_pty`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/tab/mod.rs#L122-L146)), calling `TIOCSWINSZ` on Unix ([`set_terminal_size_using_fd`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/os_input_output_unix.rs#L131-L145); Windows ConPTY ignores pixel arguments).

### Plugin aliases

```kdl
plugins {
    tab-bar location="zellij:tab-bar"
    filepicker location="zellij:strider" {
        cwd "/"
    }
}
```

An alias name works anywhere a plugin URL does: layouts, the CLI, keybinds, and pipes. The shipped aliases are `tab-bar`, `status-bar`, `compact-bar`, `strider`, and `session-manager`, plus two reconfigured copies of the same wasm: `welcome-screen` (session-manager with `welcome_screen true`) and `filepicker` (strider with `cwd "/"`). An alias that sets `cwd` also receives `caller_cwd`, the focused pane's cwd, in its configuration. Plugin URLs use the `zellij:` scheme for built-ins (`zellij:compact-bar`), and `file:` or `http(s):` otherwise.

## Layout KDL

A layout's root node is `layout`, with children `pane`, `tab`, `pane_template`, `tab_template`, `default_tab_template`, `new_tab_template`, `floating_panes`, swap layout nodes, and a global `cwd`. A layout applies when a session is born, and afterwards only through `new-tab --layout`, `override-layout`, or a plugin's layout commands. `zellij setup --dump-layout default` prints the built-in layout.

**`pane`** is a leaf or a container. Its attributes are `split_direction "vertical"|"horizontal"` (containers; default horizontal), `size "30%"` or a fixed integer, `borderless`, `focus`, `name`, `cwd`, `command` with `args "a" "b"` (args only in child braces), `close_on_exit`, `start_suspended`, `edit "file"`, `plugin location="zellij:..."` or `plugin { location "zellij:..." }` (`location` is accepted as a property or child node in [`KdlLayoutParser::parse_plugin_block`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/kdl/kdl_layout_parser.rs), `v0.45.1`; a single-line block such as `pane { plugin location="..."; }` requires a `;` or newline node terminator, `kdl_layout_error` in [`zellij-utils/src/kdl/mod.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/kdl/mod.rs)), `stacked` and `expanded`, and `default_fg` and `default_bg`. Upstream docs call fixed sizes unstable; a fixed tiled dimension blocks ordinary manual resizing on that axis (including when resizing a neighbour would change it, returning `CantResizeFixedPanes` in [`TiledPaneGrid::can_change_pane_size`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/tiled_pane_grid.rs)), while standard tiled percentage resizes request `RESIZE_PERCENT = 5.0` percentage points and retry at 10% if the pane's size stays the same ([`TiledPanes::resize_pane_with_id`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/panes/tiled_panes/mod.rs), `v0.45.1`). Neither `action new-pane` ([`CliAction::NewPane`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/cli.rs)) nor tiled or floating layout pane allowlists (`is_a_valid_pane_property`, `is_a_valid_floating_pane_property` in [`kdl_layout_parser.rs`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/kdl/kdl_layout_parser.rs)) accept a per-pane environment field (verified at `v0.45.1` and `v0.46.1`; `env` is configuration-level only in [`EnvironmentVariables::from_kdl`](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-utils/src/kdl/mod.rs)). Detached sessions start with [placeholder geometry](#events). A fixed pane size that exceeds that geometry fails `attach --create-background` (observed on 0.44.3).

**`tab`** takes `name`, `focus` (on one tab), `split_direction`, `cwd`, `hide_floating_panes`, and child panes. From Zellij 0.46.0 onward, `Screen::apply_layout` checks `recently_disconnected_clients` and skips adding the disconnected `--create-background` bootstrap client to `active_tab_ids`, so `tab focus=true` on a non-leading tab never updates `global_last_active_tab_id` (which remains `0`, keyed by stable `tab_id` rather than visual `position`); the first real attach therefore lands on `tab_id = 0` regardless of `focus=true` or later `move-tab` reorders (verified against [`v0.46.1/zellij-server/src/screen.rs`](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-server/src/screen.rs)). `action move-tab <left|right> --tab-id <id>` works with zero attached clients, updates `tab.position` without changing `tab_id` or `global_last_active_tab_id`, and rotates a position-0 tab to the rightmost position on `left`.

**Templates.** `pane_template name="..."` and `tab_template name="..."` mark their insertion point with a `children` node, and a consumer invokes a template by using its name as a node. A template with a `command` accepts `args` and `cwd` from the consumer. `default_tab_template` shapes the initial tabs and every later tab, and replaces Zellij's built-in template, so the tab bar and status bar disappear unless the template adds them. `new_tab_template` shapes only tabs opened after session creation. Two constructs fail quietly (observed on 0.44.3):

- A `children` node nested inside a split is never filled with a default terminal; the terminal pane has to be written out.
- A layout with a `new_tab_template` and no `tab` node kills a session created with `--create-background`.

**`floating_panes`** holds child panes with `x`, `y`, `width`, and `height`, each fixed or a percentage. A tab's or the global `cwd` applies to floating panes as it does to tiled ones.

**cwd composition.** Relative paths chain from pane to tab to global `cwd` to the invocation directory (`/hi` plus `there` plus `friend` gives `/hi/there/friend`), and an absolute pane `cwd` overrides every parent.

**Outer-terminal title.** The server sets the host terminal's title (OSC 0) from the focused pane as `<session> | <pane title>`, dropping the separator when the title is empty (`make_terminal_title` in `zellij-utils/src/shared.rs`, `TerminalPane::render_terminal_title` in `zellij-server/src/panes/terminal_pane.rs`). A non-empty pane name, from a layout `name` or `new-pane --name`, wins over the title the application sets with OSC 0, 1, or 2; only an unnamed pane shows the application's title.

**Swap layouts** (`*.swap.kdl`, or `swap_tiled_layout` and `swap_floating_layout` nodes) drive the `auto_layout` flow and `next-swap-layout` and `previous-swap-layout`. Behaviours observed on 0.44.3:

| Situation | Behaviour |
| --- | --- |
| `max_panes` budget in a swap template | Plugin panes count and take slots like terminals, so a template without a plugin slot re-tiles a status bar into the work area at full size |
| Underfilled explicit slots | Panes fill slots in order and the tier renders fewer rows instead of failing |
| No-direction `NewPane` without `stacked_resize` | Targets the pane with the largest weighted area (`rows × 4 × cols`), which can be a full-height fixed side pane |
| No-direction `NewPane` with `stacked_resize` | Splits the focused pane; closing it returns the space to that sibling |
| No-direction open after a manual resize | Keeps the user's proportions where the split allows |
| A new pane in a `children` stack | Appends at the end of the stack and keeps focus, whatever was focused before |
| An unbounded swap `tab` with a `children` work area | Applies at any pane count and re-applies after a manual resize |
| A root `swap_tiled_layout` with a `new_tab_template` | Coexists only when no `default_tab_template` is present |
| `default_tab_template` with a root swap layout | Requires a `children` node in the template |

## Session serialization and resurrection

With `session_serialization` on (the default), Zellij saves a KDL layout that `--layout` can read. The path is `<zellij-cache-dir>/contract_version_<n>/session_info/<key>/`, where `<key>` is the session name through 0.45.1 and the 12-character session ID from 0.46.0 onward ([session IDs](#session-ids-and-the-session-index-046), [cache paths](https://github.com/zellij-org/zellij/blob/v0.46.1/zellij-utils/src/consts.rs#L39-L58), [cache directory](#permissions)). The serializer writes the layout plus each pane's discovered command (`$RESURRECT_COMMAND`, which `post_command_discovery_hook` rewrites: its STDOUT replaces the discovered command), and optionally the viewport (`serialize_pane_viewport`) and scrollback (`scrollback_lines_to_serialize`).

Serialization and the disk write use separate [timers](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/background_jobs.rs#L122-L124):

| Timer | Interval | Work | Switched off by |
| --- | --- | --- | --- |
| Serialization | `serialization_interval` seconds; source default 60 (`DEFAULT_SERIALIZATION_INTERVAL`) | Discovers each pane's command and cwd and serializes the layout in memory | `session_serialization false` |
| Session metadata | 1 second (`SESSION_METADATA_WRITE_INTERVAL_MS`) | Writes the session info and the latest serialized layout files, each only when its content changed | `disable_session_metadata true` |

The website's resurrection page says sessions serialize every second; the source default is 60 seconds. Because the metadata timer is what writes the serialized layout to disk, `disable_session_metadata true` with serialization on writes the layout to disk only on explicit saves: `action save-session` and the plugin `save_session()` serialize and write immediately. Neither option stops the one-second activity probe that emits `CwdChanged` and `CommandChanged` (see [Events](#events)).

A dead serialized session lists as `EXITED - attach to resurrect`. Attaching recreates its layout with every command pane held at a `Press ENTER to run...` banner (`PaneInfo.is_held`), and `attach -f/--force-run-commands` runs them at once instead. `kill-session` keeps the serialized state. `delete-session` and `delete-all-sessions` remove it. `session_serialization false` stops [automatic serialization](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/screen.rs#L11405-L11415). It does not remove existing cache files or disable [explicit saves](https://github.com/zellij-org/zellij/blob/v0.45.1/zellij-server/src/pty.rs#L795-L816).

`attach` reads the target session's resurrection layout before it checks whether the session is live (`resurrection_layout(&s)` ahead of the live and exists match in `src/commands.rs`), and exits with status 2 when that parse fails. A corrupt serialized layout therefore blocks attaching to a healthy live session until the cache entry is removed.
