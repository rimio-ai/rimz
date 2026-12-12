# Sidebar drawing

Local contract for `crates/rimz/src/sidebar_pane/render/`. Extends [sidebar_pane/AGENTS.md](../AGENTS.md).

- Draw what the snapshot resolved (`SidebarProviderPanel::budget`, `SidebarRow::call_split`), and never re-read windows, credits, or the usage blob.
- A new mark, line, or chip gets its own `Component` variant even when an existing one already resolves to the tone it wants: borrowing another role's token lets that role's retune recolor the new element.
- A new message is a footer chip with its own short form, never a row, and its full reason goes to `rimz doctor`.
- Measure the painted width of text the renderer did not format itself (a product name, a theme override, an account label) with `text_width` in [`render/layout.rs`](./layout.rs), never `chars().count()`: wide or zero-width characters misplace every cell and click target after them.
- A line reads its width tier from `RowCtx::tier`, measured on `content_width`, and never recomputes `Tier::for_width` from the pane width, so every line in a frame degrades at the same column.
- A render change updates the frames in [docs/interface/sidebar.md](../../../../../docs/interface/sidebar.md) drawn from the moved `.snap` files and each hand-drawn frame there that shows the changed line, found by grepping the page for the line's glyph, the [docs/guide/sidebar.md](../../../../../docs/guide/sidebar.md) sentence that lists the changed line's elements in on-screen order, and, for what a click or key does, that input's row in the interface page's input table.

## Tests

- Render tests golden a full screen through the `assert_snapshot` helper in [`render/tests/`](./tests/mod.rs), never `insta` directly: the helper scrubs live durations and ages, so a frame never fails on elapsed time.
- `assert_snapshot` goldens hold rendered text only (`snapshot_to_screen` reads `vt100::Screen::contents()`); a change that can move a colour asserts it through `snapshot_to_bytes_with_alert_and_ui` or a style check, because no text golden catches a colour drift.
- Before a render change, list every frame `rg -l '<glyph or text>' --glob '*.snap'` returns, with the glyph's Unicode and Nerd Font forms (`GLYPH_CATALOG` in `theme/glyphs.rs`) both in the pattern, and narrow the list by reading each card, since width tiers move elements between lines. Preset cards and the `app::play` filmstrip escape that grep, and `insta` stops at a test's first failing frame, so once the change builds, run `INSTA_FORCE_PASS=1 INSTA_UPDATE=new cargo xtask test 'sidebar::scenario'` and the same over `'sidebar_pane'`, review each `.snap.new`, then `cargo insta accept`. Journey tests wait on rendered text and escape both, so also run `rg -l '<text>' crates/rimz/tests/integration/journey` for each line the change moves or removes.
- A line that admits elements by width is tested at each element's exact drop width and one column either side, and by a walk down from its widest width, one column at a time, that asserts each element drawn at a width is drawn at every wider one.
