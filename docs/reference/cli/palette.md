# Palette

`rimz palette` searches the room's live cards, runs commands on them, and launches new agents. The footer shows the exact `rimz` command `Enter` runs. Run it in the current terminal, or open it over your work:

```sh
rimz palette
rimz palette --popup
rimz palette --popup --mode commands
rimz palette --popup --mode new --new-worktree
rimz palette --popup --repeat
```

| Flag | Meaning |
| --- | --- |
| `--mode MODE` | Seed the query: `cards` (default, no prefix, Agents tab), `commands` (`>`), `worktrees` (`#`), or `new` (`+`). |
| `--new-worktree` | With `--mode new`, seed `-w --from-trunk` in the query with the cursor placed ahead of the flags. |
| `--repeat` | Replay this room's [last palette launch](#repeat-the-last-launch) inside the palette view, or open New mode with a notice when no record exists. Conflicts with `--mode` and `--new-worktree`. |
| `--session-name S` | Address room `S` instead of the current room. |
| `--from-pane PANE` | The opener's pane, whose card [commands mode](#commands) targets until the selection moves, and which [New mode](#launch-an-agent) uses for the default checkout. |
| `--popup` | Open in a centred multiplexer popup. |
| `--client NAME` | The attached tmux client to open the popup on. Requires `--popup`. tmux only. |

The global `--mux tmux|zellij` picks the backend.

The popup is centred over the room's panes on tmux and Zellij and sized per axis at 60% of the width and 50% of the height, at most 160 by 40 cells and at least 100 by 24, or the whole pane area when that is smaller. The size counts the border, so the palette's content is two cells smaller each way. The four [`[theme.display.popup]`](../../guide/theme.md#popup-size) settings change the target and the ceiling at the next open, and a ceiling set below the floor wins. When the pane area cannot be read, the popup opens at the two percentages alone. The popup closes when the palette exits.

The command installs no keybinding. Under `[room] style = "rimz"`, bundled [room keymaps](../keymaps.md) bind keys to open `cards`, `commands`, and `new`. The sidebar's default [sidebar keys](../../guide/configuration.md#sidebar-keys) open the popup with `:` (commands), `o` (new agent), `O` (new agent in a new worktree), and `.` (repeat the last launch).

## Frame and layout

The palette draws four vertical regions across two width classes, using RimZ's shared [theme](../../guide/theme.md) roles (under `NO_COLOR`, all cells stay uncoloured while keeping brackets, markers, and bold or underlined emphasis):

- **Tab row (row 0)** shows `[Agents]`, `+ New`, and `> Commands` with the active tab in brackets, and the room name right-aligned when it fits. The `#` worktrees sub-view keeps `[Agents]` active; New mode and its pickers and text fields keep `[+ New]` active.
- **Input line (row 1)** shows the mode character (`>`, `#`, or `+`, none for Agents), the editable query (or `+ <query> › <field>: ` while a New-mode picker or inline text field is open, or `+ <query> › plan` in the plan view) with a block cursor (`█`) while typing (hidden while checking, launching, or showing a launch question or refusal), and the matching row count on the right (omitted in `name` and `prompt` text fields, the plan view, and while launch data is loading). When editable text exceeds the available width, its start scrolls left behind `…` while the mode character and field breadcrumb stay fixed; in a picker, text field, or plan view, the query prefix ahead of `› <label>` truncates with `…` (or drops) before squeezing the rest of the line.
- **Body** splits side by side at width 80 and wider: the list takes `round(width * 0.58)` columns (including a 1-column right gutter that displays `↑` or `↓` when rows lie off-screen), followed by `│` and a details pane on the right. At height 20 and taller, a horizontal top rule (`─…┬…─`) separates the input line from the body. Below width 80, the list takes the full width and the details pane folds into a single-line summary strip above the footer. List-area takeovers (`THE LAUNCH ASKS` and `THE LAUNCH REFUSED`) replace the list while keeping the details form at width 80 and wider, and take the full body width below width 80. Full-width body views such as the plan view take the whole body width with plain horizontal rules (`───`) at width 80 and wider and omit the summary strip below width 80.
- **Bottom line and footer (rows h-2 and h-1)** show an active notice on row `h-2` when one is present, otherwise the bottom rule (`─…┴…─`, or `───` for full-width body views) at width 80 and wider or the summary strip below width 80. Row `h-1` is the footer with the exact command and state key hints, the revalidation check spinner while checking on `Enter`, or the launch spinner while a launch child is running.

The minimum terminal size is 32 columns by 8 rows. Below that, the palette draws `palette needs 32x8` and `(now WxH)` while keys keep working. Terminal resizes redraw immediately at the new size, recomputing size class, list width, top rule, and fold while preserving mode, active picker or text field, query or field text, typing or navigating state, selection, notices, and re-clamped list and input scroll offsets. tmux does not resize a `display-popup` after opening, so live resize applies in a terminal and in Zellij floating panes.

## Modes, matching, and rows

The first character of the query selects the mode. `--mode` only seeds that query: erasing its prefix returns to Agents.

| Query | Mode | Enter |
| --- | --- | --- |
| no prefix | Agents (`--mode cards`) | Focus the selected pane, or reopen a paneless reopenable launched child with `rimz agents resume @<session id>`. |
| `#` | Worktrees (`--mode worktrees`) | Focus the worktree group's first live card. |
| `>` | Commands (`--mode commands`) | Run the selected command. |
| `+` | New (`--mode new`) | Launch the selected profile or recent combination with the query's flags ([Launch an agent](#launch-an-agent)). |

Matching uses a case-insensitive scorer with three match classes: word hit (a contiguous run at the start of a field or right after whitespace, `-`, `_`, `/`, `.`, `@`, or `#`), contiguous (a contiguous run inside a word), and scattered (a non-contiguous subsequence). Scattered matches count only in identity fields (handle or program, pet name, provider kind, worktree, worktree `PR #N` meta, branch, `#PR`, command text, profile name, model name/id/alias, recent combination tokens, option labels, and place names) and never in prose fields (card descriptions, profile descriptions, or picker detail labels). Both a row's winning field and row order are decided by match class first, then field priority, then score, preserving source order on ties. Only the winning field's matched characters are highlighted (in `accent` bold, or bold and underlined under `NO_COLOR`). When the winning field is not normally shown on a row, that field replaces the row's description or secondary slot (`#worktree`, `branch <branch>`, `#N`, pet name, or a framed description excerpt for a profile).

- **Agents**:
  - **Row:** one line per row with `▶` on the selected row, handle or program, provider kind in its brand tone, description, and right-aligned status (`running`, `success`, `idle`, and so on). Processes show their program and `idle`, `busy`, or `stuck` with no kind. Paneless reopenable children carry a `↳ ` prefix before their name.
  - **Search order:** handle (or program), pet name, provider kind, worktree, branch, `#PR`, and description in that priority order within the same match class (description requires a word hit or contiguous run); ties keep the room snapshot's order.
  - **Details and strip:** the details pane shows the handle and kind, status (plus `no pane · Enter reopens it in its parent's subagent zone` for a paneless child), wrapped description, `where` (`#worktree · branch <branch>`), `pr` (`#N`), and `pet` when known; the small strip shows `#worktree · branch <branch> · <status>` (or `process · #worktree · <status>`, or the no-pane sentence). A child running in another lane than its parent shows that lane's worktree with its PR number, or the lane name alone when the room lists no worktree for it, beside the child's own branch.
  - **Description source:** the agent's launch description, else its task, else its first prompt (or a process's command detail).
  - **Which rows are listed:** every row with a live pane (including pane-backed children and processes) plus every paneless launched child whose recorded session can resume (a real session id, a recorded worktree, and a provider that resumes that id). Provider-native children, paneless children whose recorded session cannot resume, and ended root cards do not appear; ended root cards stay available through [`rimz agents resume`](./agents.md#resume-agents).
  - **Refresh:** the list refreshes about every two seconds and keeps the selected row while it stays present, including when a card moves from a pane or provisional id to its session id as the agent registers.
- **Worktrees (`#`)** lists one `#<worktree>` row under a `WORKTREES` header for each group with at least one live-pane card (including `#root` and external checkouts), showing `PR #N` when present and the card count. Search matches `#<worktree>`, `PR #N`, and branch in that priority order within the same match class. The details pane lists the worktree, `PR #N` when present, branch, and each card in the group; the small strip shows `branch <branch> · <first card>`. Focusing a worktree card does not change a shell's directory.
- **Commands (`>`)** and **New (`+`)** are detailed under [Commands](#commands) and [Launch an agent](#launch-an-agent).

## Keys and navigation

The palette starts in **typing** state, where printable keys filter or edit the field. Pressing `Esc` on a list or picker enters **navigating** state: the block cursor hides, the query dims, a `j/k` badge appears beside the count on the input line, and plain `j` and `k` move the selection. On a list, `/` returns to typing without inserting text, and any other printable returns to typing and inserts itself; inside a picker, any printable other than `j` and `k` returns to typing and filters.

| Key | List, typing | List, navigating | Picker, typing | Picker, navigating | Text field (`name`, `prompt`) | Plan view | Checking | Launching | Launch asks | Launch refused |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| printable | Insert into the query (a first `+`, `>`, or `#` switches mode). | `j`/`k` move; `/` types; any other types and inserts. | Filter choices. | `j`/`k` move; any other types and filters. | Insert into the field. | `j`/`k` scroll; others ignored. | Held. | Ignored. | `y` answers yes; `n` answers no; `j`/`k` move; others ignored. | `j`/`k` move; others ignored. |
| `Up`/`Down`, `Ctrl-p`/`Ctrl-n`, `Ctrl-j`/`Ctrl-k` | Move selection (inert while launch data is loading). | Move selection. | Move choice. | Move choice. | No action. | Scroll plan. | Held. | Ignored. | Move choice. | Move choice. |
| `PgUp`/`PgDn` | Page selection. | Page selection. | Page choices. | Page choices. | No action. | Page plan. | Held. | Ignored. | Ignored. | Ignored. |
| `Enter` | Run the selected action, revalidate and launch in New mode, or retry a failed launch (inert while pending, blocked, or loading). | Same. | Apply choice to the query and close picker. | Same. | `name`: apply and close (inert if invalid). `prompt`: apply, revalidate, and launch (inert if blocked). | Revalidate and launch once loaded (inert while loading or on error). | Held. | Ignored. | Send the highlighted answer. | Run the highlighted row (back, resume, or retry with `--existing`). |
| `Tab` | In New mode: open the `model` picker (no action in other modes). | Same. | Apply choice and move to the next available field. | Same. | Apply text and move to the next available field. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Shift-Tab` | In New mode: open the `prompt` field (no action in other modes). | Same. | Apply choice and move to the previous available field. | Same. | Apply text and move to the previous available field. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Esc` | Enter navigating state (close directly in empty, error, or loading states). | Close the palette. | Enter navigating state. | Cancel picker and return to the list (navigating). | Keep typed text in the query and return to the list (navigating). | Return to the previous list, form, or picker. | Cancel the check and stay in the form. | Ignored. | Answer no. | Return to the form. |
| `Backspace` | Erase before the cursor (erasing the mode prefix returns to Agents; stops at `+` while flags remain after the cursor). | Return to typing and erase. | Erase filter character; on an empty filter, cancel picker and restore list input mode. | Same. | Erase character. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Ctrl-u` | Clear the query (keeping the mode prefix). | Clear and return to typing. | Clear the picker filter. | Clear filter and return to typing. | Clear the field. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Ctrl-o` | In New mode on a launchable draft: open the [plan view](#plan-view). | Same. | Open the plan view for the highlighted draft. | Same. | Open the plan view when the draft is launchable. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Ctrl-s` | In New mode: pin or unpin the combination `Enter` launches. | Same. | No action. | No action. | No action. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Ctrl-x` | In New mode: forget the selected recent row (and its pin if pinned). | Same. | No action. | No action. | No action. | Ignored. | Held. | Ignored. | Ignored. | Ignored. |
| `Ctrl-c` | Close without running anything. | Close without running anything. | Close without running anything. | Close without running anything. | Close without running anything. | Close without running anything. | Close without launching. | Close and leave the detached launch child running. | Close the palette; dropping the answer channel declines the launch. | Close without launching. |

Both tmux popups and Zellij floating panes deliver `Ctrl-j` (`0x0A`) and `Ctrl-k` (`0x0B`) as themselves under both native and RimZ room styles while keeping `Enter` distinct (`0x0D`), so both keys move selection in lists and pickers unless an outer terminal shortcut, custom multiplexer config, or user `[keys.bind.*]` override intercepts them first. There is no mouse interaction.

## Footer, notices, and empty states

The footer prints `$ ` and the exact command `Enter` runs in `accent` (or `$ rimz agents explain ...` in the loaded plan view), `nothing to run` in `muted` when nothing is selectable, the muted command when `Enter` is pending, blocked, or in an errored plan view, the revalidation spinner while checking on `Enter`, or the launch spinner while a launch is running. Key hints sit on the right:

- List typing states lead with the `Enter` hint (in New mode: `⏎ launch  ⇥ options  ⇧⇥ prompt  ^o plan  ^s pin|unpin  esc for j/k`, omitting `^o plan` until a fresh preview settles and adding `^x forget` on recent rows; after Enter revalidation surfaces a new warning: `⏎ launch anyway  esc for j/k`; in failed state: `⏎ retry  ⇥ options  esc for j/k`), or the pending/blocked hint (`finish --model`, `finish the flag`, `close the quote`, `fix the flag`, `fix the flag to launch`, `fix the name`, `⌫ erase`, or `esc close`).
- Navigating states lead with the `Esc` consequence (`esc close` on lists, `esc cancel` in pickers), followed by the `Enter` hint (or blocked hint), `⇥ options` / `⇥ next`, `^o plan` (in New mode once a fresh preview settles), `/ type` (lists), and `j k move`.
- Pickers lead with `⏎ pick  ⇥ next  ⇧⇥ back  esc for j/k`; `name` leads with `⏎ done  ⇥ next  esc done` (or `fix the name  esc done` when invalid); `prompt` leads with `⏎ launch  ⇥ next  esc done` (or the active block hint).
- The plan view shows `$ rimz agents explain ...` in `accent` with `esc back  ↑↓ scroll  ⏎ launch` once loaded, the muted explain command with `esc back` on error, and the active New-mode footer while loading. Checking on `Enter` shows `<spinner> checking <profile> [on <model>]…` with no hints.
- `THE LAUNCH ASKS` shows the active launch command in `accent` with `⏎ choose  y yes  n no`. `THE LAUNCH REFUSED` shows the highlighted row's exact command (`back to the form` shows the current launch command; resume shows the launcher's resume command; retry shows the launch command with `--existing`) with `⏎ <verb>  esc back` (`back`, `resume`, or `launch fresh`).

To fit narrow panes, the footer may use its last column and follows a fixed order: keep every hint while shortening any trailing `--prompt` value at its end (re-quoted with `…`, down to `'…'`), then drop hints from right to left while protecting the state's first hint, then collapse `--prompt` to `'…'` and truncate the command (cutting the end of a single `@handle`/`tmux:`/`zellij:` target after `$ rimz <subcmd> <verb>` when a middle cut would chop the verb, and otherwise cutting the middle with `…`) down to a 24-column command floor. Only when protecting the first hint would leave fewer than 24 columns for the command is the first hint dropped, leaving the command to fit alone.

Messages that keep the list visible use the single notice line above the footer (replacing the bottom rule or strip):

- `✗` (`alarm`): blocking draft parse errors, preview resolver refusals, popup-refused flags, interior NUL bytes, invalid agent or worktree names, `--new-pane` (`the palette cannot split a pane; run it in a shell or drop it for a new tab`), failed actions (`✗ <exit status and first stderr line>`), failed launches (`✗ launch failed: <error line>`), work-in-progress launch refusals (`✗ <name> has work in progress; the launch refused`), pin/forget write errors, and Commands room snapshot read errors (`✗ reading the room: <error>`).
- `⚠` (`warn`): non-blocking launch warnings (unknown model with nearest suggestion, checked effort mismatch or `max` lowering, model taking no effort, `--fast`/`--no-fast` on a provider without fast mode), new warnings surfaced by Enter revalidation (`⚠ new since you looked: <short warning>`), preview errors (`⚠ preview failed: <reason>; ⏎ still launches`), active launch questions (`⚠ <profile> is waiting on your answer; nothing has changed yet`, shortened to `⚠ waiting on your answer; nothing has changed yet` on narrow panes), flags removed by a picker choice, skipped pins or unreadable history on New-mode load, and empty `--repeat` (`⚠ no palette launch to repeat in this room; pick one here`).
- Unprefixed (`muted`): pin, unpin, and forget confirmations (`pinned <combo>`, `unpinned <combo>`, `forgot <combo>`, `forgot <combo> and removed its pin`), and declined launch confirmations (`launch aborted; nothing changed`).

Blocking errors and picker notices override transient notices while they apply. Action, pin, pick, and declined launch notices clear on the next edit or move; launch failure notices stay across query edits (yielding temporarily to parse errors or picker notices) and clear when selection moves to another row, a recent is forgotten, or a new launch starts.

States with no list rows explain themselves wrapped in the list area (with an empty details pane and strip):

| State | List message | Footer |
| --- | --- | --- |
| Unpublished room (Agents, Worktrees) | `` no sidebar has published this room yet; run `rimz sidebar repair` `` (`warn`; the palette does not start a sidebar) | `nothing to run` · `esc close` |
| Room snapshot read error (Agents, Worktrees) | `reading the room: <error>` (`alarm`) | `nothing to run` · `esc close` |
| Published room with no cards | `no cards yet` (`muted`) | `nothing to run` · `esc close` |
| No matching rows | `no matching card` / `no matching worktree` / `no matching command` / `no matching profile` (with `; did you mean <name>?` when a profile name is close) / `no matching place` / `no matching effort` / `no matching option` (`muted`) | `nothing to run` (list) or current command (picker) · `⌫ erase`, `esc for j/k` |
| New mode, no live room | `` no live RimZ room `SESSION`; run `rimz start` first or enter one with `rimz attach` `` (`warn`) | `nothing to run` · `esc close` |
| New mode, machine config load error | `loading machine config: <error>` (`alarm`) | `nothing to run` · `esc close` |
| New mode, loading over 150 ms | `loading profiles…` (`muted`) | `nothing to run` (`muted`) · `esc close` |

## Startup

The palette clears its alternate screen directly without sending an `ESC[6n` cursor-position query, so startup never stalls waiting for a terminal reply. Agents, Commands, Worktrees, and `--popup` read only `config.toml` and `theme.toml` rather than scanning Markdown agent, team, pack, workflow, or skill definitions, and probe `tput` for truecolor only when `NO_COLOR` is unset and `[theme] mode` resolves to `auto`.

Opening in `+` mode (`--mode new`) starts loading the live-room check, strict machine config and definitions, profiles, model catalog, folded launch history, and owned worktrees on a background thread and draws the initial launch frame immediately before reading the room snapshot or waiting on launch data. Typed filter text is kept while loading, `Enter` and movement keys stay inert until data lands, `loading profiles…` appears only if loading takes at least 150 ms, and the first matching row is selected on arrival.

## Launch an agent

The `+` mode is a single screen: a list on the left, a live launch form backed by a background resolution preview on the right (or a `⇥ …` summary strip below width 80, replaced by the first warning when a preview reports any), and pickers and inline text fields that edit flags inside the query. The query is the only place an option edit lives; the form, strip, and footer are derived from the selected row, the query, and the matching preview result on every draw.

### List, recents, pins, and filtering

New mode groups rows under `RECENT` and `PROFILES` headers with content aligned at column 3 (leaving column 1 for `★` on pins and `✓` in pickers) and row counts right-aligned on `RECENT` and `PROFILES` when more than one header shows. When a filter matches a profile name exactly, that profile's exact recents and profile row lead under a single `BEST MATCH` header (without a row count), and `RECENT` and `PROFILES` each appear at most once below for fuzzy matches:

- **`RECENT`** lists pinned combinations from `[[palette.pins]]` in config order marked with `★`, followed by the top 5 unpinned combinations by frecency when the filter word is empty (or every matching recent while filtering). Each row shows `<profile> · <model> · <effort>` (plus non-default `fast`, `mode`, or `harness` tokens) on the left and provider, launch count (`×N`), and short age on the right (dropping age, then count on narrow panes). Unambiguous model aliases from the catalog fold into one row at read time, summing launch counts and origin breakdowns and keeping the newest timestamp; an alias shared by two catalog entries is left unfolded.
- **`PROFILES`** lists standalone profiles (`rimz agents profiles`, excluding team roles) with `<kind> · <catalog model> · <effort>` (or a framed description excerpt when a match wins on description).

Only the first bare word of the query filters the list; an exact match on a profile name ranks that profile's recents and profile row above fuzzy matches. The remaining tokens after that filter word are launch flags or a prompt applied to whichever row is selected, so moving selection carries typed flags across rows.

- **`Ctrl-s`** pins or unpins the combination `Enter` would launch (folding model aliases and dropping fields equal to the profile's defaults) in `config.toml` and updates the list in place.
- **`Ctrl-x`** forgets every member key folded into the selected recent row (and removes its pin if pinned) and updates the list in place.

If a pin in `config.toml` is skipped on load, the first skipped pin appears as a `⚠` notice; if `combinations.json` cannot be read, pins still appear and a `⚠ launch history could not be read; recents are hidden` notice explains why recents are omitted. This load notice appears only in New mode and stays queued behind an empty `--repeat` notice until the first edit or move clears it.

### Query, form, and pickers

With an empty flag tail after the filter word, no parser runs and the selected row's fields and opener checkout populate the form directly. Otherwise the palette parses `agents launch <selected profile> <rest>` through the shared CLI launch draft grammar (a pasted `rimz agents launch` or `rimz agents` prefix is accepted). Recorded recent-row fields apply first and typed query flags replace them per slot, except that a bare typed `--model` or `--tier` does not inherit the row's recorded effort or fast mode (the model picker writes compatible row effort and fast flags explicitly when the query sets none of its own). A second bare word is the prompt (`+ brain 'fix the footer'`); multiple unquoted bare words report `✗ quote a prompt of several words, or press ⇧⇥`.

The details pane shows the profile's name, the effective provider (from the resolved preview once it lands, otherwise from the chosen model or harness, coloured by that provider's brand while the profile's own kind stays on the `PROFILES` row), wrapped description (up to 5 lines, omitted while a launch failure block is shown below the form), a horizontal rule, the launch form, a warnings block below the form when the preview reports warnings (hidden with no rule when empty), and (for recent rows when no picker or launch block is active) pin location and launch counts (`N launches · P palette, S shell` and `last <age>`). Each form row shows the value the launch will use, a right-aligned muted source when a configuration layer or account rule set it (`profile`, `<kind> default`, `<model> default`, `tier <name>`, `machine`, `room pin`, `project`, `--account`, or `default`), a muted `← <baseline>` tag when a flag replaced the profile's value or RimZ remapped the requested value (except `prompt` and `also`), and `⚠` after the value when RimZ remaps what was asked or flags an issue on that row. When space between a row's value and its right-aligned tag would drop below two cells, the right-aligned tag drops first.

| Field | Value and picker (`Tab` / `Shift-Tab`) |
| --- | --- |
| `model` | Resolved catalog model (or `tier <tier>` or `provider default` before preview settles), with `→ <provider>` in the target provider's brand tone when the model switches providers, plus its muted source (`profile`, `tier <name>`, `<kind> default`) or `← <baseline>`. The `model` picker groups catalog entries by display tier (`PRINCIPAL`, `SENIOR`, `JUNIOR`, `INTERN`, `OTHER`), marks the profile's own model with `profile`, offers a `↺` reset row for tier profiles and for provider-default profiles (omitted for provider-default profiles when `--harness` is set or the selected row sets a model or tier), allows typing an unlisted model as written with a `⚠` notice, and shows model facts below the form. |
| `effort` | Resolved effort (or explicit flag, profile default, or muted catalog default before preview settles), with its muted source or `← <baseline>` and `⚠` when lowered or when the model may refuse the resolved effort (whether set by a flag or by the profile); shows `takes no effort` (and is skipped in the `Tab` cycle) when the model accepts no effort. The `effort` picker marks a known baseline as `default`, notes `max` lowering where applicable, and accepts typed custom levels on unchecked providers. |
| `account` | Display-only row after `effort` (skipped by `Tab` and `Shift-Tab`; no picker). Shows the resolved `provider@login` with its muted layer source (`room pin`, `project`, `machine`, `--account`, or `default`) and `⚠` when the cached account check reports it unavailable; shows `resolving…` after 150 ms while resolving, `—` before a preview settles or when the draft is not ready or refused, and `could not resolve` on preview error. |
| `where` | Opener's checkout by default (the opener card's checkout, or the room's root checkout when the opener has no card), omitted when a typed flag conflicts with it (such as `--channel` against a worktree or `--existing` against an unmanaged `--cwd`). Named worktrees show `worktree` for a managed tree, `not managed` for an existing Git worktree RimZ does not manage (`<name>, not managed` in the narrow strip, dropping `← <baseline>` first in the form when width is tight), and `new` for a fresh name. Relative `--cwd` values (such as `--cwd .`) resolve against the project root for display while keeping the typed value in argv. The `where` picker lists the current checkout, `+ new worktree` (in Git repos), any current named new worktree, the root checkout if not current, `AGENTS HERE` (managed worktrees with live cards and their counts), and `OTHER WORKTREES`; picking a checkout or worktree while `--channel` is present removes `--channel` with a `⚠` notice. Typing a fresh valid worktree name offers `+ new worktree <name>` (`-w <name> --from-trunk`); invalid names show `✗` and block picking. |
| `open` | `new tab` (default) and `new tab, stay here` (`--bg`), with the info line `no pane offered: the palette cannot split a pane`. Pane splits (`--new-pane`) are not offered from the palette because Zellij refuses to split a pane while a floating pane is visible, and RimZ keeps both multiplexers aligned; typing `--new-pane` blocks launch. |
| `mode` | Resolved permission mode (`auto`, `ask`, `auto-approve`, `plan`, or `yolo` styled `warn`) with its muted source when configured, `← <requested>` and `⚠` when the provider remaps the requested mode, or `← default` when overridden by a flag; shows `profile default` before preview settles when no mode flag is set. |
| `fast` | Resolved fast state (`on`, `off`, or `not on <provider>`, skipped in the `Tab` cycle when unsupported) with its muted source when configured or `← default` when a flag differs from the profile; shows `profile default` before preview settles when no fast flag is set and the query overrides the model or tier. |
| `name` | `generated` or the explicit `-n <name>`. Inline text field validated against RimZ's agent name rules. |
| `prompt` | `none` or the prompt wrapped up to 3 lines. Inline text field whose text wraps in the list pane; `Enter` launches directly when the draft is unblocked. |
| `also` | Shown only when extra CLI flags or `--` passthrough arguments are present (omitting `--channel` when the `where` row displays it and `--account` when the `account` row displays a resolved account; the narrow `+N` count omits them too while argv keeps them), rendered in typed order before `--prompt`. |

The warnings block lists short warnings that name a form row in form-row order (`⚠ <text>`), followed by a muted `+<N> more in the plan · ^o` line when warnings name no row. Below width 80, any preview warning replaces the `⇥ …` summary strip with `⚠ <first warning>` plus a muted `+<N>` for remaining warnings (or `⚠ <N> warning(s) in the plan · ^o` when none names a row); an active notice still takes the line instead.

| Preview state | Form, warnings, and `Enter` |
| --- | --- |
| Fresh | Resolved values, right-aligned sources or `← <baseline>`, `⚠` marks and warnings block, footer includes `^o plan`; `Enter` launches at once while the preview is under 30 s old, otherwise revalidates first. |
| Resolving | Keeps the previous resolved values and warnings faint until the current draft's preview lands (showing `resolving…` on `account` after 150 ms), omits `^o plan`, `Enter` revalidates first. |
| Draft not ready | Pending token or parse error: shows the selected row's recovered values faint with no sources, `account  —`, warnings hidden, `Enter` blocked with the pending/error hint. |
| Refused | Preview resolver refused the draft: keeps typed values, `account  —`, warnings hidden, refusal on the `✗` notice line, `Enter` blocked with `fix the flag`. |
| Preview error | Preview failed transiently: keeps typed values, `account  could not resolve`, warnings hidden, `⚠ preview failed: <reason>; ⏎ still launches` on the notice line, `Enter` revalidates and launches even if the check fails. |

`Tab` opens `model` from the list and advances through available fields; `Shift-Tab` opens `prompt` from the list and moves backward. Highlighting a choice in a picker previews its effect live in the form, strip, and footer. Applying a pick rewrites only the affected slot tokens in the query while leaving every other byte of the query intact and keeping the cursor where it was: matching the selected row's baseline clears the flag (except keeping `--model` or `--tier` while `--harness` is set); whenever the query sets no effort or fast flag of its own, a model pick or model reset carries the selected row's effort and fast mode when the target model accepts them (including after an earlier pick had dropped them, and clearing carried flags back to the row query when returning to the row's baseline model); and flags a pick invalidates (`--tier`, incompatible checked `--effort`, unsupported `--fast`, or replaced `--channel` or `--cwd`) are removed with a `⚠` notice only when the pick actually removes them from the draft. Leaving an untouched `name` or `prompt` field leaves the query unchanged.

`--new-worktree` starts `+` mode with the query seeded `+ -w --from-trunk` and the cursor ahead of the flags (`+ █ -w --from-trunk`), so typing a profile filter inserts before the flags and the form reads `new worktree, name generated`. It requires `--mode new`; with another mode it refuses with `--new-worktree needs --mode new` (exit 2).

The footer renders the draft's canonical command (`rimz agents launch <profile> ...`) as the popup runs it, or `$ rimz agents launch <profile> <typed tail>` in `muted` while the flag tail is pending or fails to parse. When a draft is blocked by a pending token or parse error (including a flag conflict), the form shows the recovered fields faint with no sources, `account  —`, and hidden warnings, and inline `name` and `prompt` fields seed from those values. Because the popup runs with both multiplexer pane variables stripped, a default new-tab launch omits `--new-tab` from the footer; pasting that command into a shell pane follows the shell's own default placement unless `--new-tab` or `--new-pane` is added. Enter is blocked only while launch data is loading, when no row matches, when a draft token is pending (`--model`, strict flag prefix such as `--mod`, or an unclosed quote), when the preview resolver refuses the draft (`fix the flag`), or when a draft parse error, popup-refused flag (`-p`, `--print`, `--stay false`, `--stdin`, `--input-format`, `--resume`, `--continue`, `--keep`, `--max-turns`, and global flags `--mux`, `--zellij`, `--tmux`, `--root`, `--color`), interior NUL byte, invalid agent or worktree name, `--new-pane` (`the palette cannot split a pane; run it in a shell or drop it for a new tab`), or a bare `--harness` without `--model` or `--tier` (or a harness that takes no per-launch model) is present. Preview errors (`preview failed: <reason>; ⏎ still launches`), unknown models, out-of-list effort levels, and `--fast` on unsupported providers warn with `⚠` and still allow `Enter`.

### Plan view

Pressing `Ctrl-o` on any launchable New-mode row, form, or picker opens the plan view at full body width with the query line reading `+ <query> › plan`. The palette runs `rimz agents explain <explain argv> --json` off the key-handling path in the selected place's directory (the room root for a new worktree) and renders the returned JSON directly.

- **Loading:** shows `<spinner> resolving the plan…` at the top of the body while keeping the active New-mode footer.
- **Loaded:** displays the plan header (`PLAN  <target> [on <model>], as rimz agents explain resolves it now` at width 80 and wider, shortened below width 80), plan fields with their sources (`target`, `harness` in its provider brand tone, `account`, `isolation`, `profile`, `model`, `overrides`, `effort`, `mode`, `fast`, `code-mode`, `auto-compact`, `budget`, and `cwd`), `WARNINGS` with the launcher's full warning text, `COMMAND` (`program`, `provider argv` with values over 80 characters folded to `{…<size>}`, and wrapper summary `via` when wrapped), `PROMPT` byte summaries, `SANDBOX` counts, and the closing note `where, name, open and prompt do not change a plan`. The right gutter shows `↑` and `↓` when lines lie off-screen. The footer shows `$ rimz agents explain ...` and `esc back  ↑↓ scroll  ⏎ launch`.
- **Error:** shows `✗ explain failed: <first error line>` in `alarm`, with the muted explain command and `esc back` in the footer.
- **Keys:** `Up`, `Down`, `j`, `k`, `Ctrl-p`, `Ctrl-n`, `Ctrl-j`, `Ctrl-k`, `PgUp`, and `PgDn` scroll; `Esc` returns to the previous list, form, or picker; `Enter` on a loaded plan launches through revalidation, counting a plan loaded under 30 s ago as fresh.

### Launching, failure, and launches that ask

Pressing `Enter` in New mode (from the list, form, prompt field, or loaded plan view) checks preview freshness before starting the launch child:

- **Checking on `Enter`:** when the preview for the same selected row and canonical argv resolved under 30 s ago (or a loaded plan view resolved under 30 s ago), the launch starts immediately. Otherwise the palette runs one immediate preview check with the cursor hidden and the footer reading `<spinner> checking <profile> [on <model>]…` for at most 3 s; keys other than `Esc` (which cancels the check and stays in the form) and `Ctrl-c` (which closes) are held. If the check returns the same or fewer warnings, fails, or reaches 3 s, the launch starts. If it returns a warning the user was not shown, the launch stops with `⚠ new since you looked: <short warning>` on the notice line and `⏎ launch anyway` as the first footer hint; pressing `Enter` again launches. If the check refuses the draft, the palette stays in the refused state with `Enter` blocked.

Once a launch starts, the palette keeps its frame on screen and runs the agent at the room's project root, pinned to the room, recording origin `palette` in launch history. Launches open a new tab rather than splitting or replacing the popup; child-process, worker, and stderr-capture mechanics live in [multiplexers.md](../../internals/multiplexers.md#palette-popups). Project trust is prompted at room entry (`rimz start`, `rimz attach`) or granted via `rimz trust grant`, not by a palette launch.

- **Launching:** the input cursor hides, the footer shows a spinner with `launching <profile> [on <model>] in <place>…` (or `resuming <target> in <place>…` when running a refusal's resume row) and elapsed seconds after 2 s, and every key is ignored except `Ctrl-c`, which closes the palette while leaving the launch running (and leaves `last-launch.json` untouched).
- **Launches that ask (`THE LAUNCH ASKS`):** when the launch child asks a confirmation question over the launch answer channel (entering a worktree RimZ does not manage, or creating a worktree under a Git root that differs from the room root), the list area displays `THE LAUNCH ASKS` (`warn` bold), the launcher's wrapped text, `no, back to the form` (first, selected), and `yes, enter <name>` or `yes, create it at the Git root`, while the details pane keeps the launch form at width 80 and wider. The notice line shows `⚠ <profile> is waiting on your answer; nothing has changed yet` (shortened on narrow panes to `⚠ waiting on your answer; nothing has changed yet`), and the footer shows the launch command with `⏎ choose  y yes  n no`. Pressing `y` (or `Enter` on the yes row) sends `yes` and returns to the launching spinner; pressing `n`, `Esc`, or `Enter` on the no row sends `no` and waits for the child to exit declined; pressing `Ctrl-c` closes the palette and drops the channel so the child declines. Nothing in the palette answers yes without an explicit user key press.
- **Declined (exit 4):** when the launch child declines, the palette stays open on the form with the muted notice `launch aborted; nothing changed`, leaving `last-launch.json` untouched and running no success path.
- **Work-in-progress refusal (`THE LAUNCH REFUSED`):** when the launch child sends a work-in-progress refusal over the launch answer channel and exits `1`, the list area displays `THE LAUNCH REFUSED` (`alarm` bold), the worktree headline and facts from the refusal, `back to the form` (first, selected), `resume <target>` (with muted `teams resume` or `--continue`, shown only when the refusal carries a resume command), and `launch fresh in <name> anyway` (with muted `--existing`), while the details pane keeps the form at width 80 and wider. The notice line shows `✗ <name> has work in progress; the launch refused`, and the footer displays the highlighted row's exact command with `⏎ <verb>  esc back`. Choosing `back to the form` (or `Esc`) returns to the form; choosing retry writes `--existing` into the query and launches through revalidation; choosing resume runs the refusal's resume command through the launch child (closing the palette on exit 0 without updating `last-launch.json`).
- **Success (exit 0):** updates the room's `last-launch.json` repeat record (except for a resume run started from a refusal's resume row) and closes the palette.
- **Failed (other non-zero exit including exit 3, or spawn error):** returns to the frame immediately with query, selection, and form preserved, showing `✗ launch failed: <error line>` on the notice line and a `LAUNCH FAILED · exit N` (or `LAUNCH FAILED`) block below the form with `error:` lines (and their indented continuation lines) listed first, followed by the remaining stderr lines in order, wrapped and cut at the end with `…` when stderr overflows the block. Footer hints switch to `⏎ retry  ⇥ options  esc for j/k`. The failure stays while editing flags or pickers and clears when selection moves to another row, a recent is forgotten, or a new launch starts.

### Repeat the last launch

Each palette launch that exits 0 updates the room's `last-launch.json` repeat record. A failed, declined, refused, refusal-resume, or `Ctrl-c`-detached run keeps the previous record, and a shell `rimz agents launch` does not update it.

`rimz palette --repeat` (with or without `--popup`) rewrites the recorded command to drop `-n`/`--name` (avoiding a live-name collision), drop `--from-trunk` on a named `-w NAME --from-trunk` (so it re-enters that worktree), and add `--cwd <root>` when replaying a root launch from a non-root opener checkout, loads the resulting command into the New-mode query, and runs it through the normal in-frame launching, asking, refused, declined, and failed states. Until the query is edited or selection moves, the draft and any retry keep the replayed command's place instead of injecting the opener checkout. Prompt, unnamed `-w --from-trunk`, and placement flags replay as recorded, and each replay records origin `palette` in launch history.

When no readable record exists (missing, corrupt, or cleared by room reset, teardown, or reboot), `--repeat` and `--popup --repeat` open New mode with `⚠ no palette launch to repeat in this room; pick one here` on the notice line and recents on top.

## Commands

Commands mode groups rows under uppercase headers: `FOR <handle> · <kind>` (or `FOR <label>` for a process) when a card is targeted, followed by `ROOM`, `SIDEBAR`, and `EVERY LIVE ROOM`. Moving the selection in Agents mode makes that card the target. Otherwise, or once that card leaves the room, the opener's card is the target. With no matching opener, the `FOR` group is omitted and only room, sidebar, and every-live-room commands appear.

Command rows display only the subcommand text without `rimz`, `--session-name`, or the target address, and filtering matches that displayed text while keeping group order and ranking by match class then score within each group. The footer shows the full command `Enter` runs, and the details pane (or small strip) shows the target when applicable and whether `Enter` closes on success or prints output in the terminal.

| Group / Target | Commands | Result |
| --- | --- | --- |
| Agent card | `pane focus`, `agents restart`, `agents stop`, `agents compact` | Act on the selected agent and close on success. `agents compact` appears only for kinds that support plain compaction and turn-started signals. |
| Agent card | `agents show`, `agents logs -n 40`, `pane capture` | Show output. |
| Paneless reopenable child | `agents resume` | Reopen the child (`rimz agents resume @<session id>`) in its parent's subagent zone and close on success. Verbs that need a live pane (`pane focus`, `pane capture`, `agents restart`, `agents stop`, `agents compact`) are not offered. |
| Paneless reopenable child | `agents show`, `agents logs -n 40` | Show output. |
| Process | `pane focus` | Focus it and close on success. |
| Process | `pane capture` | Show output. |
| Room | `agents list`, `asks`, `teams list`, `worktree list`, `doctor`, `stats` | Show output. |
| Sidebar | `sidebar walk next`, `sidebar walk prev`, `sidebar slot 1` through `sidebar slot 9`, `sidebar last` | Navigate cards through the sidebar and close on success. |
| Every live room | `sidebar repair` | [Repair the sidebars](./maintenance.md#repair-sidebars) of every live room, not only this one, and close on success. |

Every command starts with `rimz` and runs from the room's project root, pinned to the palette's room. Card-targeted commands use the full `@handle#channel` address. When that would select another agent or none, they use `@<session id>`, and a process or an agent pane with no session yet uses its pane ID. Each command keeps its own refusals and checks.

An action runs with no input. When it fails, the palette stays open and shows its exit status and first stderr line on the notice line, as in `✗ exit status: 1: <first line>`. An output command leaves the palette view and runs in the terminal, then prints `Press any key to close` and closes after a key. When it fails, its exit status is printed before that prompt.

Sidebar navigation rows carry `--session-name` for the palette's room in their executed command and footer. They use the sidebar's highlight, not the palette's card target. Walk follows the sidebar's visible roster, slots use the room-wide birth numbers, and `last` returns to the view's previous card. See [sidebar cards](./sidebar.md) for their view rules and no-op behaviour. Sidebar close, filter, and reopen are not palette rows.

Card read, unread, and alert marks are shell commands: [`rimz agents mark TARGET read|unread|alert`](./agents.md#mark). They are not palette actions.

## Room and popup targeting

Without `--session-name`, the command follows the current room identity, like other participant commands. `--session-name S` addresses that room explicitly. An unknown room refuses with `` no room for session S: run `rimz start` there, or pass --root <room> `` before any popup opens. `--from-pane PANE` supplies the opener when launching from outside its pane. Otherwise the current pane is used when there is one.

`--popup` opens the same palette in the chosen backend, passing on the outer command's `--mode`, `--new-worktree`, or `--repeat`, the room, and the opener. On tmux, the popup is anchored to the opener's pane when there is one. Without `--client`, exactly one client must be attached: no client refuses with `` no client is attached to session S; attach with `rimz attach` ``, and several refuse with `several clients are attached to session S; pass --client <name>`. On Zellij, `--client` refuses with `--client is only supported with --mux tmux`. Zellij actions reach the last client to type, so another client typing during an open or focus can redirect it.

Opening on Zellij reveals the tab's floating layer, so existing hidden floats may appear and remain shown after close, and focus then lands on such a float instead of the pane that opened the palette. A second open is ignored while a floating pane titled `rimz palette` is present. A just-closed popup may briefly remain in the cached listing. On tmux, popup geometry is not recomputed when the terminal resizes.

Without a terminal on stdin and stdout, the in-terminal form refuses with `` rimz palette needs a terminal; run `rimz palette --popup` ``.

## Exit status

| Status | Meaning |
| --- | --- |
| 0 | The palette closed: after `Esc` or `Ctrl-c`, an action, an output command, a launch, or `--repeat` (including when no repeat record exists). On tmux, `--popup` exits 0 once the popup closes, whatever the palette inside exited with. On Zellij, it exits 0 once the floating pane opens, or at once when a palette popup is already open. |
| 1 | A refusal: no room, no terminal, a tmux client problem, `--client` on Zellij, or a multiplexer that refused the popup. |
| 2 | Invalid arguments: an unknown `--mode`, `--client` without `--popup`, `--new-worktree` without `--mode new`, or `--repeat` with `--mode` or `--new-worktree`. |
