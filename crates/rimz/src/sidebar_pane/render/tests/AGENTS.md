# Sidebar drawing tests

Local contract for `crates/rimz/src/sidebar_pane/render/tests/`. Extends [render/AGENTS.md](../AGENTS.md).

- Golden full screens through `assert_snapshot` in [`mod.rs`](./mod.rs), never `insta` directly (it scrubs live durations and ages).
- When a change can move a colour, assert it through `snapshot_to_bytes_with_alert_and_ui` or a style check (`assert_snapshot` checks rendered text only).
- Test any line that admits elements by width at each element's drop width and one column either side, plus a one-column walk down from its widest width asserting that everything drawn at a width stays drawn at every wider width.
