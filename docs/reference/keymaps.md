# Room keymaps

With `[room] style = "rimz"`, RimZ binds a room keymap in the multiplexer: normal-mode chords that work from any pane and across every mode RimZ manages (tmux copy mode and Zellij scroll and search modes included), a prefix layer, and sticky modes. `[keys] keymap` picks one of four bundled keymaps, `rimz`, `tmux`, `zellij` or `vim`, and `[keys.bind.<mode>]` tables override single keys on top of it. The [configuration guide](../guide/configuration.md#room-keymap) shows the settings; this page lists the vocabulary, the modes, and every bundled table. `rimz keys` prints the resolved keymap for your machine. Both `rimz keys` and the palette's [Keys tab](./cli/palette.md#keys) show the keymap in config; an open room keeps the bindings it last received until `rimz reload` runs or the room is opened again. tmux shares one key table across a server, so opening any tmux room rebinds every room on that server. The palette flags when a room differs from saved config, and `rimz doctor` shows what the room last bound against it.

The in-pane `[keys.sidebar]` keys are separate and stay the same under every keymap ([sidebar keys](../guide/configuration.md#sidebar-keys)). Keys and mouse inside the palette are fixed and documented in [the palette reference](./cli/palette.md#keys-and-mouse), except that the room's palette keys switch its tabs, and its other keys are not typed in a tmux popup and still act on the room on Zellij ([palette](./cli/palette.md#room-and-popup-targeting)).

## Choosing a keymap

| keymap | default prefix | scrollback | home for |
| --- | --- | --- | --- |
| `rimz` | `Alt+p` | `vi` | the sidebar-first keymap |
| `tmux` | `Ctrl+b` | `native` | tmux's default prefix table |
| `zellij` | `Ctrl+g` | `native` | Zellij's unlock-first preset, with locked as home |
| `vim` | `Alt+w` | `vi` | vim's `CTRL-W` window table |

- `keymap` defaults to `rimz`. Any other name warns `keys.keymap: expected rimz, tmux, zellij, or vim; using the rimz keymap`, and `rimz config set keys.keymap` refuses it.
- `[keys] prefix` unset takes the keymap's default prefix. A set prefix wins under every keymap and moves every `<prefix>` entry in the tables below. An invalid prefix warns and uses the keymap's default.
- `vim` uses `Alt+w` rather than vim's `Ctrl+w` because a room prefix is captured in every pane: `Ctrl+w` is delete-word in agent input boxes and shells. `Alt+w` keeps the same letter table behind the same `w`. Set `prefix = "Ctrl+w"` to get the real chord; `Ctrl+w Ctrl+w` then cycles panes, and delete-word reaches a pane only through a free prefix-mode key such as `[keys.bind.prefix] W = "pane.send_prefix"`, so `Ctrl+w W` sends `Ctrl+w`. Binding `Ctrl+w` itself there does nothing, since the configured prefix applies last.

## Keys

A key is one ASCII graphic character or one of `Left`, `Right`, `Up`, `Down`, optionally modified with one `Alt+` or `Ctrl+` (`meta`/`m` and `control`/`c` are aliases, and `-` may replace `+`), or a bare `Esc` or `Enter`. Case matters, except under `Ctrl`, where `Ctrl+B` means `Ctrl+b` since a terminal sends both as one byte. Arrows display as written (`Alt+Left`).

- Every normal-mode key needs a modifier, so a bare `Left` in `[keys.bind.normal]` is refused.
- The prefix is `Alt` or `Ctrl` plus one ASCII graphic character. An arrow prefix is refused.
- Ctrl chords that alias Enter, Esc, Tab or Backspace (`Ctrl+h`, `Ctrl+i`, `Ctrl+j`, `Ctrl+m`, `Ctrl+[`, `Ctrl+{`, `Ctrl+?`, `Ctrl+3`, `Ctrl+8`, case-insensitively) are refused in normal and prefix modes.

## Modes

| mode | entered by | sidebar label | after an action |
| --- | --- | --- | --- |
| `normal` | home; `mode.exit` | none | stays |
| `prefix` | `mode.prefix` | `PREFIX` | returns to normal |
| `pane` | `mode.pane` | `PANE` | a motion stays; any other action returns to normal |
| `tab` | `mode.tab` | `TAB` | a motion stays; any other action returns to normal |
| `resize` | `mode.resize` | `RESIZE` | a motion stays; any other action returns to normal |
| `move` | `mode.move` | `MOVE` | a motion stays; any other action returns to normal |

`mode.scrollback` enters the multiplexer's copy or scroll mode, labelled `SCROLL`. A mode action always switches to its mode. The motions are `pane.focus.*`, `pane.focus.next`, `pane.swap.*`, `pane.resize.*`, `tab.next`, `tab.prev`, `card.next`, `card.prev`, `worktree.next` and `worktree.prev`. An unbound key in prefix mode leaves the table on tmux and is swallowed; on Zellij it does nothing and the mode stays until `Esc`.

Every resolved normal-mode chord (the prefix chord included) is global across every mode RimZ manages. In `prefix`, `pane`, `tab`, `resize`, and `move`, a key the mode binds itself wins and global chords fill the rest (on Zellij, a global chord that does not switch modes returns to `locked` first, then acts). In tmux copy mode (`copy-mode`, `copy-mode-vi`, and view mode) and in Zellij `scroll`, `entersearch`, and `search`, global chords win over the mode's own bindings: on tmux, copy mode stays on the old pane; on Zellij, a global chord runs `ScrollToBottom`, returns to `locked` unless the action switches modes, and then acts. On tmux, the palette popup stays modal (see [the palette reference](./cli/palette.md#mouse) for outside-click behaviour on both multiplexers). Under native room style (`[room] style = "native"`), only the sidebar focus and zoom chords are bound, RimZ binds no prefix `?` (leaving the multiplexer's own key list there), and copy or scroll modes are left alone.

### Scrollback

- **`vi`**: on tmux RimZ sets global `mode-keys vi` and restores your prior value when the room keymap leaves it. On Zellij the scroll, search and enter-search modes get vi-like keys.
- **`native`**: on tmux `mode-keys` stays as you set it. On Zellij the scroll trio gets Zellij's stock keys, and every exit returns to locked: `j`/`Down` and `k`/`Up` scroll a line, `Ctrl f`/`PageDown`/`Right`/`l` and `Ctrl b`/`PageUp`/`Left`/`h` a page, `d`/`u` half a page, `e` edits the scrollback, `s` starts a search, and `Ctrl c`/`Esc`/`Enter` leave. In search, `n`/`p` find down and up, and `c`/`w`/`o` toggle case sensitivity, wrap and whole word.

A global chord takes its key from the copy or scroll mode it wins over, so that mode's own function on the key is gone. On tmux under the bundled keymaps: `Alt+x` (`card.close` in the `rimz` keymap) takes jump-to-mark; `Alt+1`..`Alt+9` take the repeat count of emacs copy keys, which the `tmux` and `zellij` keymaps keep; the `tmux` keymap's `Ctrl+b` prefix takes page up under vi copy keys and cursor left under emacs copy keys; the `zellij` keymap's `Ctrl+g` prefix takes clear-selection under emacs copy keys; and the `zellij` keymap's `Alt+l` takes cursor-centre-horizontal under emacs copy keys, which tmux 3.7 binds and 3.5 does not. On Zellij, the `tmux` keymap's `Ctrl+b` prefix takes `Ctrl b` from the stock scroll and search keys, where `PageUp` still pages up. To get a function back, set that normal key to `"none"` in `[keys.bind.normal]` (`"Alt+x" = "none"`), which removes the chord in every mode, or move a colliding prefix with `[keys] prefix`. On tmux, a stock copy-mode binding that RimZ replaced comes back at the next tmux server restart. A key that `rimz pane send --key` sends to a tmux pane in copy mode runs the copy table's binding of that key, a global chord's included.

## Actions

A binding value is an action name, `"none"` (removes the bundled key), or `{ run = "rimz ..." }`.

| action | tmux | Zellij |
| --- | --- | --- |
| `pane.focus.left` / `right` / `up` / `down` | `select-pane -L` / `-R` / `-U` / `-D` | `MoveFocus` |
| `pane.focus.next` | `select-pane -t :.+` | `FocusNextPane` |
| `pane.swap.left` / `right` / `up` / `down` | `swap-pane` with the neighbour in that direction, unless either is the sidebar | `MovePane`, unless the pane or its partner is the sidebar (for `left` on a tiled pane in a tab with a sidebar, a press right after a pane closes there also does nothing until Zellij reports the new layout) |
| `pane.split.right` / `down` | `split-window -h` / `-v` in the pane's directory; on the sidebar, [`rimz sidebar split`](./cli/sidebar.md#split-from-the-sidebar) | `NewPane Right` / `Down`; on the sidebar, `rimz sidebar split` |
| `pane.resize.left` / `right` / `up` / `down` | `resize-pane -L` / `-R` / `-U` / `-D` | `Resize Increase <direction>` |
| `pane.zoom` | `rimz pane zoom` | `rimz pane zoom` |
| `pane.close` | `kill-pane`, except on the sidebar | `CloseFocus`, except on the sidebar |
| `pane.send_prefix` | `send-keys` of the prefix, unless the pane is in a mode | `Write` of the prefix's bytes |
| `tab.new` | `new-window` in the pane's directory | `NewTab` |
| `tab.next` / `tab.prev` | `next-window` / `previous-window` | `GoToNextTab` / `GoToPreviousTab` |
| `tab.dashboard` | [`rimz tab dashboard`](./cli/tab.md) | same |
| `tab.terminal.1` .. `tab.terminal.9` | [`rimz tab terminal N`](./cli/tab.md) | same |
| `mode.prefix` / `pane` / `tab` / `resize` / `move` | `switch-client -T rimz-<mode>` | `SwitchToMode` |
| `mode.scrollback` | `copy-mode` | scroll mode |
| `mode.exit` | back to the root table | back to locked |
| `session.detach` | `detach-client` | `Detach` |
| `keys.help` | the [palette](./cli/palette.md#keys) on the Keys tab (`rimz palette --popup --mode keys`) | the palette on the Keys tab (`rimz palette --popup --mode keys`) |
| `palette.cards` / `commands` / `new_agent` | the [palette](./cli/palette.md#opening-it) on the Agents, Commands, or New tab | the palette on the Agents, Commands, or New tab |
| `card.next` / `card.prev` | `rimz sidebar walk next` / `prev` | same |
| `worktree.next` / `worktree.prev` | `rimz sidebar walk next` / `prev --worktree` | same |
| `card.slot.1` .. `card.slot.9` | `rimz sidebar slot N` | same |
| `card.last` | `rimz sidebar last` | same |
| `filter.needs_you` | `rimz sidebar filter needs-you --toggle` | same |
| `card.close` / `card.reopen` | `rimz sidebar close --from-pane` with the pressed pane / `reopen` | same |
| `tab.close` | [`rimz sidebar close --tab --from-pane`](./cli/sidebar.md#close-and-reopen) with the pressed pane | same |
| `sidebar.focus` | `rimz sidebar focus --toggle` | same |

`rimz keys --wait` is hidden and kept only for a user's own `run` binding.

On both backends, split, close and swap never act on the sidebar. A split pressed on the sidebar splits the work pane behind it instead: the tab's last focused work pane while it is still open there, else the first, with focus in the new pane, in that pane's directory; with no work pane beside the sidebar it does nothing. Two cases differ. On Zellij 0.44.x, split pressed on the sidebar can make no pane. On tmux, when the work pane is a member of a collapsed stack with other members, the new pane opens beside the whole stack, where the split key pressed in that member splits the member alone. Close and swap pressed on the sidebar do nothing, and a swap whose neighbour is the sidebar does nothing; a swap pressed in move mode stays in it. On Zellij, a left swap pressed on a tiled pane in a tab with a sidebar also does nothing in the moment after a pane closes there, until Zellij reports the new layout; a floating pane still swaps. Pressed on a work pane, each key starts no `rimz` process: on tmux it runs the plain tmux command, and on Zellij the [presence plugin](../guide/security.md#the-zellij-presence-plugin) performs the native action, a split through its `RunActionsAsUser` permission.

`card.close` closes the card of the pane it was pressed in, whatever the sidebar highlights, and a reopen can bring it back ([close and reopen](./cli/sidebar.md#close-and-reopen)). When that pane is the last working pane of its tab, the tab closes with it in the same step, unless it is the session's only tab. `tab.close` closes the tab of the pane it was pressed in without confirmation: each agent in it stops as `card.close` would stop it, so each reopenable one comes back on its own reopen, and then the tab closes in one step with every pane in it; the session's only tab closes pane by pane instead. Pressed on the sidebar or in the `dashboard` or `rimzd` tab, either key does nothing. `pane.send_prefix` sends the resolved prefix chord: `Ctrl+<c>` is one byte, the letter's code AND `0x1f` (`Ctrl+b` is byte 2), and `Alt+<c>` is `27` followed by the character (`Alt+w` is `27 119`). On tmux a pane in a mode, copy mode included, receives nothing, because a key sent there runs the mode's own binding of it.

## The card layer

The normal mode of `tmux`, `zellij` and `vim`:

| key | action |
| --- | --- |
| `Alt+j` / `Alt+k` | `card.next` / `card.prev` |
| `Alt+J` / `Alt+K` | `worktree.next` / `worktree.prev` |
| `Alt+?` | `filter.needs_you` |
| `Alt+n` | `palette.new_agent` |
| `Alt+0` | `tab.dashboard` |
| `Alt+1` .. `Alt+9` | `tab.terminal.1` .. `tab.terminal.9` |
| `Alt+;` | `card.last` |
| prefix | `mode.prefix` |

`zellij` adds `Alt+h` `pane.focus.left` and `Alt+l` `pane.focus.right`, Zellij's own stock chords. None of the three binds `Alt+t`, so an agent's own `Alt+t` reaches it.

## `rimz`

Prefix `Alt+p`, scrollback `vi`. Its pane and tab modes are empty.

| mode | key | action |
| --- | --- | --- |
| normal | the card layer, plus `Alt+h` / `Alt+l` | `pane.focus.left` / `right` |
| normal | `Alt+P` | `palette.commands` |
| normal | `Alt+/` | `palette.cards` |
| normal | `Alt+z` | `pane.zoom` |
| normal | `Alt+x` / `Alt+X` | `card.close` / `tab.close` |
| normal | `Alt+t` / `Alt+T` | `tab.new` / `card.reopen` |
| prefix | `p`, prefix | `palette.commands` |
| prefix | `/` | `palette.cards` |
| prefix | `z` | `pane.zoom` |
| prefix | `s` / `v` | `pane.split.down` / `pane.split.right` |
| prefix | `h j k l` | `pane.focus.*` |
| prefix | `H J K L` | `pane.swap.*` |
| prefix | `r` | `mode.resize` |
| prefix | `[` | `mode.scrollback` |
| prefix | `,` / `.` | `tab.prev` / `tab.next` |
| prefix | `x` / `X` / `u` | `card.close` / `pane.close` / `card.reopen` |
| prefix | `d` | `session.detach` |
| prefix | `?` | `keys.help` |
| prefix | `Esc` | `mode.exit` |
| resize | `h j k l` | `pane.resize.*` |
| move | `h j k l` | `pane.swap.*` |
| resize, move | `Esc`, `Enter` | `mode.exit` |

## `tmux`

Prefix `Ctrl+b`, scrollback `native`. Its pane and tab modes are empty.

| prefix key | action | tmux default |
| --- | --- | --- |
| prefix | `pane.send_prefix` | send-prefix |
| `"` / `%` | `pane.split.down` / `pane.split.right` | split-window |
| `c` | `tab.new` | new-window |
| `n` / `p` | `tab.next` / `tab.prev` | next-window, previous-window |
| `l`, `;` | `card.last` | last-window, last-pane |
| `1` .. `9` | `card.slot.N` | select-window |
| `o` | `pane.focus.next` | select-pane -t :.+ |
| `Left` `Down` `Up` `Right` | `pane.focus.*` | select-pane |
| `{` / `}` | `pane.swap.left` / `pane.swap.right` | swap-pane (tmux swaps by index, RimZ by direction) |
| `z` | `pane.zoom` | resize-pane -Z |
| `[` | `mode.scrollback` | copy-mode |
| `x` | `card.close` | kill-pane |
| `X` | `pane.close` | |
| `u` | `card.reopen` | |
| `d` | `session.detach` | detach-client |
| `?` | `keys.help` | list-keys |
| `:` | `palette.commands` | command-prompt |
| `w`, `f` | `palette.cards` | choose-tree, find-window |
| `j` / `k` | `card.next` / `card.prev` | |
| `J` / `K` | `worktree.next` / `worktree.prev` | |
| `N` | `palette.new_agent` | |
| `r` | `mode.resize` | refresh-client |
| `Esc` | `mode.exit` | |

- resize: `h j k l` and arrows `pane.resize.*`; `Esc`, `Enter` `mode.exit`.
- move: `h j k l` and arrows `pane.swap.*`; `Esc`, `Enter` `mode.exit`.

Not bound: `&`, `!`, `Space`, `,`, `$`, `.`, `'`, `(` and `)`, `0`, `]` and the other buffer keys, `q`, `t`, `i`, marks, rotate, `C-z`, layouts, the repeatable `M-` and `C-` arrow resizes, and menus. Of the vocabulary, `mode.pane`, `mode.tab`, `mode.move`, `filter.needs_you` (on `Alt+?` only), `tab.close` and `sidebar.focus` have no prefix key.

### Your tmux prefix

tmux checks the session `prefix` and `prefix2` options before any key table, so a tmux prefix equal to a key RimZ binds in normal mode would never reach RimZ. When the global `prefix` or `prefix2` equals such a key, RimZ records the value once in the server option `@rimz_prefix` or `@rimz_prefix2` and sets the option to `None`. When a later apply no longer binds that key (native style, another keymap or another prefix), RimZ restores the recorded value and removes the marker. A tmux prefix that collides with nothing is left alone. Only a global prefix (`set -g prefix`) is checked; a session-local prefix keeps winning over RimZ's key.

## `zellij`

Prefix `Ctrl+g`, scrollback `native`. Locked is home, as in Zellij's unlock-first preset.

| mode | key | action |
| --- | --- | --- |
| prefix | prefix, `Esc`, `Enter` | `mode.exit` |
| prefix | `p` / `t` | `mode.pane` / `mode.tab` |
| prefix | `r` / `m` / `s` | `mode.resize` / `mode.move` / `mode.scrollback` |
| prefix | `d` | `session.detach` |
| prefix | `/` / `:` | `palette.cards` / `palette.commands` |
| prefix | `x` / `u` | `card.close` / `card.reopen` |
| prefix | `?` | `keys.help` |
| pane | `h j k l`, arrows | `pane.focus.*` (stays) |
| pane | `p` | `pane.focus.next` (stays) |
| pane | `n`, `r` / `d` | `pane.split.right` / `pane.split.down` |
| pane | `x` / `X` | `card.close` / `pane.close` |
| pane | `f` | `pane.zoom` |
| tab | `h`, `k`, `Left`, `Up` | `tab.prev` (stays) |
| tab | `l`, `j`, `Right`, `Down` | `tab.next` (stays) |
| tab | `n` | `tab.new` |
| tab | `1` .. `9` | `card.slot.N` |
| resize | `h j k l`, arrows | `pane.resize.*` (stays) |
| move | `h j k l`, arrows | `pane.swap.*` (stays) |
| pane, tab, resize, move | `Esc`, `Enter` | `mode.exit` |

Not bound: tab close, rename, sync and break; floating, embed, pin and frame toggles; swap layouts; `Alt+i`, `Alt+o`, `Alt+f`, `Alt+[`, `Alt+]`, `Alt+=`, `Alt+-`; and the session-manager plugins. Of the vocabulary, `pane.send_prefix`, `tab.close` and `sidebar.focus` are unbound.

## `vim`

Prefix `Alt+w`, scrollback `vi`. Its pane and tab modes are empty.

| prefix key | action | vim |
| --- | --- | --- |
| prefix, `w` | `pane.focus.next` | `CTRL-W CTRL-W`, `CTRL-W w` |
| `h j k l`, arrows | `pane.focus.*` | `CTRL-W h/j/k/l` |
| `p` | `card.last` | `CTRL-W p` |
| `H J K L` | `pane.swap.*` | `CTRL-W H/J/K/L` |
| `s`, `n` / `v` | `pane.split.down` / `pane.split.right` | `CTRL-W s`, `n` / `v` |
| `c`, `q` | `card.close` | `CTRL-W c`, `q` |
| `o` | `pane.zoom` | `CTRL-W o` |
| `t` / `T` | `tab.next` / `tab.prev` | `gt` / `gT` |
| `e` | `tab.new` | `:tabedit` |
| `N` | `mode.scrollback` | `CTRL-W N` in a terminal |
| `:` / `/` | `palette.commands` / `palette.cards` | command line, search |
| `r` | `mode.resize` | |
| `u` | `card.reopen` | |
| `d` | `session.detach` | |
| `?` | `keys.help` | |
| `Esc` | `mode.exit` | |

- resize: `h j k l` and arrows `pane.resize.*`; `<` left, `>` right, `+` down, `-` up; `Esc`, `Enter` `mode.exit`.
- move: `h j k l` and arrows `pane.swap.*`; `Esc`, `Enter` `mode.exit`.

Not bound: vim's `CTRL-W W`, `x` (exchange), `r` (rotate), `T` (move to a new tab), `=`, `_` and `|`, and the `CTRL-W CTRL-<letter>` variants. Here `r` and `T` carry the RimZ actions in the table above. Of the vocabulary, `pane.close`, `pane.send_prefix`, `mode.pane`, `mode.tab`, `mode.move`, `card.slot.1` .. `card.slot.9`, `tab.close` and `sidebar.focus` are unbound.
