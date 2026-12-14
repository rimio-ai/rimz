# Sidebar screenshots

`cargo xtask screenshot` renders sidebar ANSI into PNGs, contact sheets, and MP4 or GIF clips so visual review can happen from the same captured frames.

Scenario captures include the kitty-graphics pixel art (context meters, budget bars, provider logos, and pixel pets) that `sidebar play --pixel auto` emits: `scenario` defaults to `--pixel auto`, and `--pixel off` gives cell-mode captures. Live pane captures (`live` and `pane`) receive no kitty image transmits from the multiplexer, so live kitty transport and its Ghostty replay are checked in [Pixel graphics](./sidebar-live-check.md#pixel-graphics). For clock, stage-flip, and click-routing checks in a disposable room, use the [sidebar live check](./sidebar-live-check.md).

`xtask` parses ANSI captures directly into an SVG using RimZ's vendored TokyoNight Night palette (`crates/rimz/themes/alacritty/TokyoNight Night.toml`) and rasterizes the SVG with `rsvg-convert` (and encodes MP4 and GIF clips through `ffmpeg`). The command writes outputs under `target/screenshots/` by default and prints each path as it lands.

## Bootstrap

Install the rasterizer and fonts once on the machine that runs the capture:

```sh
mkdir -p ~/.local/share/fonts
sudo apt-get install -y librsvg2-bin unzip fonts-noto-core
tmp="$(mktemp -d)"
curl -fsSL -o "$tmp/cascadia.zip" https://github.com/microsoft/cascadia-code/releases/download/v2407.24/CascadiaCode-2407.24.zip
unzip -j -o "$tmp/cascadia.zip" 'ttf/static/CascadiaCodeNF-*.ttf' -d ~/.local/share/fonts
curl -fsSL https://github.com/ryanoasis/nerd-fonts/releases/download/v3.4.0/JetBrainsMono.tar.xz | tar -xJ -C ~/.local/share/fonts
fc-cache -f
rsvg-convert --version
fc-match "Cascadia Code NF"
fc-list ':charset=29c9' family
# Optional, for `cargo xtask screenshot clip` (MP4 and GIF export):
sudo apt-get install -y ffmpeg
```

The task fails at entry when `rsvg-convert` or Cascadia Code NF is missing and prints these commands. Coverage for the sidebar subagents glyph `⧉` (`U+29C9`) is checked per parsed frame only when a frame contains it, so captures without it (such as palette fixture frames) render without `fonts-noto-core`, while sidebar frames that draw `⧉` still fail with these commands when coverage is missing. `ffmpeg` is optional and probed only by `clip`, which fails with the `ffmpeg` install line when it is absent. JetBrainsMono is the icon fallback, and `fonts-noto-core` provides Noto Sans Symbols 2 and Noto Sans Math for fallback symbols such as `⧉`.

## Commands

`cargo xtask screenshot list` prints `rimz pane list --json` so a target pane id is easy to copy into a focused capture.

`cargo xtask screenshot live [--lines N] [--output PATH]` captures the `sidebar` target with `rimz pane capture --ansi`, renders a PNG, and leaves focus untouched. The target resolves the caller's own view first, then the focused tab, then any sidebar in the session.

`cargo xtask screenshot pane <id> [--lines N] [--output PATH]` captures any normalized pane id, for example `zellij:terminal_3` or `tmux:%3`.

For either capture command, `--lines N` renders the last `N` lines, reaching into scrollback on both backends. Trailing blank rows do not count; a pane with fewer content lines renders fewer. Without `--lines`, the visible screen is unchanged.

`cargo xtask screenshot scenario <file.scn> [--at 0s] [--width W] [--height H] [--theme-mode auto|truecolor|256] [--theme-scheme NAME] [--pixel auto|off] [--output PATH]` plays from zero to the requested time through the real sidebar loop and renders its ANSI frame as a PNG (`--pixel` defaults to `auto`, forwarding `--pixel auto` with `COLORTERM=truecolor` and `NO_COLOR` unset; pass `--pixel off` for cell-mode captures). Without geometry overrides it uses the scenario's dimensions.

Live sidebar state can also be captured as line-oriented terminal output without the mux through `rimz sidebar frame`.

`cargo xtask screenshot frames <dir>` writes a PNG beside every `.ansi` file under `<dir>`, including `sidebar play --frames` exports (motion frames and nested scenario directories) and palette fixture exports.

`cargo xtask screenshot sheet <dir> [--window A..B] [--every N] [--columns N] [--output PATH]` reads each `index.jsonl` at or under `<dir>`, selects index rows with an `.ansi` file (optionally bounded to `A <= t_ms <= B` by `--window` in `sidebar play --motion` duration grammar and stepped by `--every N`, keeping the first), and rasterizes one half-scale contact-sheet PNG per scenario (default 6 columns, each tile headed by its frame number, timestamp, beat label, and a `KEY` mark on key frames). Sheets default to `target/screenshots/` so `sidebar play --frames` cleanup leaves them untouched. A sheet whose pixel size would exceed `rsvg-convert`'s 32767px side limit (186 frames at the default 60×60 size and 6 columns) fails before rasterizing with the frame count and narrowing flags, and `--output` with more than one scenario is refused.

`cargo xtask screenshot clip <dir> [--window A..B] [--format mp4|gif] [--output PATH]` rasterizes each selected `.ansi` frame at full size and encodes one clip per scenario through `ffmpeg` (probed by `clip` alone), showing each frame from its `t_ms` to the next frame's timestamp and holding the last frame for one second. `--format` defaults to `mp4` (H.264 `yuv420p`, with odd dimensions padded to even with `#1a1b26`); `--format gif` encodes a looping GIF (`-loop 0`) from the same rasterized frames and concat timing, warns on stderr over 1 MB, and refuses over 3 MB without modifying any existing output. Clips default to `target/screenshots/`, refuse frames of unequal size within one scenario, and refuse `--output` with more than one scenario.

Set `RIMZ_BIN=/path/to/rimz` to capture with a specific binary. Without it, `xtask` runs the current checkout through `cargo run --quiet -p rimz --bin rimz --features testkit -- ...`.

## Scripted playback

`sidebar play` is hidden and requires a `testkit` build. Checked-in stories live in `crates/rimz/scenarios/`: `pilot.scn` animates delegation, a countdown, an ask held by a layout freeze, its release, and completion beside the `dashboard` provider panels. The other files cover the former still scenes, including both clock glyph sets. Cards contain only state their provider can reach on a default configuration.

A measured Codex preset card with a `272k` usable window and no RimZ launch count shows Codex's own point over the inferred raw capacity (`257k/286k`) on compaction scale, with fill toward that point. Codex cards without a reported window show no context label or wall.

```sh
cargo run --quiet -p rimz --bin rimz --features testkit -- sidebar play crates/rimz/scenarios/pilot.scn --check
COLORTERM=truecolor env -u NO_COLOR cargo run --quiet -p rimz --bin rimz --features testkit -- sidebar play crates/rimz/scenarios/pilot.scn --frames "$TMPDIR/sidebar-frames" --motion 6s..9s --pixel auto
cargo xtask screenshot frames "$TMPDIR/sidebar-frames"
cargo xtask screenshot sheet "$TMPDIR/sidebar-frames" --window 6s..9s
cargo xtask screenshot clip "$TMPDIR/sidebar-frames" --window 6s..9s
cargo xtask screenshot scenario crates/rimz/scenarios/pilot.scn --at 17s -o "$TMPDIR/sidebar-ask.png"
```

To regenerate the committed README animation (`docs/rimz-pilot.gif`) from `crates/rimz/scenarios/pilot.scn`:

```sh
COLORTERM=truecolor env -u NO_COLOR cargo run --quiet -p rimz --bin rimz --features testkit -- sidebar play crates/rimz/scenarios/pilot.scn --frames "$TMPDIR/pilot-frames" --motion 0s..25s --pixel auto
cargo xtask screenshot clip "$TMPDIR/pilot-frames" --format gif -o docs/rimz-pilot.gif
```

On a terminal, `sidebar play <file.scn>...` plays inline with one fixed-width column per file. Columns must fit at launch; later resizes clip them. Space pauses, left/right seeks to a beat, `r` restarts, `h` hides the reserved status row, and `q`, Escape or Ctrl-C quits. Other input follows the pointer to the column's native input path. A saved file reloads at its current time; a bad save keeps the last good story playing and shows its parse error, even when the status row is hidden.

For agent review, `--at 17s` prints labelled physical rows, `--at 17s --ansi` emits raw ANSI for one file, and `--at 17s --section @coder#root` selects one card. `#root` selects a group and all its cards; other section names are `cockpit`, `providers`, and `chrome`. Process rows use `<process name>#<group label>`; padding has an empty label. Section filtering happens after full-frame layout. With `--at` or `--frames`, `--height N`, `--width N`, `--theme-mode auto|truecolor|256`, `--theme-scheme NAME`, and `--pixel auto|off` (default `off`) override rendering without editing the story; `--pixel auto` emits standalone kitty-graphics image blocks for referenced images in `.ansi` outputs, keeps frames whose only change is image content, and prints `▒` for image cells in plain text; when `NO_COLOR`, a `256` theme mode, or an environment without truecolor keeps it on cell art, it says so on stderr. `--frames` writes labelled text and `index.jsonl` with timestamps, beat labels, changed sections, and filenames; key frames and paints inside a `--motion` window retain `.ansi` files for colour review. Unchanged beat/deadline key frames remain in the index. Ordinary frames freeze cosmetic animation; `--motion 6s..9s` exports every paint in that window with animation enabled and its `.ansi` frame. A pipe without `--at`, `--frames`, or `--check` refuses before terminal output.

### Scenario format

A `.scn` is UTF-8 with one statement per line. An optional header precedes at most one preset, then `agent @handle kind [in #channel|worktree]` declarations (root by default), then non-decreasing timed beats. A `# ` starts a comment or trailing beat label; `#design` is a channel. Header defaults are the file stem, width 60, headless height 60, pets off, and a length three seconds after the last beat. Every beat must be strictly before the length. Durations accept `500ms`, `1.5s`, and `1m30s`.

```text
scenario review width 54 height 34 length 12s pets off glyphs unicode
agent @coder codex in #design
0s @coder runs "implement the parser" # opening
2s @coder spawns @fox claude "review the parser"
4s @fox done "looks good"
5s @coder asks "ship it?"
6s ui expand @coder
8s @coder answered
9s @coder done "shipped"
```

Presets are `empty`, `dashboard` (Claude and Codex provider panels with subscription windows and no agents), `fleet`, `provider`, `cockpit`, `focus`, `economy`, `reach`, `clocks`, `clocks-done`, `workflow` (a rowless queued run), `not-tracked` (the three reporting-gap reasons), and `redeem` (one stacked provider block per banked reset-credit marker state); declarations and beats may follow and address their handles. Use `glyphs nerd-font` for the alternate clock icons, or `pets <pet>` for a companion. Other agent verbs are `idle`, `waits <duration> ["reason"]`, `fails "reason"`, `leaves`, and `set context <pct>%|cost $<usd>|tokens <n>|call <fresh>/<cache_write>/<cache_read>/<output>|model <name>`. UI beats support `select`, `expand`, `collapse`, or `click @handle`, `key <key>`, and `scroll up|down [n]`. Handle-targeted UI beats address root cards, not spawned children; a child target is refused with its parent handle. Unknown names suggest a correction; undeclared handles and states the provider cannot reach are refused with a line, column and fix.

## Palette fixture frames

The palette snapshot suite (`crates/rimz/src/cli/palette/tests/fixtures.rs`) shares one static fixture table across its insta text snapshots and `.ansi` frame export. Set `PALETTE_FRAMES_DIR` when running `export_palette_fixture_ansi_frames` to write every coloured `palette-<fixture>@<size>.ansi` frame (each fixture at its pinned sizes) into that directory, then rasterize them with `cargo xtask screenshot frames`:

```sh
PALETTE_FRAMES_DIR="$TMPDIR/palette-frames" cargo xtask test --name export_palette_fixture_ansi_frames
cargo xtask screenshot frames "$TMPDIR/palette-frames"
```

Relative `PALETTE_FRAMES_DIR` paths resolve against the workspace root, matching `cargo xtask screenshot frames <dir>`. Without `PALETTE_FRAMES_DIR`, the test writes into a temporary directory and checks every exported file name, row count, reset terminator, and truecolor SGR sequence.

Both the sidebar line renderer and the palette fixture exporter serialize buffers through `rimz::tui::write_buffer_line_ansi`. That writer emits `Color::Reset` foreground cells as TokyoNight Night's default foreground (`#c0caf5`) and omits `Color::Reset` background so the screenshot SVG canvas supplies `#1a1b26`. Under the default colour theme every painted palette cell carries an explicit theme role colour, while unstyled cells (or any `Color::Reset` cell under a custom non-TokyoNight scheme) appear in those TokyoNight Night defaults.

Palette fixtures do not use `⧉` (`U+29C9`), and `↺` (`U+21BA`), `↻` (`U+21BB`), `⏸` (`U+23F8`), `⑂` (`U+2442`), and `⑃` (`U+2443`) are drawn as geometric primitives, so `fonts-noto-core` is not required to render them. Other glyphs absent from Cascadia Code NF (`↩`, `↪`, `↯`, `↳`, `⇥`, `⇧`, `⌫`, `★`, `☾`, `✕`, `✗`, `❄`) fall back through the screenshot font stack (`JetBrainsMono Nerd Font Mono`, `Noto Sans Symbols 2`, `Noto Sans Math`, and `DejaVu Sans Mono`).

## Fidelity

Live capture reads the multiplexer grid and renders it directly from ANSI into SVG; content, layout, ANSI colours, and glyphs are the review target. The frame matches Ghostty's 2× Retina geometry with Cascadia Code NF at 13pt and `adjust-cell-height = 2`: 26px glyphs, integer 15×32px cells, and 4px padding. A 60×60 frame is 908×1928px (`cols * 15 + 8` by `rows * 32 + 8`), and `rsvg-convert` rasterizes the SVG 1:1 without resizing. Full-size PNGs (`live`, `pane`, `scenario`, and `frames`, palette fixture frames included) carry a 144 DPI `pHYs` chunk (`5669` pixels per metre on both axes, unit `1`) directly after `IHDR` so viewers on 2× Retina displays open a 60×60 capture at its true 454×964pt size; half-scale contact sheets and temporary clip frames stay untagged (MP4 and GIF streams carry no pixel-density tag).

On macOS, 13pt × 2 gives 26 device pixels; Ghostty rounds Cascadia's advance (`26 × 1200 / 2048 = 15.234375px`) to 15px, and Cascadia's typo metrics give `round(26 × (1900 + 480) / 2048) + 2 = 32px` rows, since `adjust-cell-height = 2` adds two device pixels split evenly above and below the glyph. Default 2pt window padding becomes 4px.

The SVG renderer draws every code point of Box Drawing (`U+2500..=U+257F`), Block Elements (`U+2580..=U+259F`), Braille (`U+2800..=U+28FF`), and Legacy Computing eighth blocks (`U+1FB70..=U+1FB8B`), plus `↺` (`U+21BA`), `↻` (`U+21BB`), `⏸` (`U+23F8`), `⑂` (`U+2442`), and `⑃` (`U+2443`), as cell-aligned geometric primitives so rules, corners, spines, block meters, and status, reload, or branch icons join without seams. Background runs sit on integer cell boundaries. Bold uses the bold font weight without brightening ANSI 0 to 7, dim applies 0.5 foreground opacity after reverse video without touching the background, italic uses the italic face, and SGR 16-colour and 256-colour codes resolve through RimZ's vendored TokyoNight Night palette (0 to 15) plus the xterm 6×6×6 cube and grey ramp (16 to 255). Each non-geometric text cell is placed in its own positioned element so columns stay aligned and Cascadia programming ligatures do not form across cells.

Standalone kitty-graphics transmits (`a=t,f=100`, single or chunked) and `U=1` virtual placements (`a=p,U=1`) carried in an ANSI frame are embedded directly as base64 PNG `<image>` elements without decoding or re-encoding pixel data, matched to placeholder clusters (`U+10EEEE` plus row and column diacritics from `crates/rimz/src/pixel_wire.rs`, image id in 24-bit foreground RGB). One-row placements stretch to their cell box (`preserveAspectRatio="none"`), multi-row placements preserve aspect ratio centred and bottom-aligned (`preserveAspectRatio="xMidYMax meet"`), and partial placements (scrolled off or overwritten cells) clip to their present placeholder cells through nested `<svg overflow="hidden">` viewports with no document-global ids so contact sheets nest frames independently. Source image dimensions are read from the `IHDR` header (first 32 base64 characters) to choose the scaling filter: `image-rendering="pixelated"` (nearest) when enlarged and default smooth (bilinear) when shrunk. Placeholder cells without a transmitted image or valid placement draw as blank cells rather than passing `U+10EEEE` through the font.

Differences from Ghostty on macOS: FreeType/librsvg hints and anti-aliases differently from CoreText and blends in sRGB rather than Display P3; live captures (`screenshot live` and `screenshot pane`) receive no kitty image transmits from the multiplexer, so tmux placeholder cells and Zellij cursor-addressed meters, budget bars, and logos draw as blank cells (whereas scenario captures with `--pixel auto`, the default for `screenshot scenario`, embed the transmitted PNGs); Zellij live captures drop zero-width marks such as variation selectors before the renderer sees them; and glyphs absent from Cascadia Code NF 2407.24 fall back through Pango/fontconfig to JetBrainsMono Nerd Font Mono, Noto Sans Symbols 2, Noto Sans Math, or DejaVu Sans Mono (per-frame checks verify coverage for `⧉` when a frame uses it, while JetBrainsMono and CJK fonts such as `fonts-noto-cjk` are not probed).
