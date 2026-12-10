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
| `--new-worktree` | With `--mode new`, preselect `+ new worktree` (from trunk) in the [where step](#launch-an-agent). |
| `--repeat` | Run this room's [last palette launch](#repeat-the-last-launch) again, without the palette view. Conflicts with `--mode` and `--new-worktree`. |
| `--session-name S` | Address room `S` instead of the current room. |
| `--from-pane PANE` | The opener's pane, whose card [commands mode](#commands) targets until the selection moves. |
| `--popup` | Open in a centred multiplexer popup. |
| `--client NAME` | The attached tmux client to open the popup on. Requires `--popup`. tmux only. |

The global `--mux tmux|zellij` picks the backend.

The popup is centred over the room's panes on tmux and Zellij and sized per axis at 60% of the width and 50% of the height, at most 160 by 40 cells and at least 100 by 24, or the whole pane area when that is smaller. The size counts the border, so the palette's content is two cells smaller each way. The four [`[theme.display.popup]`](../../guide/theme.md#popup-size) settings change the target and the ceiling at the next open, and a ceiling set below the floor wins. When the pane area cannot be read, the popup opens at the two percentages alone. The popup closes when the palette exits.

The command installs no keybinding. Under `[room] style = "rimz"`, bundled [room keymaps](../keymaps.md) bind keys to open `cards`, `commands`, and `new`. The sidebar's default [sidebar keys](../../guide/configuration.md#sidebar-keys) open the popup with `:` (commands), `o` (new agent), `O` (new agent in a new worktree), and `.` (repeat the last launch).

## Frame and layout

The palette draws four vertical regions across two width classes, using RimZ's shared [theme](../../guide/theme.md) roles (under `NO_COLOR`, all cells stay uncoloured while keeping brackets, markers, and bold or underlined emphasis):

- **Tab row (row 0)** shows `[Agents]`, `+ New`, and `> Commands` with the active tab in brackets, and the room name right-aligned when it fits. The `#` worktrees sub-view keeps `[Agents]` active; every launch step keeps `[+ New]` active.
- **Input line (row 1)** shows the mode character (`>`, `#`, or `+`, none for Agents) or the launch breadcrumb, the editable query or field with a block cursor (`█`) while typing, and the matching row count on the right (omitted on the name and prompt steps and while launch data is loading). When editable text exceeds the available width, its start scrolls left behind `…` while the mode character and breadcrumb stay fixed. When the breadcrumb would leave the field fewer than 8 cells, its earlier parts (the profile first, then the place) shorten with `…`, and the label of the current step stays whole.
- **Body** splits side by side at width 80 and wider: the list takes `round(width * 0.58)` columns (including a 1-column right gutter that displays `↑` or `↓` when rows lie off-screen), followed by `│` and a details pane on the right. At height 20 and taller, a horizontal top rule (`─…┬…─`) separates the input line from the body. Below width 80, the list takes the full width and the details pane folds into a single-line summary strip above the footer.
- **Bottom line and footer (rows h-2 and h-1)** show an active notice on row `h-2` when one is present, otherwise the bottom rule (`─…┴…─`) at width 80 and wider or the summary strip below width 80. Row `h-1` is the footer with the exact command and state key hints.

The minimum terminal size is 32 columns by 8 rows. Below that, the palette draws `palette needs 32x8` and `(now WxH)` while keys keep working. Terminal resizes redraw immediately at the new size, recomputing size class, list width, top rule, and fold while preserving mode, step, query or field text, typing or navigating state, selection, notices, and re-clamped list and input scroll offsets. tmux does not resize a `display-popup` after opening, so live resize applies in a terminal and in Zellij floating panes.

## Modes, matching, and rows

The first character of the query selects the mode. `--mode` only seeds that query: erasing its prefix returns to Agents.

| Query | Mode | Enter |
| --- | --- | --- |
| no prefix | Agents (`--mode cards`) | Focus the selected pane, or reopen a paneless reopenable launched child with `rimz agents resume @<session id>`. |
| `#` | Worktrees (`--mode worktrees`) | Focus the worktree group's first live card. |
| `>` | Commands (`--mode commands`) | Run the selected command. |
| `+` | New (`--mode new`) | Move to the next [launch step](#launch-an-agent), and on the last, launch. |

Matching uses a case-insensitive scorer with three match classes: word hit (a contiguous run at the start of a field or right after whitespace, `-`, `_`, `/`, `.`, `@`, or `#`), contiguous (a contiguous run inside a word), and scattered (a non-contiguous subsequence). Scattered matches count only in identity fields (handle or program, pet name, provider kind, worktree, worktree `root` or `PR #N` meta, branch, `#PR`, command text, profile name, model, and place name) and never in prose fields (card descriptions, profile descriptions, or where detail labels). Both a row's winning field and row order are decided by match class first, then field priority, then score, preserving source order on ties. Only the winning field's matched characters are highlighted (in `accent` bold, or bold and underlined under `NO_COLOR`). When the winning field is not normally shown on a row, that field replaces the row's description or secondary slot (`#worktree`, `branch <branch>`, `#N`, pet name, or a framed description excerpt for a profile).

- **Agents**:
  - **Row:** one line per row with `▶` on the selected row, handle or program, provider kind in its brand tone, description, and right-aligned status (`running`, `success`, `idle`, and so on). Processes show their program and `idle`, `busy`, or `stuck` with no kind. Paneless reopenable children carry a `↳ ` prefix before their name.
  - **Search order:** handle (or program), pet name, provider kind, worktree, branch, `#PR`, and description in that priority order within the same match class (description requires a word hit or contiguous run); ties keep the room snapshot's order.
  - **Details and strip:** the details pane shows the handle and kind, status (plus `no pane · Enter reopens it in its parent's subagent zone` for a paneless child), wrapped description, `where` (`#worktree · branch <branch>`), `pr` (`#N`), and `pet` when known; the small strip shows `#worktree · branch <branch> · <status>` (or `process · #worktree · <status>`, or the no-pane sentence). A child running in another lane than its parent shows that lane's worktree with its PR number, or the lane name alone when the room lists no worktree for it, beside the child's own branch.
  - **Description source:** the agent's launch description, else its task, else its first prompt (or a process's command detail).
  - **Which rows are listed:** every row with a live pane (including pane-backed children and processes) plus every paneless launched child whose recorded session can resume (a real session id, a recorded worktree, and a provider that resumes that id). Provider-native children, paneless children whose recorded session cannot resume, and ended root cards do not appear; ended root cards stay available through [`rimz agents resume`](./agents.md#resume-agents).
  - **Refresh:** the list refreshes about every two seconds and keeps the selected row while it stays present, including when a card moves from a pane or provisional id to its session id as the agent registers.
- **Worktrees (`#`)** lists one `#<worktree>` row under a `WORKTREES` header for each group with at least one live-pane card (including root and external checkouts), showing `root` or `PR #N` and the card count. Search matches `#<worktree>`, `root` or `PR #N`, and branch in that priority order within the same match class. The details pane lists the worktree, `root` or `PR #N`, branch, and each card in the group; the small strip shows `branch <branch> · <first card>`. Focusing a worktree card does not change a shell's directory.
- **Commands (`>`)** and **New (`+`)** are detailed under [Commands](#commands) and [Launch an agent](#launch-an-agent).

## Keys and navigation

The palette starts in **typing** state, where printable keys filter or edit the field. Pressing `Esc` on a list enters **navigating** state: the block cursor hides, the query dims, a `j/k` badge appears beside the count on the input line, and plain `j` and `k` move the selection. Pressing `/` returns to typing without inserting text; any other printable returns to typing and inserts itself.

| Key | Typing | Navigating |
| --- | --- | --- |
| printable | Insert into the query or field (a leading `>`, `#`, or `+` switches mode; past the profile step, all characters are literal text). | `j` moves down, `k` moves up, `/` returns to typing, any other printable returns to typing and inserts. |
| `Backspace` | Erase the last character (erasing the mode prefix returns to Agents; on an empty field in a launch step past profile, step back one step). | Return to typing and erase. |
| `Up`/`Down`, `Ctrl-p`/`Ctrl-n`, `Ctrl-j`/`Ctrl-k` | Move selection up or down (inert while launch data is loading or on text-only steps). | Move selection up or down. |
| `PgUp`/`PgDn` | Move by one visible list page. | Move by one visible list page. |
| `Ctrl-u` | Clear the query (keeping the mode prefix) or the current launch field. | Clear the query or field and return to typing. |
| `Enter` | Run the selected action, or advance the launch step (inert while loading or on an invalid worktree name). | Same. |
| `Esc` | Enter navigating state on a list; close directly in empty, error, or loading states; step back from the name or prompt step. | Close at the top level; step back from the where step to the profile step (navigating). |
| `Ctrl-c` | Close without running anything. | Close without running anything. |
| `Tab`, `Shift-Tab` | No action. | No action. |

Both tmux popups and Zellij floating panes deliver `Ctrl-j` (`0x0A`) and `Ctrl-k` (`0x0B`) as themselves under both native and RimZ room styles while keeping `Enter` distinct (`0x0D`), so both keys move selection in either state unless an outer terminal shortcut, custom multiplexer config, or user `[keys.bind.*]` override intercepts them first.

Inside launch steps, `Esc` steps back one level before closing: from prompt to name (typing, for a new worktree) or to where (navigating, for an existing or root place), keeping the typed name and prompt while inside the launch flow; from where (navigating) to profile (navigating), restoring the profile filter and selection; and from profile (navigating) to close. `Ctrl-c` always closes at once. There is no mouse interaction.

## Footer, notices, and empty states

The footer prints `$ ` and the exact command `Enter` runs in `accent`, `nothing to run` in `muted` when nothing is selectable, or the muted command when `Enter` is disabled (while launch data is loading or when a new worktree name is invalid). Key hints sit on the right: typing states lead with the `Enter` hint (or `fix the name`, `⌫ erase`, or `esc close`), followed by secondary hints (`⌫ back`, `esc back`, `esc for j/k`); navigating states lead with the `Esc` consequence (`esc close`, or `esc back` in the where step), followed by the `Enter` hint (or `⌫ erase` when no rows match), `/ type`, and `j k move` (omitted when no rows match). To fit narrow panes, the footer may use its last column and follows a fixed order: keep every hint while shortening any trailing `--prompt` value at its end (re-quoted with `…`, down to `'…'`), then drop hints from right to left while protecting the state's first hint, then collapse `--prompt` to `'…'` and truncate the command's middle with `…` down to a 24-column floor; only when protecting the first hint would leave fewer than 24 columns for the command is the first hint dropped, leaving the command to fit alone.

Messages that keep the list visible use the single notice line above the footer (replacing the bottom rule or strip): a failed action prints `✗ <exit status and first stderr line>` in `alarm`, an invalid worktree name prints `⚠ <reason>` in `warn`, and a room snapshot read error in Commands prints `✗ reading the room: <error>` in `alarm` while its non-target commands stay selectable. An action notice takes precedence over a read error and clears on the next keystroke that changes the query, selection, or step (entering navigating state with `Esc` keeps an action notice until selection moves or typing resumes); a Commands read-error notice clears as soon as a later room refresh succeeds.

States with no list rows explain themselves wrapped in the list area (with an empty details pane and strip):

| State | List message | Footer |
| --- | --- | --- |
| Unpublished room (Agents, Worktrees) | `` no sidebar has published this room yet; run `rimz sidebar repair` `` (`warn`; the palette does not start a sidebar) | `nothing to run` · `esc close` |
| Room snapshot read error (Agents, Worktrees) | `reading the room: <error>` (`alarm`) | `nothing to run` · `esc close` |
| Published room with no cards | `no cards yet` (`muted`) | `nothing to run` · `esc close` |
| No matching rows | `no matching card` / `no matching worktree` / `no matching command` / `no matching profile` / `no matching place` (`muted`) | `nothing to run` · `⌫ erase`, `esc for j/k` (navigating: `esc close` or `esc back`, `⌫ erase`, `/ type`) |
| New mode, no live room | `` no live RimZ room `SESSION`; run `rimz start` first or enter one with `rimz attach` `` (`warn`) | `nothing to run` · `esc close` |
| New mode, machine config load error | `loading machine config: <error>` (`alarm`) | `nothing to run` · `esc close` |
| New mode, loading over 150 ms | `loading profiles…` (`muted`) | `$ rimz agents launch` (`muted`) · `esc close` |

## Startup

The palette clears its alternate screen directly without sending an `ESC[6n` cursor-position query, so startup never stalls waiting for a terminal reply. Agents, Commands, Worktrees, and `--popup` read only `config.toml` and `theme.toml` rather than scanning Markdown agent, team, pack, workflow, or skill definitions, and probe `tput` for truecolor only when `NO_COLOR` is unset and `[theme] mode` resolves to `auto`.

Opening in `+` mode (`--mode new`) starts loading the live-room check, strict machine config and definitions, profiles, and owned worktrees on a background thread and draws the initial launch frame immediately before reading the room snapshot or waiting on profiles. Typed filter text is kept while loading, `Enter` and movement keys stay inert until data lands, `loading profiles…` appears only if loading takes at least 150 ms, and the first matching profile is selected on arrival.

## Launch an agent

The `+` mode launches one agent in four steps: profile, where, name (only for `+ new worktree`), and prompt. Past the profile step, the input line shows a breadcrumb (`+ <profile> › where: `, `+ <profile> › new worktree › name: `, `+ <profile> › <place> › prompt: `), and typed characters belong to that field so `>` and `#` stay literal text. The details pane displays the profile's name, provider kind, wrapped description (up to five lines), and a launch block (`model`, `effort`, `where`, `prompt`, marking the active step with `› `); the small strip shows the profile description on the profile step and `profile · model · effort · place` (plus `no prompt` when empty) on later steps.

- **Profile** lists standalone profiles (`rimz agents profiles`, excluding team roles) under `PROFILES` with `kind · model · effort`, matched in priority order against name, model, and description within the same match class (description requires a word hit or contiguous run). A description match replaces the secondary column with an excerpt framed around the matched characters.
- **Where** lists the current checkout first (`current checkout`), then the root checkout when it is not current (`root checkout`), then other RimZ-owned worktrees (`worktree`), then `+ new worktree` (`from trunk · name next`) under `WHERE`. The current checkout is that of the opener's card, or the root checkout when the opener has no card (such as a plain shell). An unmanaged checkout appears only when it is current. Worktree entries appear only when the room's root is a Git repository whose worktrees can be listed. Typing filters by place name, detail label, and branch in that priority order within the same match class (the detail label requires a word hit or contiguous run).
- **Name** names the new worktree under `NEW WORKTREE` (`generated name from trunk` when empty, otherwise `<name> from trunk`) and lists matching existing worktree names under `TAKEN`. An empty name generates one. A name that breaks the [worktree name rules](./agents.md#channel-worktree-and-placement), or names a worktree the where step lists (`` worktree `NAME` is listed; pick it in the where step ``), appears on the notice line with `⚠`, mutes the footer command, and keeps `Enter` disabled.
- **Prompt** takes optional free text shown wrapped under `PROMPT` and delivers it as the launch's prompt. An empty prompt launches with none.

The footer shows the command `Enter` runs at every step, built from the choices so far: `rimz agents launch <profile>`, then `-w NAME` for a RimZ-owned worktree, `--cwd PATH` for an unmanaged current checkout, nothing for the root checkout, or `-w [NAME] --from-trunk` for a new worktree, then `--prompt <TEXT>` when a prompt is entered. A new worktree is cut [as team launches cut theirs](./agents.md#channel-worktree-and-placement). The palette does not validate a prompt; a prompt the launch refuses fails with the launch's own message.

`--new-worktree` starts `+` mode with `+ new worktree` preselected in the where step, and the footer reflects `-w --from-trunk` from the profile step on. It requires `--mode new`; with another mode it refuses with `--new-worktree needs --mode new` (exit 2).

The launch leaves the palette view and runs in its terminal so the launch's own interactive prompts (confirming entry into an unmanaged worktree checkout and confirming a cross-repository worktree) and launch notices are answered and read there. Project trust is prompted at room entry (`rimz start`, `rimz attach`) or granted via `rimz trust grant`, not by a palette launch. The launch runs without `TMUX_PANE` and `ZELLIJ_PANE_ID`, so it opens a new tab and takes focus instead of replacing the popup. On success the palette closes. On failure it prints the error and `Press any key to close`, and closes after a key.

### Repeat the last launch

Each palette launch that exits 0 is recorded for the room's repeat cache. A failed launch keeps the previous record, and a shell `rimz agents launch` does not update this room repeat cache. `rimz palette --repeat` runs the recorded command again exactly, place and prompt included, without opening the palette view. It prints `$ <command>`, then runs it in the terminal as `+` mode does. On failure it prints the error, waits for a key, and exits 1. With no readable record it exits 1 with `no palette launch to repeat in this room; start one with rimz palette --mode new`. With `--popup`, that refusal comes before any popup opens. The record lives in the room's runtime state, so room reset, teardown, and reboot discard it.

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
| 0 | The palette closed: after `Esc` or `Ctrl-c`, an action, an output command, or a launch, whether or not that command succeeded. `--repeat` exits 0 when the launch succeeds. On tmux, `--popup` exits 0 once the popup closes, whatever the palette inside exited with. On Zellij, it exits 0 once the floating pane opens, or at once when a palette popup is already open. |
| 1 | A refusal: no room, no terminal, a tmux client problem, `--client` on Zellij, or a multiplexer that refused the popup. `--repeat` with no record or with a failed launch. |
| 2 | Invalid arguments: an unknown `--mode`, `--client` without `--popup`, `--new-worktree` without `--mode new`, or `--repeat` with `--mode` or `--new-worktree`. |
