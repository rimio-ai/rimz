# Sidebar drawing

Local contract for `crates/rimz/src/sidebar_pane/render/`. Extends [sidebar_pane/AGENTS.md](../AGENTS.md); [tests/AGENTS.md](./tests/AGENTS.md) extends this one for render tests.

- Draw what the snapshot resolved; never re-read raw windows, credits, or the usage blob.
- Give each new mark, line, or chip its own `Component` variant instead of borrowing another role's token, even when the tone matches.
- Measure text the renderer did not format itself with `text_width` in [`layout.rs`](./layout.rs), never `chars().count()`.
- Read a line's width tier from `RowCtx::tier` (measured on `content_width`), never by recomputing `Tier::for_width` from the pane width.
- When a change alters visible output, update every matching frame in [docs/interface/sidebar.md](../../../../../docs/interface/sidebar.md) (`.snap`-derived and hand-drawn), its element-order sentence in [docs/guide/sidebar.md](../../../../../docs/guide/sidebar.md), and the interface input table if click or key behaviour changes.
- When a change moves or removes rendered text or glyphs, grep `*.snap` for both Unicode and Nerd Font forms (`GLYPH_CATALOG` in [`theme/glyphs.rs`](../../theme/glyphs.rs)) and `crates/rimz/tests/integration/journey` for the text; once it builds, refresh all affected goldens (including preset and `app::play` frames) with `INSTA_FORCE_PASS=1 INSTA_UPDATE=new cargo xtask test` over `'sidebar::scenario'` and `'sidebar_pane'`, review each `.snap.new`, then run `cargo insta accept`.
