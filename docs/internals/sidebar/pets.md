# Pets

A pet is an animated sprite on the sidebar's [provider dashboard](../../interface/sidebar.md#the-provider-dashboard) that acts out what the selected card is doing. It is opt-in: `[theme.pets] enabled` is off by default, and the default `pet` is `rocky` (`crates/rimz/src/config/pets.rs::PetsConfig`).

The pets module owns everything expensive, and the renderer owns nothing but a copy. [`sidebar_pane/pets/`](../../../crates/rimz/src/sidebar_pane/pets/) does the network fetches, disk cache, WebP and PNG decode, frame slicing, cell-art conversion, track selection, and captions. The renderer receives one `PetView` (an optional body, an optional caption, and an optional frame interval) and copies it into the ratatui buffer like any other widget, so no draw path blocks on I/O.

The kitty graphics transport the pixel tier uses lives beside it in [`sidebar_pane/pixel/`](../../../crates/rimz/src/sidebar_pane/pixel/mod.rs), and the pixel context meter, the budget bars and the provider logos share it. This page owns all of them. User-facing setup is the [pets guide](../../guide/pets.md).

## Module map

| module | job |
| --- | --- |
| [`pets/mod.rs`](../../../crates/rimz/src/sidebar_pane/pets/mod.rs) | `PetAssets` and its load state machine, `PetView`, tier resolution, dashboard footprints, and per-frame track selection |
| [`pets/catalog.rs`](../../../crates/rimz/src/sidebar_pane/pets/catalog.rs) | the built-in pet ids and the sheet geometry every source must match |
| [`pets/asset.rs`](../../../crates/rimz/src/sidebar_pane/pets/asset.rs) | selector resolution, HTTPS fetches, the per-machine cache, local and petdex reads, offline mode, and eviction |
| [`pets/frames.rs`](../../../crates/rimz/src/sidebar_pane/pets/frames.rs) | sheet decode, geometry validation, and slicing into 72 RGBA frames |
| [`pets/cellart.rs`](../../../crates/rimz/src/sidebar_pane/pets/cellart.rs) | sextant downsampling from RGBA into terminal cells, and the cell-aspect readers |
| [`pets/model.rs`](../../../crates/rimz/src/sidebar_pane/pets/model.rs) | pet actions, animation tracks, composed tracks, and per-track cadence |
| [`pets/voice.rs`](../../../crates/rimz/src/sidebar_pane/pets/voice.rs) | canned captions, keyed by action transition |
| [`pets/painter.rs`](../../../crates/rimz/src/sidebar_pane/pets/painter.rs) | `PixelPainter`: one pane's sprite residency over the shared sheet's PNGs |
| [`pets/preview.rs`](../../../crates/rimz/src/sidebar_pane/pets/preview.rs) | idle-sprite previews in both tiers, for `rimz list-pets` and the setup pet question |
| [`pixel/mod.rs`](../../../crates/rimz/src/sidebar_pane/pixel/mod.rs) | the shared kitty graphics transport: escape encoding, tmux passthrough, slot leases and image ids, `PlacementMode`, placeholders (`ImageResidency`), and Zellij cursor-addressed placement (`CursorResidency`, `observe_placeholder_spans`, `occlude_placements`) |
| [`pixel/permit.rs`](../../../crates/rimz/src/sidebar_pane/pixel/permit.rs) | `ImagePermit`, the host's leave to take a slot and write graphics, alone in its file so no other module can construct it |
| [`pixel/probe.rs`](../../../crates/rimz/src/sidebar_pane/pixel/probe.rs) | terminal and tmux capability probes, passthrough escalation, and the Zellij `KITTY_GRAPHICS_QUERY` / `probe_zellij_kitty` definitions |
| [`pixel/meter.rs`](../../../crates/rimz/src/sidebar_pane/pixel/meter.rs) | the pixel context meter: rasters, id interning, and its own residency |
| [`pixel/logo.rs`](../../../crates/rimz/src/sidebar_pane/pixel/logo.rs) | provider logos: the off-lock SVG raster worker, the logo id table, and its own residency ([provider logos](#provider-logos)) |
| [`pixel/pacing.rs`](../../../crates/rimz/src/sidebar_pane/pixel/pacing.rs), [`pixel/tty.rs`](../../../crates/rimz/src/sidebar_pane/pixel/tty.rs) | the acknowledgement pacer for multi-image output through tmux, over a raw read of the controlling terminal's kitty graphics replies |
| [`render/sections/pets.rs`](../../../crates/rimz/src/sidebar_pane/render/sections/pets.rs) | the renderer side: draws a `PetView` body and caption into the dashboard |
| [`app/paint.rs`](../../../crates/rimz/src/sidebar_pane/app/paint.rs) | `FramePainter`: one pane's view refresh, pixel session, and frame composition |

## One frame

A pane paints a pet in two calls on `FramePainter` in [`app/paint.rs`](../../../crates/rimz/src/sidebar_pane/app/paint.rs). `refresh_view` builds the `PetView` from clones of the snapshot and of the pane's `ViewState` (selection, cyclic phase, and frame time), taken under the view lock and used outside it. `compose_frame` then composes the frame under the lock, and the caller writes the returned `BufferedFrame` after it releases the lock. A hidden pane's mirror paint (`LoopState::paint_hidden_mirror_if_due`) runs the same two calls on a cloned view outside the lock.

`refresh_view` runs these steps:

1. `render::selected_pet_action` reduces the selected row to one of seven `PetAction` values ([From card state to animation](#from-card-state-to-animation)).
2. `effective_render_tier` folds the configured mode, the probed capabilities, and this frame's paintability into `Pixel` or `Cell` ([Render tiers](#render-tiers)). A routed frame that holds the host's image permit and in which a pixel surface resolves then takes a [pixel slot](#image-ids-and-slots) if the pane holds none; a mirror, a routed frame without a permit, or a frame whose take was denied, gets no image ids and draws a `Pixel` tier as `PetBody::Blank`.
3. The tier becomes the body tier only when `render::pets_on_dashboard` holds (pets enabled, no alert covering the dashboard) and the theme allows a body. `NO_COLOR` suppresses the body (`Theme::pet_body_enabled`), and the caption then carries the state alone.
4. While pets are enabled, `PetAssets::observe_unread_rows` diffs the unread row ids (`render::unread_pet_row_ids`) against the previous frame and reports whether any row became unread.
5. `PetAssets::view` polls the loader, starts a load if the pet or its preparation changed, picks the track, samples a sprite index, and returns the `PetView`.
6. When pets are off or the tier is not `Pixel`, `PixelPainter::release_process_payload` forgets what the pane transmitted, so the next composition deletes its resident images.

`compose_frame` stages the frame in `PaneBackend` in a fixed order. It transmits any pet sprite the frame needs, then lets ratatui write its cell diff, then transmits the context meter's images, whose rasters are known only after that draw. A sprite therefore always precedes the first cell that references its image id. Graphics participate in the renderer's [synchronized-output policy](./sidebar.md#synchronized-output).

`PetView::frame_interval` tells the pane when to wake next. While an asset loads it is the animation grid (`sidebar::timing::animation_frame`). While a body animates it is the active track's frame duration. It is `None` when the pet is static or has no body. `render::animation_interval` takes it whenever the pet is on the dashboard and no earlier rule (scroll easing, help, a scrollbar fade, visible delegation motion, a fast animation cadence) has already chosen the animation grid. While a cost figure is rolling, it takes the shorter of the pet interval and the money grid.

## On the dashboard

Enabling pets puts the dashboard in pet mode (`DashboardMode::Pet` in `crates/rimz/src/sidebar_pane/render/mod.rs::dashboard_mode`): the provider tab rail stays on even for one provider, and the active provider block carries the fleet spend lines. `crates/rimz/src/sidebar_pane/render/sections/provider.rs::dashboard_block` draws the caption on its own line under the rail, right-aligned with three trailing cells. The body is a column at the right edge, one cell from the provider block and aligned to its bottom row. The column is drawn only when a body exists and fits the pane width. Otherwise the dashboard draws the plain provider block, and no pet line appears, caption included. A loading, failed, or `NO_COLOR` pet with providers present therefore shows none of the status captions below.

With no provider panel, `crates/rimz/src/sidebar_pane/render/sections/pets.rs::pet_panel_lines` draws the pet alone. The effective tier is then `Cell` ([Render tiers](#render-tiers)). The sprite sits at the right edge with the caption wrapped to its left, or below it when fewer than 6 columns remain. Without a body, the caption (or `resting`) is centered on one line.

## From card state to animation

`row_pet_action` in [`render/mod.rs`](../../../crates/rimz/src/sidebar_pane/render/mod.rs) projects the selected row onto an action, testing in table order. Compaction comes first, so an agent compacting while it waits on you still shows `Review`. The status column uses the sidebar's [displayed status](../agents/model.md#displayed-status). A parked turn displays as `success`, so it lands on `Idle`.

| selected row | action | track | default caption |
| --- | --- | --- | --- |
| agent compacting context | `Review` | `review` | `reviewing context` |
| agent `waiting` on your answer | `Ask` | `ask` | `someone needs you` |
| agent `failed`, or a stuck process row | `Failed` | `failed` | `rough patch - take a look` |
| agent `paused` (rate limit, API overload) | `Waiting` | `waiting` | `waiting on work` |
| agent `running` with a `running` subagent (`SidebarSubAgent::holds_parent_turn`) | `Waiting` | `waiting` | `waiting on work` |
| agent `running` in the reasoning phase | `Thinking` | `thinking` | `thinking it through` |
| agent otherwise `running`, or a busy process row | `Running` | `running` | `room is moving` |
| agent `idle`, `success`, or `sleeping`, an idle process row, or no selection | `Idle` | `idle` | `all caught up` after another action, `resting` on a cold start |

Tracks index into the sheet's rows. The `ANIMATIONS` table in `model.rs` holds the mapping and the cadence, and the test `default_catalog_matches_petdex_rows` pins it:

| track | sheet frames | frames | fps | animation role |
| --- | --- | --- | --- | --- |
| `idle` | row 0, columns 0 to 5 | 6 | 1.6 | `idle` |
| `thinking` | row 2 three times, then row 1 three times (run left, run right) | 48 | 4.0 | `thinking` |
| `running` | row 7, columns 0 to 5 | 6 | 4.0 | `working` |
| `waiting` | row 6, columns 0 to 5 | 6 | 3.5 | `delegating` |
| `review` | row 8, columns 0 to 5 | 6 | 3.5 | `compacting` |
| `ask` | row 3 columns 0 to 3 twice, then the `waiting` frames (wave, wait) | 14 | 3.5 | `waiting` |
| `jumping` | row 4, columns 0 to 4 | 5 | 3.5 | none (one-shot) |
| `failed` | row 5 | 8 | 3.5 | `failed` |

A track's frame duration is `1000 / fps` milliseconds, rounded, and never shorter than the display refresh interval. `thinking` and `ask` are composed from more than one row, because no single sheet row paces back and forth or waves before waiting.

The jump is the attention cue. An action change plays `jumping` once before the new steady track, and so does a newly unread row while the action holds. The first action a fresh `PetAssets` sees is not a change, and nothing jumps until the asset has loaded. `selected_track` bounds the one-shot by the jump track's own loop duration, measured from a driver-clock millisecond stamp in base frames on the current refresh grid, so wake cadence does not stretch it. Stamp and sample rescale together when `refresh_ms` changes; playback pins pet frame time to zero while its cosmetic phase is pinned.

Motion follows the [animation roles](../../guide/theme.md#animations) in `[theme.animations]`. `pet_motion_enabled` in `render/mod.rs` maps each action to the role in the track table. A role quiets the pet when it sets `effect = "static"` explicitly without a multi-frame `frames` override (`motion_quieted` in `render/animation.rs`). A quieted pet skips the jump and freezes on its track's first frame.

## Captions

`voice::caption` returns a line only when the action differs from the previous frame's, including the first frame, so a caption shows once per change and then stands. Each action owns a pool of at least 100 lines, and the frame's animation phase picks one. `Idle` has two pools: `caught_up` after any other action, and `resting` on a cold start. `pool[0]` of each pool is the default caption in the action table.

The tests in `voice.rs` hold every line to ASCII, lowercase, single spaces, no edge whitespace, at most 26 columns (`CAPTION_MAX_WIDTH`), and uniqueness across all pools. `[theme.pets] voice = false` keeps the animation and drops these captions.

`PetAssets::view` also sets three status captions, whether or not `voice` is on, in this order of precedence:

| caption | when |
| --- | --- |
| `no pet selected` | the `pet` selector is empty. It replaces the voice line, and there is no body |
| `pet unavailable` | the latest load for this pet failed, including while a retry runs. It replaces the voice line |
| `fetching pet...` | a load is in flight and no voice line is set. A voice line wins over it |

## Assets

`resolve_pet_source` in `asset.rs` trims the `pet` selector and resolves it to one of four `PetSource` variants, testing in this order:

| selector | source | example |
| --- | --- | --- |
| a built-in catalog id | the public Codex pets CDN, cached | `rocky` |
| starts with `https://` or `http://` | fetched over HTTPS, cached | `https://example.com/pet.webp` |
| path-like: contains `/` or `.`, or starts with `~` | a local sheet file, or a petdex directory when the path is a directory | `~/art/pet.png` |
| a bare slug | a petdex install under `$HOME/.codex/pets/<slug>/` | `wall-e` |

The built-ins (`BUILTIN_PETS` in `catalog.rs`) are `codex`, `dewey`, `fireball`, `rocky`, `seedy`, `stacky`, `bsod`, and `null-signal`. Each is fetched from `https://persistent.oaistatic.com/codex/pets/v1/<id>-spritesheet-v4.webp`.

Every source must match one geometry: a `1536x1872` WebP or PNG holding an `8x9` grid of `192x208` frames, 72 in total. `frames::validate_sheet_geometry` reads the dimensions before a fetched sheet is cached and before any sheet is decoded, so a wrong-shaped sheet fails with a geometry error. Alpha becomes transparent terminal cells.

RimZ caches only bytes it fetched, and never deletes the user's files. The cache is `pets/v1/assets/` under the home's cache directory: `~/.rimz/cache/pets/v1/assets/` by default, and wherever `RIMZ_HOME` relocates the home. A built-in caches under its sheet filename, and a URL under `remote-<hex>.webp`, where `<hex>` is the first 16 bytes of the URL's SHA-256. Writes go to a temp sibling and are renamed into place. `resolve_cached` serves a valid entry as-is and removes a wrong-shaped one before fetching again. A decode failure after resolution evicts the entry only when RimZ wrote it. A local sheet or petdex install stays where it is.

A URL selector must be HTTPS: `require_https` fails an `http://` URL with `pet URL must be https` before the cache or the network is touched. Every fetch then follows one policy (`fetch_url`):

| rule | value |
| --- | --- |
| timeouts | 5 s connect, 10 s response, 30 s body |
| size cap | 16 MiB |
| attempts | 3, sleeping 250 ms times the attempt number between them |
| status | anything but 200 is a failure |
| on failure | no cache entry is written, so the next load retries while cached pets still load from disk |

A petdex install is a directory holding `pet.json` beside its sheet. RimZ reads only `spritesheetPath` from the manifest, relative to the directory or absolute, and reads that sheet like a local one.

`RIMZ_PETS_OFFLINE=1` makes built-ins and URLs cache-only. The value is read by `utils::env::flag_enabled`, so `0`, `false`, and an empty value mean off. Offline, a missing entry fails as offline, and a wrong-shaped one is removed and fails. Petdex installs and local sheets read from disk anyway and are unaffected.

## The load state machine

`PetAssets` holds one `PetLoadState` for the current pet, plus the previous action, the jump start, the unread row set, and the caption. A load runs on a thread named `rimz-pet-assets` and reports through an `mpsc` channel that the pane polls with `try_recv`, so a frame never waits on it.

```text
                 ┌────────────── cache hit ──────────────┐
                 │                                       ▼
            ┌────┴────┐ new/join ┌─────────┐   Ok    ┌────────┐
   (none) ─►│  Empty  │─────────►│ Loading │────────►│ Loaded │
            └─────────┘          └────┬────┘         └────────┘
                 ▲                    │ Err                ▲
                 │                    ▼                    │ retry Ok
     pet or key  │               ┌─────────┐               │
     changed     └───────────────│ Failed  │───────────────┘
     (from any state)            └─────────┘
                                   │     ▲
                     cooldown over │     │ retry Err
                    new/join retry └─────┘
```

A load is keyed by the pet id and a `PreparationKey` of `(tier, footprint, cell aspect)`. The aspect is part of the key only for the cell tier, and the pixel tier pins it to `CellAspect::NEUTRAL`. `clear_mismatched_pet` drops any state whose pet id or key differs from this frame's.

Prepared sheets are shared across all the host's panes through a process-wide table (`prepared_pets`): in-flight loads hold waiters, and completed sheets are held only weakly. A live cache hit enters `Loaded` at once without a loader thread, from `Empty` or from a `Failed` state whose retry is due. Concurrent misses for one key join one loader, and every waiter receives the same result. A failed load fans its error out to every waiter and leaves no entry. An unwind or a failed spawn disconnects the waiters, who read `pet loader stopped`. Dead weak entries are pruned on insertion, while in-flight entries stay. A sheet lives while any pane holds it: changing pets, tiers, or cell aspect releases the pane's hold, and so does closing the pane. An edited local or petdex sheet is therefore read again only after every holder releases it, not when another pane attaches while it is still held. Disabling pets clears the load state, action, jump, caption, and unread rows.

The two tiers keep different things in a prepared sheet. The cell tier converts all 72 frames on the loader thread and keeps only the `PetCellGrid`s (character, foreground, and background per cell). The pixel tier encodes all 72 frames to PNG on that thread and keeps the byte arrays, which every pane's painter transmits without a copy of its own. Both slice frames lazily, keeping the decoded sheet plus one RGBA slice live instead of the sheet plus all 72 slices: an estimated slicing footprint of about 11 MiB instead of 22 MiB per load, computed from the geometry, excluding compressed input and decoder scratch, not measured. Both drop the decoded RGBA before the result crosses the channel.

A failed load retries after `RETRY_COOLDOWN_MS` (20 seconds), counted in base frames on the current refresh grid from the failure's driver-clock millisecond stamp. Stamp and sample use the same grid even after a refresh change. A first fetch can fail transiently (a cold network the moment pets are switched on, a CDN blip), and latching forever would leave `pet unavailable` up for the session. The retry thread runs while the state stays `Failed`, so the caption stays `pet unavailable` while the frame interval switches to the loading grid. A retry that fails restarts the cooldown.

## Render tiers

`resolve_render_tier` is the pure resolver over `[theme.pets] glyphs` and the probed `PixelRenderCaps`:

| `glyphs` | requires | result |
| --- | --- | --- |
| `sextant` | nothing | `Cell` |
| `pixel` | pixel transport | `Pixel`, else `Cell` |
| `auto` (default) | pixel transport and kitty clients | `Pixel`, else `Cell` |

`effective_render_tier` applies this frame's conditions on top. `[theme.display] pixel = "off"` forces `Cell`. A resolved `Pixel` drops to `Cell` when the dashboard has no provider block to sit beside, or `NO_COLOR` suppresses the body. `Cell` always passes through, so `sextant` stays sextant. Sextant cell art is the portable baseline every miss falls back to. The [pixel slot](#image-ids-and-slots) does not change the tier: a `Pixel` frame without one draws `PetBody::Blank`, an empty box of the pixel footprint, so the column keeps its shape and no sextant art stands in for the slot.

The tier sets the footprint (`dashboard_pet_size`): a pixel pet reserves `15x9` cells and a cell-art pet `18x9`, with one empty row under either body.

### Capability probes

`PixelRenderCaps` carries two independent bits, `pixel_transport` and `kitty_clients`. The sidebar reads them through the host's shared `RoomCaps` in `pixel/probe.rs`, answered for the pane's own tmux pane id:

| capability | in a tmux room | in a Zellij room |
| --- | --- | --- |
| `pixel_transport` | tmux 3.6 or newer, and `allow-passthrough` is `on` or `all` on the pane (the session when no pane id is known) | off (pets stay on `Cell`) |
| `kitty_clients` | every non-control-mode client's `client_termname` is `xterm-ghostty`, `ghostty`, `xterm-kitty`, or `kitty`, or the client descends (within four parent hops) from a live `ttyd` whose daemon or broadcast record carries the current `TTYD_PIXEL_PROTOCOL` (`web::pixel_ttyd_pids`) | off (pets stay on `Cell`) |

Both `PixelRenderCaps` bits stay off under Zellij (`detect_zellij` returns `prev`), so pets stay on `PetRenderTier::Cell` because pixel pets rely on kitty Unicode placeholders (`U=1`) that Zellij rejects ([Zellij reference](../../externals/mux-adapter/zellij-reference.md#kitty-graphics-protocol)). Context meters, budget bars, and provider logos use a separate per-attachment boolean on `FramePainter` (`FramePainter::zellij_kitty`), isolated from `PixelRenderCaps` so `refresh_caps_with` never clobbers it. When `mux == MuxName::Zellij`, `[theme.display] pixel` is `auto`, the supervisor advertised `Hello::kitty_query_replies = true` (version-skew guard so an older supervisor never receives raw reply keys; [attach wire](./state.md#the-attach-wire)), and the pane has nonzero size, the host writes `crates/rimz/src/sidebar_pane/pixel/probe.rs::KITTY_GRAPHICS_QUERY` (`\x1b_Ga=q,i=5392717,s=1,v=1,t=d,f=24;AAAA\x1b\\`, `KITTY_PROBE_ID = 0x52_49_4d`, with no `q=` key because `q=1` suppresses `OK`) to the pane output fd (`PaneBackend::send_kitty_query`). Zellij answers on the pane's stdin; crossterm 0.29 parses the APC reply as a key run (`Alt+'_'`, or `Esc` + `'_'` when the opening ESC arrives alone or coalesces with a pressed Esc into `ESC ESC`, then `'G'`, ASCII payload, `Alt+'\\'` or `Esc` + `'\\'`), and the supervisor's `crates/rimz/src/sidebar_pane/app/socket.rs::TerminalWordReader` (`classify_kitty_payload`) recognizes matching replies for `KITTY_PROBE_ID` and forwards `kitty-query:ok` or `kitty-query:unsupported` (`crates/rimz/src/sidebar_pane/app/input.rs::Wakeup::KittyQueryReply`), swallowing other kitty ids and flushing incomplete or non-matching runs as their original keys (50 ms `APC_REPLY_TIMEOUT`, 256-byte cap). The host sends no query while `[theme.display] pixel = "off"` and sends it on four triggers while `auto`: the attachment's first sized `advance` (and again if config reloads from `off` to `auto`), 300 ms after a resize settles (`RESIZE_CAPS_SETTLE`), client-set growth (`views.client_attaches` increment), and the 10-second `CAPS_REFRESH_INTERVAL` backstop (guarding Zellij 0.46.1's optimistic `a=q` default before any client reports or after the last reporter detaches). `rimz doctor` probes Zellij's kitty graphics support separately (`probe_zellij_kitty`, 0.45 minimum) using the same `KITTY_GRAPHICS_QUERY`; its informational `zellij kitty graphics` row (`crates/rimz/src/cli/doctor/render.rs::push_capabilities`) reports a supported probe as "supported by the host terminal; the sidebar draws meters, budget bars, and logos as pixels and pets as cells", or as "supported by the host terminal; the sidebar draws cells because `[theme.display] pixel = "off"`" when pixels are disabled.

Outside a room, `detect_env` reads the same tmux facts when `TMUX` is set, reports nothing under `ZELLIJ`, and otherwise reports `pixel_transport` on and `kitty_clients` on when `$TERM` is one of the four names. `rimz list-pets` and the setup pet preview use it. The contributor player uses `player_caps` instead, which reports both bits off under `TMUX` or `ZELLIJ` and runs no tmux command.

A tmux room re-reads its facts on three triggers: when an attachment starts, 300 ms after a resize settles (`RESIZE_CAPS_SETTLE`), and on a backstop tick once `CAPS_REFRESH_INTERVAL` (10 seconds) has passed. The backstop catches a browser attach or detach that does not change the pane size. One tmux sample (the version, the client list, and every pane's passthrough from one `list-panes -s`) serves all the host's panes for 10 seconds, so a resize inside that window re-reads only the pane's cell aspect. Each tmux command has a 500 ms timeout. A failed command keeps that capability's previous reading, and so does an empty client list for `kitty_clients`, so the tier does not flap.

The probes only read, with one exception. When an attachment starts in a tmux room, `escalate_own_pane_passthrough` raises the sidebar's own pane from `allow-passthrough on` to `all`, so graphics sent while the window is hidden still reach the terminal. A pane already at `all`, or set to `off`, is left alone, and a failed escalation only warns.

## Cell art

Cell art turns each frame into a grid of cells, each a character with a foreground and background color, that ratatui copies like any other line. It needs no graphics protocol, so it works under tmux, Zellij, detached sessions, plain terminals, and every color depth.

`cellart::render_frame` samples each frame at sextant resolution: every terminal cell is a `2x3` subcell grid. It averages source pixels per subcell in linear light and marks subcells with coverage at or above `INK_THRESHOLD` (0.5) as ink. The rest render as the terminal background. A fully opaque cell picks the best two-color split of its subcells, a cell on the sprite's edge paints its ink subcells in one color over the background, and a fully transparent cell is blank.

Terminal cells are taller than they are wide, so `fitted_sample_rect` fits each frame inside the footprint at subcell resolution using the cell aspect (height over width). It centers the frame horizontally and aligns it to the bottom, so the pet's feet stay on the floor. The aspect resolves in this order:

1. `[theme.pets] cell_aspect`, a ratio from 1.0 to 4.0, stored in 1/120 steps (`config::CellAspect`).
2. The pane's own pixel and cell dimensions, read from its fd by `PaneBackend::cell_aspect` when the attachment starts and after each resize. `rimz list-pets` and the setup preview read the controlling terminal instead (`probe_cell_aspect`). Both give nothing when a dimension is zero or the ratio falls outside 1.0 to 4.0.
3. `CellAspect::NEUTRAL`, `13/6`, the ratio at which a `36x27` subcell grid holds a `192x208` frame undistorted.

`cell_aspect` exists for ptys that report zero pixel dimensions. tmux 3.4 and newer passes the host terminal's pixel dimensions through. Zellij 0.46.1 fills `ws_xpixel` and `ws_ypixel` on every pane pty once an attached client reports pixel dimensions ([Zellij reference](../../externals/mux-adapter/zellij-reference.md#kitty-graphics-protocol)); until a client reports, `PaneBackend::cell_aspect` reads zero and falls back to `[theme.pets] cell_aspect` or `CellAspect::NEUTRAL`.

## Pixel tier

The pixel tier sends decoded images through the kitty graphics protocol using one of two placement modes (`crates/rimz/src/sidebar_pane/pixel/mod.rs::PlacementMode`):

- **Unicode placeholders (`PlacementMode::Placeholders { wrap }`)** for tmux (`wrap: true`), standalone kitty/Ghostty (`wrap: false`), the browser view, and the testkit scenario player (`LoopState::play_on_own_screen`). `render/sections/pets.rs`, `gauge.rs`, `labels/meters.rs`, and `provider.rs` fill each footprint with placeholder cells, each one grapheme cluster of U+10EEEE plus a row and a column combining mark (the leaf `pixel_wire` module holds the encoding the browser page shares) whose foreground RGB encodes the 24-bit kitty image id. `crates/rimz/src/pixel_wire.rs::ROW_COLUMN_DIACRITICS` is kitty's complete `rowcolumn-diacritics` table (kitty 0.49.1, `gen/rowcolumn-diacritics.txt`, derived from Unicode 6.0) from the graphics protocol's Unicode-placeholder section, so a row or column index encodes to the mark kitty decodes. Moving a pet, meter, or logo or changing its frame is an ordinary cell diff.
- **Cursor-addressed placement (`PlacementMode::CursorAddressed`)** for Zellij rooms, covering context meters, budget bars, and provider logos (pets stay on `Cell`). Because Zellij rejects `U=1` and would render U+10EEEE as a glyph, `MeterPixels::observe_frame` and `LogoPixels::observe_frame` scan composed placeholder spans through `crates/rimz/src/sidebar_pane/pixel/mod.rs::observe_placeholder_spans` (`crates/rimz/src/sidebar_pane/render/compose.rs::compose_lines_with_meter`), blank those spans (`" "`, `fg: None`, zero U+10EEEE), extract cell coordinates and vertical logo row runs, and `MeterPixels::occlude_rect` trims or splits targets covered by the help overlay (`crates/rimz/src/sidebar_pane/pixel/mod.rs::occlude_placements`, called from `render/mod.rs`) because text written over an image does not erase it in Zellij. Graphics are emitted unwrapped after ratatui's text diff inside the frame's single mode-2026 bracket: `a=t,f=100,i={id},q=2;{b64}` (4096-byte chunks) to transmit PNG data, 1-based CUP `\x1b[{row+1};{col+1}H` followed by `a=p,i={id},p={p},c={cols},r={rows}[,x={x},y={y},w={w},h={h}],C=1,q=2;` with a distinct nonzero placement id `p` per on-screen instance (and source-rect crop `x/y/w/h` for viewport-clipped logos or overlay-occluded targets), `a=d,d=i,i={id},p={p},q=2;` for single-placement deletes, and `a=d,d=I,i={id},q=2;` to free an image and its placements. Consequence: an incapable Zellij client co-viewing while a capable client is attached (such as the browser view, [web.md → the pixel layer](../web.md#the-pixel-layer)) receives no kitty output and sees blank cells where meters, budget bars, and logos sit.

Animation cycles image ids instead of using kitty's animation-frame actions (`a=f`, `a=a`), which Ghostty does not implement. The transport sends only transmit (`a=t`), place (`a=p`), and delete (`a=d`).

### Image ids and slots

A pane holds a slot only while it holds the host's image permit (`ImagePermit`), which `crates/rimz/src/sidebar_pane/app/image_permit.rs::image_permit` mints for each paint pass from two host readings: the last fresh client sample places the pane on a client's screen (`ViewsRecord::on_screen`), or the pane is the destination of a sidebar jump holding the host's one landing (`JumpHost::name_landing`, which the host calls at push for the first owner it resolved in the target's tab, for at most `FOCUS_RESUME_WATCH_WINDOW` from the send). Focus and input optimism earn none, and before the first fresh sample no pane holds one. Its painter (`FramePainter`) takes a slot in the permitted routed frame where a pixel surface first resolves (`PixelLease::acquire`): the lowest free of 256 flock guards, `pixel-slot-<n>.lock` in the user's shared runtime directory (`RuntimePaths::shared_pixel_slot_lock`), so every room of the user draws from one pool. A frame without a permit (a hidden mirror, or a routed frame of a pane painting on optimism alone) draws the blank box, the cell meter, the text budget bar and the text emblem, or an empty box in the rows a loaded logo takes (see [provider logos](#provider-logos)), writes no kitty graphics byte in placeholder mode (deletes included), and returns the slot once its frame is written; teardown (`FramePainter::clear`) writes its deletes only under a permit in placeholder mode and frees the slot either way; a hidden pane with no painted view to mirror returns it at once without painting. Under Zellij (`PlacementMode::CursorAddressed`), image ids are strictly pane-local so no other pane's sweep can clean up leftover placements; losing a permit, painting a hidden mirror, releasing a slot (`FramePainter::release_slot_clearing_pane_local`), or tearing down without a permit therefore runs `CursorResidency::clear_pane_local` to emit `d=I` deletes for this pane's tracked ids (0 bytes when empty). A pane with no pixel surface (no capabilities, an unsupported Zellij pane, or `pixel = "off"`) never opens a slot lock. Slot `n` owns ids `0x520000 + n * 0x200` up to the next slot's base. Sprite `s` uses `base + s`, provider logos use `base + 0x80` through `base + 0xBF`, and the context meter, with the budget bar beside it, uses `base + 0x100` onward. This layout is a cross-version contract (`PixelSlot`): moving it would orphan the images an older renderer left behind.

Each take sweeps every id in the slot with individual `d=I` deletes before its first transmit (under Zellij's pane-local cursor mode, once per attachment on the first slot take, because every pixel-to-cell exit already deletes its own pane-local ids), and every slot-derived value (the pet, meter and logo residency, `MeterPixels` and the logo table it carries) starts over with it. A successor thus frees images an earlier holder left, without touching another live sidebar's slot. When every slot is held, or the lock fails with an I/O error, the pane warns once per episode and draws the blank box, the cell meter, the text budget bar and the text emblem. It retries at most every two seconds while on screen, and at once on its next routed frame after any hidden pass, so more sidebars than slots take turns as the user moves between tabs.

The testkit scenario player (the hidden `rimz sidebar play`, built only with the `testkit` feature) is its own screen, so its live surface paints under a testkit-only permit and takes slots like live attachments, one per column, from the user's shared pool. A seek or wrap clears the column's images and drops its slot before rebuilding the loop state, which then takes a slot afresh. Headless exports (`--at` and `--frames`) default to `--pixel off` (cell art); `--pixel auto` enables placeholder pixel rendering at cell aspect `32/15` (`crates/rimz/src/sidebar_pane/app/play.rs::CAPTURE_CELL_ASPECT`) in a disposable per-column slot pool, waits for cold provider logos to settle before repainting at the same story time, prints `▒` for placeholder cells in text outputs, and emits standalone unwrapped `transmit_png` plus `U=1` virtual placement blocks (`crates/rimz/src/sidebar_pane/pixel/capture.rs::CapturedImages`) for the images referenced by each ANSI frame's written rows. Live playback detects capabilities from the environment alone, without mux probes.

### Sending images

`ImageResidency` in `pixel/mod.rs` decides when to send, for the pet (`PixelPainter`), the meter and the logos (`LogoPainter`) alike:

- An image is transmitted the first time a frame shows it, or when its id or content changes (for a sprite, its pet). The PNG bytes come from the shared prepared sheet.
- A slot take starts every residency over, so a pane arriving at a tab with a fresh slot sends every image it shows. A pane that comes back on screen still holding its slot sends nothing and relies on the terminal still holding the images.
- A client new to the session makes each held slot resend every image it shows, once, under the same ids and with no delete. `Views::reconcile_routes` counts each fresh client sample holding a client id the previous sample lacked (a host's first sample counts nothing). The ids are every client that draws pane output: the clients the sample routes, plus the tmux clients routing leaves out for `ignore-size` alone, such as the read-only share `rimz web share` attaches (`ClientPresence::unrouted_clients`, carried on `PaneFrame::unrouted_clients`), which route no view, grant no permit and count in no presence figure. The room's own control client, attached `ignore-size,no-output`, never counts. `ViewsRecord::client_attaches` carries the count, and a held slot remembers the count its images last went out under, starting at its take. A watched pane holding a slot paints in the pass that sees the count move (`LoopState::repaint_for_client_attach`); a pane off screen that kept its slot resends at its next permitted frame. The resend forgets only what was sent, so a pet neither re-picks nor re-decodes. Since the send reaches every client in the session, a client already showing the image may draw one blank frame while the terminal replaces it.
- An unchanged image on screen is never sent again, however long it stays. An image lost on its way to the terminal (a client too slow to keep up, a suspended client, the sidebar pane in copy mode, the terminal discarding the image) stays blank until its content changes, a client new to the session attaches, or the pane next takes a slot.
- A pet change re-transmits the new sheet under the same ids, so the terminal replaces image data in place without a delete.
- Deletes free both image data and placements (`d=I`), at teardown and on the next paint after pixels are disabled; the first routed paint after a frame carrying those deletes is written returns the slot. Every attachment loop exit, errors included, attempts cleanup (`LoopState::clear_pixel`). A lost pty cannot deliver it, and the next holder's sweep bounds those leftovers. Range deletes are never used, because Ghostty 1.3.1 deletes unrelated images for that operation.

In placeholder mode, every transmit carries a virtual placement (`U=1,p=1`) that the placeholder cells refer to. A send under an id already resident (a pet change) replaces that placement instead of adding one, and restores it on terminals that drop placements when replacing image data.

Under Zellij (`PlacementMode::CursorAddressed`), `CursorResidency` in `pixel/mod.rs` tracks transmitted image data (`resident`) separately from active on-screen placements (`active`, `(placement_id, PlacementTarget)` per image id):

- An unchanged visible target emits zero graphics bytes.
- When an image's content changes or its id is reused, `CursorResidency::sync` transmits PNG data (`a=t,f=100,i={id},q=2`), drops tracked active placements for that id (Zellij drops prior placements on retransmit), and places every visible instance under distinct nonzero `p` values.
- When a target moves without a content change, `CursorResidency::sync` emits `delete_placement` (`d=i,i={id},p={p},q=2`) for removed or moved placements before emitting `cursor_place` for new positions. When an image leaves the screen altogether, both meters and logos free image data and placements with `d=I` so Zellij's session-wide store cannot silently evict a refcount-0 image out from under `resident`; a returning image retransmits before placing.
- On a whole-pane clear (`CSI 2 J` / `CSI 3 J`, signaled by `PaneBackend::frame_cleared`), `CursorResidency::sync` clears both `resident` and `active` so every visible target is retransmitted (`a=t`) and placed (`cursor_place`), because Zellij frees stored image data once clearing removes an image's last placement ([Zellij reference](../../externals/mux-adapter/zellij-reference.md#kitty-graphics-protocol)). On a window-size change that does not clear such as a pixel-only resize (`PaneBackend::window_size_snapshot` -> `FramePainter::note_window_size`), capability turning on (`set_zellij_kitty(true)`), or a new client attach (`resend_after_client_attach`), `FramePainter::replace_pending` triggers `force_replace`, which emits `delete_placement` (`d=i`) followed by `cursor_place` without retransmitting PNG data or clearing the screen.
- Every pixel-to-cell transition (`pixel = "off"`, `zellij_kitty` turning false, lost permit, hidden mirror, slot release, card closing, meter table full, or unpermitted teardown) deletes this pane's placements so images never linger over replacement text cells.

Inside tmux, one image's complete chunked transmit and its placement share one passthrough DCS envelope (`wrap_pixel_payload`). tmux interleaves panes only between DCS envelopes, while the terminal holds one pending chunked load, so one envelope per image keeps another pane's graphics commands from corrupting that load. Each kitty chunk still carries at most 4096 base64 bytes. Deletes go in envelopes of their own.

Inside tmux, a passthrough reaches every client attached to a session holding the sidebar's window when the pane's `allow-passthrough` is `all` (which `crates/rimz/src/sidebar_pane/pixel/probe.rs::escalate_with` sets at attachment start), whatever tab each client shows; under `on` it reaches only the clients showing that window at that moment. There is no per-client passthrough, so a send meant for one client replaces the image for every client in the session.

Graphics traffic is kept to these sends because some macOS terminals re-evaluate the mouse pointer shape on every image update. `glyphs = "sextant"` removes the pet's share, and `[theme.display] pixel = "off"` removes the meter's and the logos' too. A logo is sent once per box it fills.

Mode 2026 does not nest: under the renderer's [synchronized-output policy](./sidebar.md#synchronized-output), the slot sweep, in-frame deletes, and meter and logo transmits add no bracket of their own. Teardown (`FramePainter::clear`) brackets its resident deletes and writes nothing when none remain.

### The context meter

The pixel context meter shares the transport and the slot, and the provider dashboard's pixel budget bar shares the meter's range with it. Each paints only in a routed frame painted under the host's image permit by a pane that holds a slot, `[theme.display] pixel` is `auto`, and the backend's graphics gate holds: both `PixelRenderCaps` bits in placeholder mode, or `FramePainter::zellij_kitty` in cursor-addressed mode (Zellij). `MeterPixels` interns each distinct raster, of either shape, to an id from `base + 0x100`, up to 256 ids shared by both, with least-recently-used eviction that protects the ids visible on screen and those composed in the current frame. When every id is protected, the meter falls back to the cell bar and the budget bar to its text bar. [`pixel/meter.rs`](../../../crates/rimz/src/sidebar_pane/pixel/meter.rs) owns the rest, and the budget raster lives in [`pixel/meter/budget.rs`](../../../crates/rimz/src/sidebar_pane/pixel/meter/budget.rs).

The terminal's image memory depends on peak concurrent on-screen sidebars, not on uptime or restart count: each slot holds at most 72 pet sprites, 64 provider logos, and 256 meter rasters, context meters and budget bars together.

### Provider logos

A dashboard block draws its provider's logo in the emblem column exactly where its budget bars draw pixels: `MeterPixels` carries the logo table (`LogoPixels` in [`pixel/logo.rs`](../../../crates/rimz/src/sidebar_pane/pixel/logo.rs)), so the logo takes the same caps, `pixel`, permit and slot gate, and the renderer adds the brand's `Theme::pixel_rgb` (truecolor, no `NO_COLOR`), the emblem column's own width floor, and the budget bars' mana-glyph gate (`crates/rimz/src/sidebar_pane/render/labels/meters.rs::mana_glyphs_overridden`, read by both). Which SVG a block tries, and in what order, is [provider identity](../theme.md#provider-identity)'s; a block whose first ready source has no free id, or whose sources are all loading or failed, keeps its text emblem.

A frame without a permit keeps the logo frame's rows. `crates/rimz/src/sidebar_pane/app/paint.rs::refresh_view` sets `UiState::logo_reserve` (a `LogoReserve`) when the pane's caps and `pixel = "auto"` would give it a meter surface but the frame has no permit; `block_logo` then places the box wherever one of the block's sources has already landed in the process-wide marks cache, and leaves it empty (`LogoMark::Reserved`), with no placeholder cells and no emblem art. A hidden mirror and the arrival after it so lay the block out alike, and the box shows nothing until the logo's image is drawn in it. A routed frame with a permit but no slot gets no reserve and keeps the text tier's rows. Every other way out (no caps, `pixel = "off"`, `NO_COLOR`, an indexed brand, a mana override, no logo source) gets no box, so the text tier's frame is unchanged. The same cache lets a table a slot retake just built draw a mark another pane landed in its first frame (`LogoPixels::intern` reads `landed_mark` before it queues a load).

The mark is the SVG's visible part (pixels above alpha 8 of 255, so a blur's faint fringe does not count), three rows tall, or as wide as the nine-column emblem column and shorter when it would be wider than that at three rows; it is centred across the column and vertically on the block's detail rows (the header when it reserves the art column, plus the body rows). `LogoBox::centred_on` puts the mark at half-row precision: an even count of detail rows makes the box four rows tall with half a row of transparent padding above and below the mark. `crates/rimz/src/sidebar_pane/render/sections/provider.rs::place_logo` puts the box on blank lines above or below the details when the block has them, and otherwise the block gains a line, so the text tier's frame is unchanged. Placeholder cells cover the whole box in placeholder mode; under Zellij, `LogoPixels::observe_frame` records the box's visible row run (computing a `SourceCrop` when the viewport clips top or bottom rows) and blanks those cells.

Rasterizing runs on a `rimz-logo-raster` worker thread, never in `render/` or under the views lock: the frame interns a source, `LogoPixels::prepare` (the paint's prepare step) starts the work and collects what landed, and the frame keeps ticking while a mark is on its way. Marks are rendered at a fixed 32 pixels per cell column and the cell height the pane's cell aspect gives, and shared by every pane in the host process, keyed by source, brand, cell height and columns, the inputs the size follows from; a theme change drops the user-file marks so an edited file reloads, and a user-file result the worker finishes after a theme change is dropped rather than stored. Every exit from the worker, a panic or a failed spawn included, leaves its mark `Failed` or `Ready` (`MarkJob`'s drop guard), so a block never waits on a mark no thread is drawing. A user SVG path that is not a regular file is refused before it is opened, then read under a 256 KiB cap and parsed with both usvg image-href resolvers refusing, so it loads no file, data URL, nested SVG or font; `currentColor` resolves to the brand through a `svg { color }` style sheet. `rasterize_mark` finds the visible part with two probe rasters scanned for alpha (the canvas at 128 pixels, then the part found there at twice the mark's scale), since usvg's bounding boxes have no mask term and take filter regions whole; an SVG with no visible pixel fails its mark like an unreadable one. The mark image is the visible part alone, cropped to it. Each image is the mark padded to its box's exact aspect, so the kitty, Ghostty and browser placements, which fit an image to its box differently, land it alike.

`LogoPixels::intern` hands out ids from `base + 0x80`, one per distinct image (mark and box), and frees any id the composed frame no longer shows. The box is part of the image's content, so a box change transmits under a fresh id and the old one is deleted in the same frame. `LogoPainter` deletes every logo id the frame does not show, and teardown, permit loss and `pixel = "off"` retire them with the rest of the slot.

## rimz list-pets

`rimz list-pets` ([`cli/list_pets/`](../../../crates/rimz/src/cli/list_pets/mod.rs)) previews every listable pet with the live dashboard's catalog, cache, tier resolver, and footprints. It lists built-ins first, then installed petdex pets (directories under `$HOME/.codex/pets/` holding a `pet.json`) sorted by slug. With `--json` it prints the ids as a JSON array, and when stdout is not a terminal it prints one id per line. Neither form loads a sheet.

On a terminal it resolves the tier with `resolve_render_tier` from the machine config and `detect_env`. It loads previews two at a time (`PREVIEW_FETCH_CONCURRENCY`) and prints them in rows that fit the terminal width. Each preview shows the pet's idle sprite. A pet that fails to load leaves a blank slot and adds one closing note that points at the network and `RIMZ_PETS_OFFLINE`. Because a failed fetch writes no cache entry, a re-run loads the rest from disk and retries only the missing pets. The setup pet question draws its one preview through the same row writers (`crates/rimz/src/cli/first_run.rs::build_pet_art`).

The command writes its own output without ratatui. The pixel path gives each pet its own image id, counting from 1. For each row of previews it first transmits every idle sprite with a virtual placement, then writes the placeholder rows (`inline_placeholder_row`) and the name labels inside one synchronized-output bracket.

Pixel previews inside tmux are paced by `LiveGraphicsPacer` in [`pixel/pacing.rs`](../../../crates/rimz/src/sidebar_pane/pixel/pacing.rs), wrapped by `cli/list_pets/pacing.rs`. Without pacing, tmux can discard later image data while it repaints. After each image the command places it with replies enabled and waits for the terminal's kitty graphics acknowledgement before it sends the next. If no acknowledgement arrives within `ACK_TIMEOUT` (500 ms), pacing turns off for the rest of the run and later placements are sent quiet. On exit the pacer waits once more for an acknowledgement it is still owed and drains the tty, so the reply does not appear in the shell as typed input.

## Security surface

Pets execute no commands, so `[theme.pets]` stays outside [project trust](../harness/trust.md). The visible surface is asset egress: a GET to the Codex CDN for a built-in, or to the HTTPS host you configured. Prompts, transcripts, pane text, workspace paths, and provider credentials never travel on this path, and `RIMZ_PETS_OFFLINE` removes the egress. The user-facing statement is one bullet in [security.md](../../guide/security.md#what-leaves-your-machine).

## Where to make a change

| you want to | change |
| --- | --- |
| map a card state to a different pet action | `row_pet_action` in `render/mod.rs` |
| retime or recompose an animation track | the `ANIMATIONS` table in `model.rs`, and `default_catalog_matches_petdex_rows` |
| tie a pet action to a different animation role | `pet_motion_enabled` in `render/mod.rs` |
| add caption lines | the matching pool in `voice.rs` (the tests enforce width, ASCII, and uniqueness) |
| add a built-in pet | `BUILTIN_PETS` in `catalog.rs` |
| accept a new selector form | `resolve_pet_source` and `PetSource` in `asset.rs` |
| change when pixels are allowed | `resolve_render_tier` and `effective_render_tier` for policy, `pixel/probe.rs` for the facts |
| change the dashboard footprint | `DASHBOARD_PIXEL_PET` and `DASHBOARD_CELL_PET` in `pets/mod.rs` |
| change where the pet sits on the dashboard | `dashboard_block` in `render/sections/provider.rs`, and `render/sections/pets.rs` |
| add another pixel surface | a second meter shape shares the meter range: a `MeterImage` variant in `pixel/meter.rs`, as the budget bar does; anything else needs an id range inside the slot (`METER_ID_OFFSET` and `LOGO_ID_OFFSET` show the pattern) and an `ImageResidency` of its own (the slot layout itself is a cross-version contract) |
| change how a provider logo sits in its block | `LogoBox::centred_on` and `LogoImage::boxed` in `pixel/logo.rs`, and `place_logo` in `render/sections/provider.rs` |
