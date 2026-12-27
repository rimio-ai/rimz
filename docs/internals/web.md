# Web access

RimZ serves its rooms to a browser through a writable daemon and a broadcast daemon. The writable gate reaches every live Zellij and tmux RimZ room behind named Basic-auth tokens or trusted-header authentication, forwarding to a private ttyd listener. The broadcast daemon has no authentication, drops browser input, and reaches only rooms on its allowlist. Both public listeners bind loopback by default.

ttyd owns the HTTP and WebSocket transport and the xterm.js page. RimZ owns everything around it: validating the room a URL names, the attach argv, the token store, the always-on writable authorization gate, the generated browser page, the daemon records, and remote SSH forwarding. A browser client is one more multiplexer client: the store, hooks, and waits see nothing different, the sidebar differs only in its tmux pixel-capability probe (`crates/rimz/src/sidebar_pane/pixel/probe.rs::rendering_clients_allowed`), and RimZ proxies no pane I/O.

The [web guide](../guide/web.md) shows what a user sees, and the [web CLI reference](../reference/cli/web.md) lists the commands and flags.

## Source map

Outside `crates/rimz/src/web/`, the session picker shared by `rimz sessions` and browser sessions lives in `crates/rimz/src/cli/sessions/picker.rs::run`, local relay port selection in `crates/rimz/src/remote/web.rs::bind_local_relay`, and remote tunnel supervision in `crates/rimz/src/cli/remote/web.rs::WebRounds`.

## Daemon

Both daemons pass `-P 3600` (`crates/rimz/src/web/ttyd.rs::spawn_spec`), and the ping interval is long on purpose. ttyd hands libwebsockets a hang-up deadline of the interval plus 7 seconds, and a browser that has stopped draining a saturated stream can miss its pong. At ttyd's 5-second default (10-second hang-up), a busy terminal closes and silently reattaches. ttyd has no special case for `-P 0`: it sets a 0-second ping and a 7-second hang-up, so zero never disables the check (`tsl0922/ttyd@1.7.7:src/server.c::main`).

### Starting

Writable daemon operations hold `web-ttyd.lock` (`crates/rimz/src/web/ttyd.rs::acquire_lock`) so concurrent room starts converge on one process and a credential rotation cannot race stale-record cleanup.

A start publishes its record only after the daemon's public listener accepts a connection (`crates/rimz/src/web/ttyd.rs::start_fresh_locked` for writable, `crates/rimz/src/web/ttyd.rs::start_broadcast_prepared` for broadcast), so a start that times out leaves no record behind.

Every detached process the module starts (both daemons' ttyd, the gate, and the throwaway ttyd that [fetches the stock page](#the-generated-page)) passes through `crates/rimz/src/web/mod.rs::without_ttyd_launch_context` before `crates/rimz/src/web/ttyd.rs::spawn_detached`. That step removes the ambient mux identity and `TTYD_AMBIENT_CONTEXT_ENV` and lets the machine environment through, so a browser attach is not pinned to the room or mux of the pane that started the daemon.

### The record

A record is live only while its pid is a `ttyd` process, its public listener accepts a connection, and its gate, when it has one, is a running `rimz web gate` (`crates/rimz/src/web/ttyd.rs::live_record_locked`). A locked reader that finds otherwise terminates whichever of the two processes still checks out and removes the record, so it does not signal a pid another program has taken over.

An ensure reuses a live record only when it matches the desired listener and `index_key` (`crates/rimz/src/web/ttyd.rs::TtydProcessRecord::matches`) and, for writable, the desired gate policy (`crates/rimz/src/web/ttyd.rs::record_matches`). A missing `launch_context_scrubbed` in either record, or a missing `gate` or `token_auth` in a writable one, reads as a mismatch, which is how an ensure replaces a daemon from a binary that did not write them. An ensure that passes its preflight stops a drifted daemon and starts the desired shape. An upgrade, font change, or ttyd version that changes `index_key` therefore replaces either daemon at the next ensure.

### Who starts and stops them

`rimz start` (`crates/rimz/src/cli/room/mod.rs::prepare_room`) is best-effort when `[web] enabled` is true because browser access is enrichment on a room the user asked to open; an unreadable `config.toml` warns and leaves the room open without starting the browser daemon on defaulted settings. The explicit start commands (`rimz web open`, `share`, `start`, and `restart`, in `crates/rimz/src/cli/web/mod.rs::run`) treat an unreadable `config.toml` (leaving `theme.toml` and `loop.toml` lenient), `[web] enabled`, ttyd resolution, and any `[web]` value their daemon rejects as fatal preconditions. The restart path of `rimz reload` (`crates/rimz/src/web/mod.rs::restart_if_online`) checks liveness before validating `config.toml`, `[web]` settings, and ttyd, and validates them before replacing a live daemon, so an offline daemon ignores a broken `config.toml` or `[web]` setting, an online broadcast daemon with an empty share list stops without validating config, and a rejected restart leaves a live daemon running. A writable error also skips the broadcast restart, since the two run in sequence (both in `restart_if_online` and in `crates/rimz/src/web/mod.rs::restart_daemon`).

## The gate

`rimz web gate` (`crates/rimz/src/web/gate.rs::serve`) is the always-on writable gate for named tokens or trusted headers; it always holds the writable public listener, and ttyd listens only behind it on private loopback. The gate reads the tokens and the upstream credential from the token store once at startup, so no secret appears on its argv (`crates/rimz/src/web/ttyd.rs::gate_spec`). A token change therefore stops a running gate ([tokens](#tokens)).

The peer check (`crates/rimz/src/web/gate.rs::public_peer_allowed`) depends on the auth mode. In Basic mode with an empty `trusted_proxies` list it admits every peer, because the token authenticates the request whatever its source. With a non-empty list, or in trusted-header mode, it maps an IPv4-mapped IPv6 address back to IPv4, accepts loopback and any address inside a same-family allowlist entry, and closes everything else without a response.

Both the public gate and the tunnel relay share `crates/rimz/src/web/gate.rs::accept_loop`, which bounds connections that have not yet sent an authorized request head (`crates/rimz/src/web/gate.rs::UnauthenticatedSlots`) so peers that never authenticate cannot pin unbounded gate threads. Excess peers are closed at accept without spawning a thread, and a connection frees its slot when its first request head is authorized (or earlier if it fails or closes). Each request head must arrive whole within the head deadline (`crates/rimz/src/web/gate.rs::relay_authorized`), measured across every read rather than per read so a peer dripping bytes cannot extend it; the read timeout is cleared once the head finishes, before a body or an upgraded WebSocket is relayed.

Each request head on a connection is checked (`crates/rimz/src/web/gate.rs::rewrite_request_head`), so keep-alive requests are each authenticated on their own until a WebSocket `101` upgrade splices the connection. Loopback peers pass the peer check but still need a token or the configured identity header at the public gate. The gate drops every client `Authorization` header and injects ttyd's Basic upstream credential only after the peer and authentication checks pass, and in trusted-header mode ttyd itself never trusts an identity header (`crates/rimz/src/web/ttyd.rs::spawn_spec` passes `-c` and never `-H`), even though the gate forwards that header with the rest of the head unless it is `Authorization`.

## Attaching a room

A room URL is `<base>/?room=<percent-encoded-session>` (`crates/rimz/src/web/mod.rs::join_session_url`). ttyd only understands `arg`, so the generated page's `crates/rimz/src/web/ttyd/ws_url.js` rewrites same-host `/ws` WebSocket URLs: when the page has `?room=`, the socket carries `?arg=<session>`, and otherwise the page's own query passes through, so a `?arg=` link still works.

`rimz web exec` (`crates/rimz/src/cli/web/mod.rs::exec`) never runs the URL's `arg` value as a command. `crates/rimz/src/web/mod.rs::existing_session_attach_command` accepts a non-empty session only when it has a durable workspace record and is live in one `LiveSessions` probe, and the attach command comes from that backend's `attach_existing_command`.

## The session picker

The picker in `crates/rimz/src/cli/sessions/picker.rs::run` is the same list `rimz sessions` shows in a terminal. The browser runs it in `Mode::Web`, which adds the OSC 7717 room sync, and `Mode::Terminal` emits no browser sequences.

Selecting or creating a room hands the terminal off without leaving the alternate screen or turning off mouse reporting (`crates/rimz/src/tui.rs::TerminalModeGuard::handoff_keep_screen`), runs the attach as a child with inherited stdio, and restores the picker when the child exits. Keeping both closes the gap in which a terminal turns a residual scroll-wheel tick into an arrow key for the attach.

The browser tab follows the picker through private OSC 7717 sequences (percent-encoded `rimz-session=<session>` and `rimz-name=<repo>`, `crates/rimz/src/web/mod.rs::session_sync_osc`). In `Mode::Web`, they are written before each attach and cleared whenever the list takes over. The page's handler (`crates/rimz/src/web/ttyd/client.rs::client_bootstrap`) rewrites the URL's `?room=`, drops any `?arg=`, and sets the tab title to `<repo> · RimZ`, or `RimZ` on the list. A reload or reconnect therefore returns to the current view, and a stale target is cleared as soon as the list opens.

Confirming a path in the new-room view calls detached room birth (`crates/rimz/src/cli/room/mod.rs::ensure_workspace_room_detached`) and attaches the new session as a child. That path skips the ttyd preflight, which only `rimz web open` runs before room birth (`crates/rimz/src/cli/room/mod.rs::preflight_web_engine`), so `rimz sessions` can create a room on a machine without ttyd.

## Sharing a room

The broadcast daemon omits `-W` (`crates/rimz/src/web/ttyd.rs::spawn_spec`), so ttyd drops every browser keystroke; that is the primary input barrier. All allowlist and broadcast process changes hold `web-ttyd-share.lock`.

The share shim, `rimz web exec --share <session>` (`crates/rimz/src/web/mod.rs::share_attach_command`), re-reads the allowlist on every connection that names a session, and requires a workspace record and a live session. Every session rejection, whether the session is missing, empty, unknown, unshared, or dead, returns the same `this room is not shared` error, so a viewer learns nothing about other rooms. The shim never opens the picker (`crates/rimz/src/cli/web/mod.rs::exec`).

A tmux target attaches with `-r` (`crates/rimz/src/mux/tmux/backend.rs::TmuxBackend::attach_readonly_command`), which blocks mux input as a second barrier, and with `-f ignore-size`, which keeps the viewer's size from resizing the room while a client without that flag is attached. Both flags are within RimZ's tmux floor (`crates/rimz/src/mux/tmux.rs::MIN_TMUX_VERSION`), so the shim adds them unconditionally. A Zellij target attaches writable (`crates/rimz/src/mux/zellij/backend.rs::ZellijBackend::attach_readonly_command` delegates to `attach_existing_command`): ttyd's omitted `-W` is the only input barrier, and the viewer's size can affect the session.

Revocation disconnects viewers by restarting or stopping the broadcast process (`crates/rimz/src/web/ttyd.rs::remove_shared_session`, `crates/rimz/src/web/ttyd.rs::remove_all_shared_sessions`). When a shared room is removed, the updated allowlist is written and any live broadcast daemon is stopped before `config.toml`, `[web]` settings, or ttyd are validated for a replacement, so an unreadable `config.toml`, a broken `[web]` config, or a missing ttyd cannot leave viewers connected to a revoked room.

## Tokens

The secret of the writable daemon's upstream user `rimz-upstream` is minted with the token store (`crates/rimz/src/web/ttyd.rs::TokenStore::new`) and rotated by every token create and revoke, including while offline (`crates/rimz/src/web/ttyd.rs::apply_tokens_locked`). ttyd's `/token` endpoint hands that credential to any browser that has signed in, so rotation also invalidates a revoked user's saved upstream credential.

An online token change stops the old daemon before publishing the new token set, then attempts a restart when tokens remain. If restart preflight or startup fails, the change remains saved and the daemon stays stopped, and the command reports a warning. Neither an unreadable `config.toml`, a configuration error, nor a missing ttyd can leave the old gate accepting a revoked token.

An older binary's `web-ttyd-credential.json` becomes the `rimz` token on the first read that finds no `web-tokens.json` (`crates/rimz/src/web/ttyd.rs::read_tokens`). The new store is published before the old file is removed, so a crash between the two steps keeps the password.

## The browser client

With `[web] enabled = false`, `crates/rimz/src/web/ttyd/client.rs::profile` returns only the base ttyd options: no theme, no font, and no generated page. A daemon restarted while web access is disabled therefore serves ttyd's stock page, with neither `pixel_protocol` nor `index_key` in its record.

With `RIMZ_WEB_FONTS_OFFLINE` set to any value, RimZ downloads no browser font (`crates/rimz/src/web/ttyd/client.rs::cached_font_bytes`). It still uses a cached face or a local `font_source`, and skips with a warning a face that is not cached, or a built-in family's face whose cached copy fails its checksum.

### The generated page

ttyd answers only `/`, `/token`, and `/ws`, and `-I` replaces the `/` page without adding a route, so fonts and scripts have to live inside that page (`crates/rimz/src/web/ttyd/client.rs::ensure_custom_index`).

Because the bootstrap script is part of the page cache key (`crates/rimz/src/web/ttyd/client.rs::custom_index_key`), any change to it produces a new page and a new `index_key`, and the next ensure replaces either daemon. A tab left open across that replacement keeps the old page until it reloads.

Every page failure only warns (`crates/rimz/src/web/ttyd/client.rs::apply_custom_index`). If the stock page cannot be fetched, lacks a `</head>` or `</body>` marker (or has `</body>` before `</head>`), or cannot be cached, the daemon starts on ttyd's stock page with neither `pixel_protocol` nor `index_key` in its record. Theme and font failures only warn too.

### What the bootstrap does

The bootstrap script (`crates/rimz/src/web/ttyd/client.rs::client_bootstrap`) reaches into xterm.js private API (`term._core` and its `coreService`, `optionsService`, and `coreMouseService`), so a ttyd release that bundles a different xterm.js can break it. The ttyd version string is part of the page key, so such a release gets a fresh page at the next ensure. Workarounds for xterm.js or browser quirks include:

| Surface | Reason or quirk |
| --- | --- |
| Option chords | `crates/rimz/src/web/ttyd/input_guard.js` sends `ESC <key>` for Option plus a letter or unshifted digit, swallows the following `keypress`, and captures the dead-key composition a chord starts, on xterm's root (`term.element`) rather than its hidden textarea, so it blocks the accent before xterm's textarea listener forwards it. |
| Steady cursor | `client_bootstrap` watches private `optionsService.onOptionChange` to force `cursorBlink` back to false whenever an app turns it on, and briefly holds an overlay at the last cursor cell when an app hides the cursor (`?25l`) so redraws do not flicker it away. |
| Wheel | `client_bootstrap` suppresses xterm's wheel-to-arrow-keys fallback while the alternate screen has no mouse protocol (`mouseTrackingMode === "none"`), preventing residual wheel ticks from turning into arrow keys. |
| Font refresh | After web fonts finish loading, `client_bootstrap` toggles `fontFamily`, clears xterm's texture atlas (`term.clearTextureAtlas()`), refreshes, and refits so Nerd Font glyphs replace cached fallback boxes. |

`client_bootstrap` wraps `term.reset` so the key, wheel, and cursor handling survive a terminal reset.

### Mouse pacing and drag re-arm

tmux can repaint the whole pane for each drag coordinate, and ttyd keeps its output pump running after the browser sends a flow-control pause: its PTY starts with a `paused` flag that resume never clears, so every later pause returns early (`tsl0922/ttyd@1.7.7:src/pty.c::pty_pause`, the same since 1.7.5). A fast drag therefore floods the browser with repaints and the pane-border resize lags far behind the pointer. `crates/rimz/src/web/ttyd/mouse_flow.js` paces motion reports on the WebSocket send path (`crates/rimz/src/web/ttyd/ws_url.js`), keeping only the newest coordinate that arrives between two sends. A button press or release, or any non-mouse input, flushes that coordinate first, so a drag ends exactly where the pointer stopped. Reads from the WebSocket are never delayed.

tmux clears every xterm mouse mode before re-enabling the set it wants whenever a pane changes tracking mode. xterm.js 5.4.0 and 5.5.0 remove their document-level held-drag listeners on `?1002l`, and the following `?1002h` restores the protocol flags without reinstalling the listeners, which only a mousedown does (`xtermjs/xterm.js@5.4.0:src/browser/Terminal.ts::Terminal::bindMouse`). A held drag across such a mode change would otherwise stop reporting.

`installMouseDragRearm` subscribes to `coreMouseService.onProtocolChange` to re-arm a held drag across mode churn and replay a release that landed while xterm's mouseup listener was detached. If the private `coreMouseService` API (or `ownerDocument`) is missing, re-arm installs nothing, and the live test `crates/rimz/tests/integration/backend/web/mod.rs::tmux_mouse_mode_churn_keeps_held_drag_tracking` (`-P live`) fails.

Adding `rimzdebug=1` to the page URL exposes the pacing state and recent decisions at `window.__rimzWeb`.

### The pixel layer

`crates/rimz/src/web/ttyd/pixel_layer.js` renders the sidebar's Kitty graphics in the browser and cuts every Kitty APC out of `term.write`, so xterm never parses one. The sidebar does not resend an unchanged image merely because it stays on screen ([pets.md → sending images](./sidebar/pets.md#sending-images)), so an evicted image can stay blank. The layer keeps `images` and `placements` maps, and a full one therefore evicts the entry least recently sent or drawn, never one in the latest drawn scene while another remains (`evictLeastRecentlyDrawn`).

Each placeholder cell (U+10EEEE plus the row and column combining marks) is wrapped in SGR 8 and 28 as it enters xterm (`suppressPlaceholderGlyphs`). xterm keeps the full cluster and the RGB image id in its buffer, while its WebGL renderer paints the cell's real background instead of a fallback glyph, and a DPR-scaled canvas above the screen draws each decoded image clipped to the cells of its placement.

In a tmux session, the sidebar counts its clients as pixel-capable when its last successful client probe found every rendering client qualifying (`crates/rimz/src/sidebar_pane/pixel/probe.rs::rendering_clients_allowed`). A browser client qualifies when it descends (within four parent hops) from a live `ttyd` whose record carries the current `TTYD_PIXEL_PROTOCOL` (`crates/rimz/src/web/mod.rs::pixel_ttyd_pids`). The full rule is the `kitty_clients` row in [pets.md](./sidebar/pets.md#capability-probes). A daemon on the stock page has no `pixel_protocol`, so its browser clients do not qualify. In a Zellij room, `pixel_layer.js` answers no kitty `a=q` probe and consumes only virtual placements (`U=1`), so Zellij classifies the browser client as graphics-incapable and forwards it no kitty graphics; while a kitty-capable terminal client is also attached to the same Zellij room, the sidebar draws cursor-addressed placements over blank cells ([pets.md → cursor-addressed placements](./sidebar/pets.md#pixel-tier)), so the co-viewing browser client sees blank cells where context meters, budget bars, and provider logos sit.

## Remote rooms

`rimz remote connect <target> --web` opens a remote room in a local browser. [remote.md](./remote.md#web-tunnels) owns the supervision rounds, and this section owns the tunnel target, the local auth relay, and its boundary.

`crates/rimz/src/web/mod.rs::WebOpenPayload::tunnel` selects `tunnel_port` (ttyd's private loopback `gate.upstream_port`) and the private upstream credential, so the SSH forward lands on ttyd's Basic-authenticated loopback listener and not on the public gate. A payload that omits `tunnel_port` falls back to `port`.

`crates/rimz/src/remote/web.rs::bind_local_relay` returns the chosen local listener still bound and `crates/rimz/src/web/gate.rs::TunnelRelay::spawn` takes it, so no other process can take the port between selection and use. `TunnelRelay::spawn` shares `accept_loop` with the public gate: it accepts only loopback peers (`peer_allowed` with an empty allowlist), applies the gate's [head limits](#the-gate) and unauthenticated-connection cap, drops any `Authorization` header from the browser, and injects the returned Basic credential on every request before forwarding it to the SSH forward. Safari needs this: it sends the WebSocket upgrade without the cached Basic credential, and ttyd authenticates the upgrade (`crates/rimz/src/web/gate/tests.rs::safari_websocket_without_authorization_is_injected_and_spliced` pins the shape). The user never sees a password prompt, and no second SSH call is needed to fetch a token.

The relay listener stays bound across supervised recovery rounds (`crates/rimz/src/cli/remote/web.rs::WebRounds::run`). A recovery round repeats remote prep, so it can rebirth the room, restart the daemon, or pick up a changed port or credential. Once its fresh SSH forward is up, it calls `crates/rimz/src/web/gate.rs::TunnelRelay::retarget` to swap the relay's upstream port and credential together for subsequent connections. The local URL stays the same for the whole connection.

## Security boundaries

A writable browser session is shell access as the serving user. The defaults (`crates/rimz/src/config/web.rs::WebPrefs::default`) keep it on loopback behind Basic auth, and a deployment that exposes it puts HTTPS and rate limiting in a reverse proxy in front.

- The writable ttyd always requires the separate upstream credential (`crates/rimz/src/web/ttyd.rs::start_fresh_locked`). The [gate](#the-gate) authenticates named tokens or a proxy's identity header, then presents the upstream credential to ttyd itself. No peer address, loopback included, skips that authentication (`crates/rimz/src/web/gate.rs::rewrite_request_head`).
- Both daemons pass ttyd `-O` (`crates/rimz/src/web/ttyd.rs::spawn_spec`), which refuses a WebSocket opened from a page of a different origin (`ttyd --help`, 1.7.7).
- The remote tunnel relay (`crates/rimz/src/web/gate.rs::TunnelRelay::spawn`) accepts unauthenticated requests on local loopback and presents the remote credential. That matches the trust boundary of a raw `ssh -L`: any local process that can reach the client's loopback port can use it, so shared hosts need user isolation.
- Secrets stay out of URLs (`crates/rimz/src/web/mod.rs::join_session_url`), store events, workspace records, and logs. Human-facing passwords appear only in `token create` and `token show` (`crates/rimz/src/cli/web/mod.rs::token`), and `open` in Basic mode points at `token show` (`crates/rimz/src/cli/web/mod.rs::open`). Only `open --json` includes the private upstream pair for the remote relay (`crates/rimz/src/web/mod.rs::WebOpenPayload`). URL, status, share, and token-list payloads contain no secrets. The remote tunnel holds its credential in memory and does not print it, with one exception: a prep reply that does not deserialize as a `WebOpenPayload` is quoted unredacted in the error, up to its first 300 bytes (when those are valid UTF-8) (`crates/rimz/src/cli/remote/web.rs::remote_output_context`).
- The broadcast listener has no authentication by design. Its allowlist limits which rooms are served, not who watches: anyone who reaches `share_port` can read every allowlisted room. RimZ warns each time it ensures or restarts the broadcast daemon on a non-loopback interface (`crates/rimz/src/web/ttyd.rs::running_broadcast`), and a public deployment puts HTTPS, viewer authentication, and network filtering in front of `share_port`.
- `[web]` (`crates/rimz/src/config/web.rs::WebPrefs`) is per-machine (`crates/rimz/src/config.rs::MachineConfig`) and stays outside the project trust hash (`crates/rimz/src/config/project_file.rs::ProjectFile`) because no field executes a command.
