# Getting started CLI

These commands open, find, and diagnose a room on this machine: bare `rimz`, `start`, `attach`, `sessions`, `list`, `setup`, and `doctor`. A room is a plain Zellij or tmux session with the RimZ sidebar added, so your keybinds, layout, and scrollback stay yours, and leaving it is a normal multiplexer detach. Which room a directory maps to, and the global flags (`--root`, `--mux`, `--color`), are defined on the [CLI reference](../cli.md#which-room-a-command-reaches). A room on another host is [`rimz remote`](./remote.md); a room in the browser is [`rimz web`](./web.md).

```sh
rimz setup                 # once per machine: report, write config, ask hooks, keys, appearance, automation
cd ~/code/query-engine
rimz                       # open this project's room and attach
```

| Need | Command |
| --- | --- |
| Open the current project's room | `rimz` |
| Open a directory's room and attach; a first run may ask the multiplexer and offers hooks | `rimz start [PATH]` |
| Enter a room by name; no first-run questions | `rimz attach [SESSION]` |
| Full-screen picker: live rooms, their agents, and who needs you | `rimz sessions` |
| List rooms: running, or stopped within 24h | `rimz list`, `rimz ls` |
| Report the machine, write default config, and ask the setup questions | `rimz setup` |
| Diagnose backend, hooks, trust, and room health | `rimz doctor` |

Command, flag, and live session-name completion is set up in the [shell completion guide](../../guide/setup.md#shell-completion).

## Start the room

```sh
rimz [--attach | --no-attach | --print] [--no-resume] [--refresh-ms <MS>]
rimz start [PATH] [launch options] [--account <KIND@NAME>]...
rimz attach [SESSION] [launch options]
```

Bare `rimz` is `rimz start .`. `rimz start [PATH]` resolves the room for `PATH` (default `.`), creates its session if none is running, launches the sidebar, and attaches. A room written by an older RimZ is torn down and replaced by a fresh room; its history is not carried over. Replacement happens only when no running room holds the workspace; otherwise start or `rimz attach` without a session argument refuses with the held-room error below, leaving the room unchanged. For other rooms, a running session is reattached as it is, on the backend it runs under, except that a closed `dashboard` (or scheduled `rimzd`) tab is reopened from its layout. A detached Zellij session defers that late add: after attaching, run `rimz sidebar repair` to reopen the tab. A room is held while a sidebar pane or a live supervisor lives: a second birth on the same workspace exits nonzero, regardless of backend or session name. The error names the recorded session as already held by another running room, with `rimz attach` and `rimz reset --no-start` as fixes, and for a leftover or renamed session, closing it from its multiplexer (or renaming it back); the running room and its workspace record are unchanged. Once neither a sidebar pane nor a supervisor lives, the room is unheld. Attaching to that room relaunches its sidebar only if no other room holds the workspace; otherwise the attach exits nonzero without relaunching it. A start or attach to a listed session whose own sidebar supervisor lives (same backend, same session name) is admitted while that sidebar starts or restarts. [`rimz reset`](./maintenance.md#reset-a-wedged-room) is the command that rebuilds a room.

`start` prints two notices on stderr. A room rooted at a project marker or a plain directory, with no git repository, prints `rimz: marker-rooted workspace at <root> ...` or `rimz: directory workspace rooted at <root> ...` on every start except a remote reconnect. A start that writes the missing machine config prints `rimz: initialized config under ~/.rimz ...`, except on an attended first run, which prints one line naming the room keys, color, and glyphs it left on defaults instead.

| Launch option | Effect |
| --- | --- |
| `--attach` | Enter the room after opening it, where RimZ would otherwise only print the attach command. |
| `--no-attach`, `--print` | Open the room, then print the attach command instead of entering it. |
| `--no-resume` | Bring a reborn room up empty, without recovering its prior agents. See [Resume on rebirth](#resume-on-rebirth). |
| `--refresh-ms <MS>` | Sidebar render cadence in milliseconds for sidebars this launch creates, clamped to 16 through 1000. The persistent setting is `refresh_ms` under [`[theme.display]`](../../guide/theme.md#display). |
| `--account <KIND@NAME>` | `start` only, repeatable. Launch that provider's agents under a named account. See [Accounts](#accounts). |

`--attach`, `--no-attach`, and `--print` are mutually exclusive.

### Attach or print

Without an explicit attach flag, RimZ attaches only when both stdin and stdout are terminals and you are not already inside the selected backend. Outside that backend, a missing terminal makes it print the attach command on stdout and a notice on stderr: the room is open but not entered; pass `--attach` to enter anyway. Inside the selected backend, `rimz` and `rimz start` report the room situation instead, without opening a room or writing its state. `rimz attach` prints the command and a notice to detach from that backend before retrying. Explicit `--print` or `--no-attach` adds no fallback notice. When RimZ attaches, it exits with the multiplexer client's exit code once you detach. On Zellij before 0.46, a client that exits with a nonzero code within two seconds while the room is still live is attached again, at most twice, each time with a notice on stderr, and the exit code is the last client's ([why](../../guide/troubleshooting.md#zellij-refuses-a-client-right-after-it-starts)).

| Situation | `rimz` and `rimz start` | `rimz attach` |
| --- | --- | --- |
| Terminal, outside the backend | Attach | Attach |
| Outside the backend, stdin or stdout is not a terminal | Print the attach command and explain the fallback on stderr | Print the attach command and explain the fallback on stderr |
| Inside a session of the selected backend | Report the room situation on stderr and exit 0 | Print the attach command and explain the fallback on stderr |
| `--attach` | Attach | Attach |
| `--no-attach` or `--print` | Print the attach command | Print the attach command |

Already in this directory's own room:

```console
$ rimz
You're already in this directory's room (`rimz-f89e`, zellij).
```

This directory's room is running elsewhere:

```console
$ rimz
This directory's room `rimz-f89e` is running in another zellij session.
Detach from this session, then run `rimz` here to enter it.
```

This directory's room is not running:

```console
$ rimz
This directory's room isn't running, and zellij can't start one inside this session.
Detach and run `rimz` here, or run it from another terminal.
```

For tmux, the same messages name `tmux` instead of `zellij`.

Inside a session of the selected backend, without `--attach` or `--print`, `rimz start --account` fails instead, because accounts apply only when a room is born. When the directory's room is not running, the error says to detach and rerun the same command. When it runs (this session or another), the error names `rimz accounts use <KIND> <NAME>`.

### Attach by session name

`rimz attach` with no `SESSION` opens the current directory's room, creating it if needed. Unlike `start`, it skips the first-run, hook, and trust prompts below, takes no `--account`, and does not start the browser daemon. `rimz attach <SESSION>` takes an exact session name from [`rimz list`](#list-rooms). When RimZ has a workspace record for that session, it restores the room's sidebar and reconciles parked recovery state before attaching, creating the session if it is stopped. An attach to a running room asks nothing and leaves recovery candidates parked. A live session RimZ has no record for is attached, or printed, as a plain multiplexer session. With neither a record nor a live session, RimZ refuses instead of creating an empty session, and suggests at most one nearby recorded name:

```console
$ rimz --mux zellij attach agnts-72ff
error: no room or zellij session named `agnts-72ff`
  did you mean `agents-72ff`?   all rooms: rimz list --all
```

Without a nearby name, the second line is `  all rooms: rimz list --all`.

`rimz start` goes through the same health check on the way in, so either command is the way back into a room whose sidebar was closed or whose session came back wrong after a reboot.

### Prompts at room birth

A `rimz start` that creates the session, run from a terminal, can ask up to five things before it attaches. The multiplexer question comes first, before the room is admitted, since its answer picks the backend that admits it. A start that reattaches a running session asks only the folder-trust question. An attach that reattaches a running session asks none of them.

| Prompt | When | Default |
| --- | --- | --- |
| Which multiplexer new rooms use (`1` tmux, `2` zellij); the answer is written to `mux.default` when it differs from tmux, and a failed write warns while the room still opens on that backend | `~/.rimz/config.toml` does not exist and no legacy config root does, both tmux and Zellij are installed, no `--mux`, `--tmux`, or `--zellij` flag, the start is not inside a multiplexer, and no session of this name is live on either backend. `q` or end of input exits nonzero before the room opens, changing nothing | tmux |
| Install or refresh hooks for the listed agents | A detected agent has no RimZ hooks, or a stale RimZ-owned integration. An agent whose file RimZ refuses to overwrite gets a `!` line, and the others are still offered | Enter installs all; `n` or end of input installs none |
| Trust pending repository items (config entries, definitions, or workflows) | The project has pending (`new` or `changed`) readable trust items under `.rimz/config.toml`, `.rimz/{agents,subagents,teams,traits}/*.md`, or `.rimz/workflows/<name>/`, and you have not declined this pending set; shows each item's privilege and diff first | No |
| Trust this folder for the listed agents | Detected Codex, Claude, Qoder, Antigravity, or Grok has no folder-trust decision under the room's account; shows the proposed file changes first. A decline is remembered per workspace and harness; `rimz trust grant` clears it. When no listed kind can be written (Claude in `$HOME`, say), it prints each fix, asks nothing, and remembers those kinds as declined | No |
| Recover prior agents | The room is reborn with agents from its previous session | Yes |

A start without a terminal on stdin, including a remote reconnect, asks nothing, leaves trust unchanged, and remembers no decline. At birth it prints a notice for missing hooks and recovers prior agents. Without a terminal, each start also prints one line per undecided agent folder-trust decision with its fix; a remote reconnect prints none. Every start except a remote reconnect prints the fix for saved-untrusted Codex folders, without offering a grant or remembering a decline for them. A running room leaves recovery candidates parked. The commands behind these prompts are in [agent hooks](./hooks-trust.md#agent-hooks) and [project trust](./hooks-trust.md#project-trust); the trust model is in the [security guide](../../guide/security.md).

### Resume on rebirth

A room is reborn when `start` finds its record but no running session, typically after a reboot or a multiplexer crash. RimZ first prints why the previous session ended, then offers to recover the agents that were running:

```console
$ rimz
rimz: this room's previous session ended with agents still running (2026-07-02 17:37)
Recover 2 agents (claude, codex)? [Y/n]
```

After a reboot the first line reads `rimz: machine rebooted since this room was last open (...)`. Rebirth recovery reports on stderr as `rimz: resumed 2 agents: ...`, and any left behind as `rimz: not resumed: <label> (<reason>)`. When some agents cannot be resumed, RimZ lists each with its reason and asks a second question, whether to drop them, which defaults to no: kept agents are offered again at the next rebirth. `--no-resume` skips recovery and brings the room up with no agents, and so do `[resume] on_rebirth = false` and answering `n` to the first question. Typed at a terminal, both are one-way: RimZ records the agents it did not recover as ended, so a later start without the flag has nothing left to seed from. Their transcripts and history stay on disk.

A running room never asks a recovery question, including web and remote entries, and opens no recovery tabs on entry. When agents remain parked it prints one stderr notice naming their count: `rimz agents resume <lane>` brings a lane back, and an attended `rimz start --no-resume` ends the parked candidates. The latter prints an ended count instead. A `--no-resume` entry into a running room with nothing parked prints `rimz: --no-resume changed nothing: the room was already running with no parked agents`. With recovery on, even an unattended entry retires an old parked team session whose seat a live replacement already fills. An unattended rebirth resumes what it can and keeps the rest parked for an explicit resume or a later rebirth. The `[resume]` settings are in the [configuration guide](../../guide/configuration.md#resume).

### Accounts

`--account <KIND@NAME>` (for example `--account claude@work`) pins that provider's launch account from accounts declared with [`rimz accounts`](./accounts.md); `default` pins the provider's own home. Pins persist across starts. Without a pin, each launch follows the granted `account:<provider>` item in `.rimz/config.toml` `[accounts]`, then the machine's `[accounts.use]`, then `default`, live. Without `--account`, start writes no pin. On re-entry from outside the room, the flag can pin an inheriting provider or repeat its existing pin, but not replace a different pin. `rimz accounts use` pins future launches inside a running room; `--reset [KIND]` unpins one provider or every pinned provider in the room, without changing running agents' accounts. Start warns about configured account problems and opens the room; the warning stays in `rimz doctor` until the next start or attach judges it again, and in the sidebar until then or until you dismiss it there with `Esc`. A launch using the broken selection refuses, never switching to `default`. An explicit `--account` request still refuses if invalid, conflicting, or unable to launch. These are the problems and fixes:

| Case | Fix it names |
| --- | --- |
| `--account` differs from an existing pin for that provider | `rimz accounts use <KIND> <NAME>` inside the room |
| Any `--account`, when you run `start` inside a session of the selected backend and the room is running | `rimz accounts use <KIND> <NAME>` |
| Any `--account`, when you run `start` inside a session of the selected backend and the room is not running | Detach and rerun the same command |
| A provider inherits and the project's `account:<kind>` item in `[accounts]` is held (`new`, `changed`, or `unreadable`) | `rimz trust grant account:<kind>` (or review with `rimz trust`). Other providers and pinned providers are unaffected. |
| The machine `config.toml` is unreadable | Correct the file; `rimz config get` shows the strict error. Every launch refuses until `config.toml` is readable, including providers pinned to `default`. |
| A deciding `[accounts.use]` entry names an undeclared account | `rimz accounts add <kind> <name>`, or clear it with `rimz accounts use --global <kind> default` |
| A deciding `[accounts.use]` entry names an account for a provider without named accounts | `rimz accounts use --global <kind> default` |
| The account is not declared | `rimz accounts add <kind> <name>` |
| The account's home is missing or lacks RimZ hooks | `rimz accounts add <kind> <name>` |
| The account's hooks are installed but the agent has not trusted them | The agent-specific step the error prints |

The workflow is in the [accounts guide](../../guide/accounts.md).

### Browser access at start

When `[web] enabled = true`, `rimz start` also starts the writable browser daemon. This is best-effort: a missing ttyd or an occupied `[web] port` prints a warning (`rimz: browser daemon was not started: ...`) and the room opens anyway. `rimz attach` does not start the daemon. [`rimz web`](./web.md) inspects and controls browser access.

## Pick a session

```sh
rimz sessions
```

`rimz sessions` opens a full-screen manager of every live RimZ room on the machine. Each room is a two-line card: the repository name and path, then live agent counts by kind (`claude ×2`), a `●` count of agents that need attention, and the session, token, and spend totals of the sidebar's headline window ([`spend_window`](../../guide/configuration.md#sidebar-rendering)). Rooms with a prompt in the last 24 hours come first, newest prompt first; the rest follow by the time RimZ last wrote the workspace record, then by repository name and project path. A narrow terminal drops the card's right-hand metrics rather than wrapping them: the token total goes first, then the session count. The dollar figure always stays. Detaching from a room you entered returns you to the manager.

| Key (room list, filter closed) | Action |
| --- | --- |
| `↑` `↓`, `k` `j`, scroll wheel | Move the selection |
| `Enter`, or click the selected card | Attach to the selected room |
| Click another card | Select it |
| `n` | Open the new-session selector |
| `/` | Open the filter on repository name and path |
| `Esc` | Quit |
| `Ctrl-C` | Quit |

| Key (filter open) | Action |
| --- | --- |
| Any printable key, including `j`, `k`, `n`, and `/` | Add to the filter |
| `Backspace` | Delete the last filter character |
| `↑` `↓`, scroll wheel | Move the selection |
| `Enter`, or click the selected card | Attach to the selected room |
| Click another card | Select it |
| `Esc` | Close the filter, keeping its text applied and visible |
| `Ctrl-C` | Quit |

The filter is case-insensitive. The filter line stays visible. Its cursor appears only while the filter is open; reopen it with `/` to edit or backspace away the text.

The new-session selector opens on `$HOME` (the current directory when `HOME` is unset). It lists dormant known workspaces, then the browsed directory itself as `.`, then its non-hidden subdirectories by name. Typing filters the list, case-insensitively, on each row's name and `~`-relative path.

| Key (new session) | Action |
| --- | --- |
| `↑` `↓`, scroll wheel | Move the selection |
| `→`, `Tab` | Descend into the selected directory |
| `←`, or `Backspace` with an empty filter | Go up one directory |
| `Enter` | Create the room for the selected path and attach |
| `Esc` | Return to the room list |
| `Ctrl-C` | Quit |

An unreadable directory shows an empty directory list with the notice `could not read <path>: <error>`. `rimz sessions` refuses to run inside Zellij or tmux and points at `rimz attach`. Without a terminal on stdin and stdout, it prints the live sessions in its error message, ends with `for a list, run: rimz list`, and exits 1.

The browser's room picker is the same manager ([web guide](../../guide/web.md)).

## List rooms

```sh
rimz list [-a | --all] [--json]
```

`rimz list` (alias `rimz ls`) joins RimZ's workspace records with the live Zellij and tmux sessions, matched by session name. By default it shows running rooms and rooms active in the last 24 hours; `--all` adds dormant ones. A room's activity is the newest modification time of its event log and `workspace.json`. Running rooms sort first, then by most recent activity, then by workspace id. It reads records only and changes no room.

| Column | Content |
| --- | --- |
| `ROOM` | Multiplexer session name, the argument to `rimz attach`. The current room has `(here)` after its name. |
| `PROJECT` | Project root, abbreviated with `~` under your home directory. |
| `MUX` | `zellij`, `tmux`, or `-` when no session is live. |
| `LAST ACTIVE` | Relative age of the last activity, such as `5h ago`, or `-` with none. A stopped room whose last session died shows the death instead, such as `crashed · 16 agents · 2h ago`, `rebooted · 1 agent · 2h ago`, or `rebooted · 2h ago` when it lost no agents. |

With no rows, human output leaves stdout empty and prints a hint on stderr. If the default view hides dormant rooms, the hint gives their count and names `rimz list --all`. With no known rooms, it says to run `rimz` in a project. Both exit 0. An empty JSON view prints `[]` on stdout and nothing on stderr.

`--json` prints an array with one object per row:

| Field | Type |
| --- | --- |
| `workspace_id` | string |
| `project_root` | string |
| `session_name` | string |
| `running_on` | `"zellij"`, `"tmux"`, or `null` |
| `last_activity` | RFC 3339 timestamp or `null` |
| `last_death` | death summary with a UTC `YYYY-MM-DD HH:MM` time, such as `crashed · 16 agents · 2026-07-02 17:37`, or `null` |
| `current` | boolean: whether this is the calling pane's verified room |
| `last_death_detail` | object with `cause` (`"crash"` or `"reboot"`), `at` (RFC 3339 timestamp), and `lost_agents` (array of objects with `kind`, `agent_id`, and optional `name`), or `null` |

## Set up the machine

```sh
rimz setup [--config-only | --reset]
```

`rimz setup` prints a report in every mode: `multiplexer` (the selected backend and its version), `agents` (the supported agents whose binary RimZ found, then `N more supported: rimz doctor` for the rest), and `config` (the config directory, `new` or `present`). Paths under your home use `~`. It then acts according to how it was run. Agents with blocked hook installation are excluded from the `rimz hooks install` hint.

| Run | What it changes |
| --- | --- |
| From a terminal | Writes missing config files from the templates and merges existing ones against them without asking, repairs `~/.rimz` fragments, writes a missing `remote.toml` template, and refreshes the read-only copies of the built-in consensus and the shipped `reflect` consensus piece. On a fresh machine it then asks, numbered `N of M`: hooks (only when a detected agent needs an install or refresh; installs at its yes), the multiplexer (only when both are installed and no mux flag was given), room keys, truecolor, Nerd Font icons, pet, and while-you're-away rows (row numbers flip a row). When `config.toml` existed before the run it skips the walk. Both end on a review: Enter writes each answer that differs from the config, a row number reopens a question, `a` asks them all, `q` or end of input writes nothing. |
| `--reset` | From a terminal only. Names `config.toml`, `theme.toml`, and `loop.toml` and asks `Reset them?` (default no); no prints `Nothing changed.` and exits 0, yes overwrites the three with the templates, with no backup, and continues as on a fresh machine. Without a terminal it exits 1 and changes nothing. Conflicts with `--config-only`. |
| `--config-only` | Merges config against the templates, repairs `~/.rimz` fragments, and writes missing files, including the remote template and the built-in consensus and `reflect` piece copies. Installs no hooks, grants no trust, and changes no keys, appearance, or automation setting. `--yes` remains an accepted hidden alias. |
| Without a terminal and without `--config-only` | Nothing. Prints the report and `Setup changed nothing: there is no terminal to ask from.` Then names `rimz setup --config-only` for config and, only when agents lack hooks, `rimz hooks install` with their count. |

A merge names every file it wrote or left untouched and every key it skipped; `--config-only` also prints `Merged <file> - kept N setting(s)` for each file it merged. An unparseable file is left as it is, and interactive setup stops at that point until you fix it. What a merge keeps and removes is defined in the [configuration guide](../../guide/configuration.md#generate-and-refresh-the-files). The hook summary points at `rimz hooks install --dry-run` for the exact diffs. `--reset` and [`rimz config init --force`](./config.md#write-the-templates) are the clean resets. The walkthrough is the [setup guide](../../guide/setup.md).

## Diagnose with doctor

```sh
rimz doctor [--audit] [--json] [--no-log-text] [--output <PATH>] [--clear]
```

`rimz doctor` reports the machine, the backend, and the room for the current directory in one pass. It does not reconfigure the room, and it exits 0 whatever it finds; read the closing fix block, or the JSON, to act on the result. It briefly starts configured language servers that are not already running to check startup, then terminates their process groups. Without `--clear` or `--output`, RimZ writes no state, including with `--audit` or `--json`; pack checkout checks disable Git's optional index locks, and a configured server may write its own files. `--clear` writes a history watermark; `--output` writes the named report file.

| Flag | Effect |
| --- | --- |
| `--audit` | Widen every section to all its rows: observed agent sessions, loop tasks, language servers, and retained message failures. Also measure disk use for `STORAGE` and `TEMP UNITS`, walking the RimZ home, with per-folder room entry counts and warnings on unswept growth. For a bug report: `rimz doctor --audit --no-log-text --output doctor.txt`. The audit can take minutes; an agent runs it under [`rimz shell`](./shell.md). |
| `--json` | Print the report as one `rimz.doctor.v1` JSON document, including top-level `audit: false` or `true`. |
| `--no-log-text` | Omit multiplexer log record text from summaries, samples, and excerpts in either output format; retain severity, timestamps, counts, Zellij module targets, and RimZ-authored diagnoses. |
| `--output <PATH>` | Write the report to `PATH` atomically instead of stdout. Human output is written without color. |
| `--clear` | Before reporting, dismiss this workspace's recorded diagnostics, last incident, message failures, and multiplexer log records up to now. |

When stderr is a terminal, a delayed stderr progress line names the oldest check still running and counts the others, including with `--json`, `--output`, or piped stdout. It clears before the report prints. The usual `RIMZ_NO_PROGRESS` and agent-environment gates also apply.

The room section also lists each configuration setting skipped at its latest start or attach, with the recorded warning and fix. In JSON the room object carries `skipped: [{"setting": "...", "message": "..."}]`, or an empty array. These recorded warnings remain until the next room entry judges the configuration again.

When `agents.shell` is a bare name, an informational row after the skipped settings shows `"bash" → /usr/bin/bash` for the room's saved lookup. Without a matching saved lookup, it shows doctor's own PATH hit, or `not on PATH`, marked `not saved by the room; each launch looks it up`. When the saved path is no longer a file, it shows the same lookup marked `saved path <path> is no longer a file; each launch looks it up`, and the gone path never appears as the arrow target. Other distinct files on doctor's PATH follow with a `rimz config set agents.shell <path>` pin command; copies of the same file collapse. This row adds no warning or problem to the tally. JSON adds `mux.ready.room.agent_shell` with `name`, `path` (or `null`), `saved`, and `also_on_path`; the field and row are omitted for an unset or absolute value. A gone saved path reports `saved: false` and doctor's own lookup in `path`, without an additional field.

For a live room whose key record shows bound keys, a `room keys` row compares your saved keys with the ones the room last bound, by keymap label: `saved tmux keymap · bound tmux keymap` when they match, with `(keys differ)` after the saved label when both share a label but not their keys. When they differ, the row adds `· rimz reload applies the saved keys` if RimZ never sent the saved keys, `· sent <age> ago` for 15 seconds after it sent them, and `· tried <age> ago, not taken` once those 15 seconds pass without the room binding them (`· not taken` when an older RimZ sent them). Only `not taken` counts as a warning, with `rimz reload` as its fix. On Zellij 0.46 and newer, which loads no plugins while no client is attached, a room with no client attached reads `· applies when a client attaches` in place of `not taken`, as information. JSON adds `mux.ready.room_keys` with `saved` and `bound` labels, `state` (`bound`, `pending`, `just_sent`, `not_taken`, or `awaiting_client`), and `sent_at_ms` for `just_sent` and a stamped `not_taken`. The row and field are omitted when the room is not live or its record shows nothing bound.

Plain `--json` carries multiplexer log text verbatim, up to 8 KiB per log record; add `--no-log-text` to omit it without changing other report sections.

The human report opens with the RimZ version, OS user, and binary path, then prints these sections in order. A section marked conditional appears only when it has something to show.

| Section | Reports |
| --- | --- |
| `WORKSPACE` | Workspace id, project root and root class, worktree root and branch, session name, socket-path headroom. |
| `MULTIPLEXER` | Backend and version against the floor, binary, server log scan and its scope, sockets, room ownership, skipped settings, bare-name agent shell lookup, room keys, session health, Zellij presence and plugins, ttyd. |
| `TERMINAL` | Color depth. |
| `HOME` | The RimZ home and whether `RIMZ_HOME` set it, the definition root `RIMZ_AGENTS_HOME` points at when it is set, and one warning naming legacy XDG roots still on disk but not read. The closing block carries the manual [move steps](../../guide/configuration.md#moving-from-the-xdg-roots). |
| `MACHINE CONFIG` | Parse and validation errors in the machine config files and `~/.rimz` fragments, with paths and fixes. When `config.toml` is readable, prints the configured `[middleware] launch` chain in order as `launch middleware` (omitted when empty), followed by one load-check row per listed stem: `<stem> (<path>): loads` when healthy, or a counted warning `<stem> (<path>): <error>; launches refuse until it loads` with a closing fix to repair or create the file or remove its stem from `[middleware] launch` in `config.toml`. JSON carries `machine_config.launch_middleware` (array in order, `[]` when empty, omitted when `config.toml` is unreadable) and `machine_config.launch_middleware_checks` (array of `{stem, file, ok, error?}`, omitted when empty). When `config.toml` declares [data sources](../middleware.md#data-sources), prints their names as `middleware data`, then one row per source headed `` <name> (`<command>`, every <every>) ``: `: last read <age> ago` when its last refresh succeeded; a counted warning `: <error>` with the fix `` run `rimz middleware refresh <name>` `` when it has no usable record (never refreshed, its command changed, or its record is unreadable); or a counted warning `: refresh failed: <error>; last read <age> ago` (without the age when no refresh has succeeded) with the fix `` run `rimz middleware refresh --force <name>` ``. When sources are declared, the loop timer is not active, and no known room has a fresh sidebar, a counted warning `middleware data refreshes only while a room is open or the loop timer is active, and neither is` closes with the fix `` open a room, or run `rimz loop timer install` ``. JSON carries `machine_config.data_sources` (array of `{name, command, every, verdict, age_ms?, error?}` in name order, `verdict` one of `ok`, `never_run`, `failed`, omitted when empty) and `machine_config.data_sources_unscheduled` (`true`, omitted when false). |
| `PACKS` | Conditional on a recorded Git source or an unreadable installation record. Read-only checks of RimZ-owned checkouts: clean, modified (tracked edits, deletions, non-ignored untracked files, or HEAD different from the recorded commit), or unreadable. Linked sources are not checked. Modified and unreadable checkouts warn with preservation and repair instructions in the closing block. A record problem already counted under MACHINE CONFIG is not counted again. JSON always carries `packs` after `machine_config`: `ready.checkouts` in record order, or `unavailable.error`. Each checkout has `packs`, `source`, `commit`, `path`, and `state`; modified rows add `changed` and, only when different, `head`; unreadable rows add `error`. |
| `SANDBOX` | Isolation mode in effect, bubblewrap path and version, mount probe result. Off Linux, the probe row is an uncounted statement that scoped isolation needs Linux, with no fix. An uncounted informational `fallback` row names configured scoped settings running on the host; it is omitted when none do. JSON always carries `sandbox.scoped_fallbacks`, an array of setting labels (`"agents.isolation"`, `"profile <name>"`), empty when none fall back, under the unchanged `rimz.doctor.v1` schema. |
| `HIBERNATE` | Whether agent hibernation is enabled, whether swap freezing and automatic unloading are active (`yes`, `yes (swap only)`, `unload only (swap skipped: <reason>)`, or `skipped: <reason>`), and the `unload` row (`after <duration>`, `off`, or why unloading is skipped); on Linux, swap checks cover the systemd executable and user manager, delegated memory controller, `cgroup.freeze`, `memory.reclaim`, visible swap, and ancestor swap limits, with a fix per failure. Off Linux, swap unavailability is uncounted information. Capability failures are warnings; invalid durations are errors. Zero free swap warns without disabling hibernation. See [configuration](../../guide/configuration.md#agent-hibernation). |
| `HOOKS` | Agents reporting to RimZ, status rows for hooks needing attention, and agents not found on the machine. Installed integrations whose RimZ-owned content differs from this build warn as `out of date`, below disabled and untrusted hooks; they still report, so they also count in the reporting roll-up. Their JSON status is `{"state":"outdated","files":["<absolute path>"],"fix":"<text>"}`. Hook fixes appear in the closing block, naming home-relative files and `rimz hooks install <kind>` for updates. An uncounted prompt-cache fallback line names installed kinds whose static settings and defaults use the fallback for any sign-in mode, including unknown, with a per-kind configuration hint; it is omitted when none do. JSON always carries `prompt_cache_fallback: {"ttl": "off", "kinds": ["amp", "pi"]}` (configured duration, `"off"`, or `"infinite"`, sorted kinds, possibly empty) under the `rimz.doctor.v1` schema. Live cache writes may override this static summary. Another uncounted line, `mid-turn smart-compaction reminder skipped: ...`, lists detected kinds that skip [the mid-turn compaction reminder](../../guide/configuration.md#smart-compaction), each with its reason, and is omitted when none skip. JSON always carries `soft_compact_skips`, an array sorted by kind, with `kind` and `reason` (`no_compact_command`, `no_live_context_reading`, `no_compaction_signal`, `no_turn_start_hook`, or `no_hook_context`); it is empty when none skip. An uncounted line per detected kind whose install ships RimZ's MCP server (Antigravity's plugin `mcp_config.json`) names the server and its file, with `rimz hooks install <kind>` when the entry is missing or drifted, or the fix when the provider's config switches it off. JSON always carries `mcp_servers`, an array of rows with `kind`, `name`, `config`, `status` (`current`, `missing`, `drifted`, or `disabled`), and `fix` when the status is not `current`. Detected kinds with a per-turn non-rule customization token cap (Antigravity's 20,000-token budget) print an estimated total (`antigravity: ~<tokens> / 20,000 customization tokens (estimate)`), uncounted below 16,000 estimated tokens and counted as a problem at or above 16,000 with its repair in the closing block. JSON always carries `customization_budgets`, an array of rows with `kind`, `estimated_tokens`, `warn_tokens`, `limit_tokens`, `unhidden_rimz_agents`, `status` (`ok`, `near_limit`, or `over_limit`), and `fix` when the status is not `ok`. |
| `FOLDER TRUST` | Conditional on a resolved workspace. Detected agents' folder-trust decisions under this room's accounts (outside a room: granted project `[accounts]`, then machine, then provider default, as a new room there would). The decided summary names `kind@login`; undecided or restricted rows warn, with fixes in the closing block. JSON: `folder_trust.ready.rows`. See [agent folder trust](./hooks-trust.md#agent-folder-trust) for the states. |
| `EMPTY-DIR` | Warns when configured `empty-dir` profiles start in your project instead of the empty folder: the account saved it as untrusted, its trust cannot be written, its grant would trust a wider folder, or the provider trusts each folder separately outside Git (Grok). Accounts a fresh launch can grant automatically are omitted. Human rows merge accounts with the same provider, profiles, state, key, and fix; findings give the effect before the cause, and each fix appears once in the closing block. Also warns about stray files in `~/.rimz/empty`, even without a workspace or configured profile. Omitted when there is nothing to warn about. JSON stays per account: `empty_dir.rows` (folder-trust rows plus `profiles`), `empty_dir.check` (`ready: null` when clean, or `unavailable.error`), and optional `profiles_error` when project profiles could not be loaded for configured machine profiles. See [empty-directory folder trust](./hooks-trust.md#empty-directory-folder-trust). |
| `ACCOUNTS` | Conditional. Each default or named account's home, launch problems, integration updates, cache-only usage standing, and default layers: `this room`, `this project`, `new rooms` ([`rimz accounts list`](./accounts.md#list) explains each layer). Named accounts warn as `integration out of date` whether or not the room uses them; their closing fix names the files and `rimz accounts add <kind> <name>`. Shared files are reported once, under `HOOKS` when the default home reaches them. JSON rows add `outdated: {"files":["<absolute path>"],"fix":"<text>"}` only when detected, even if a launch problem takes priority in text. Standing is `ready`, `spent, resets in <countdown>` as uncounted context, or `out of credits, no reset` as a warning. Every cached reading includes its age. Limit-paused or failed agents on a spent or exhausted account are named here rather than counted again in `AGENTS`. Launch problems outrank integration updates, which outrank standing, with their specific repair in the closing block. JSON rows include `room`, `machine_default`, and nullable `usage` with `standing` (`ready`, `spent`, `exhausted`), `resets_at`, `read_at`, and `agents`. No provider refresh is performed. |
| `AGENT PLUGINS` | Conditional. Each plugin manifest, its validation result, and its probes. |
| `LOOP TASKS` | Fresh throttle problems, then task count and how many need attention, invalid or unscheduled tasks and tasks holding worktrees, followed by loop timer state. A `disk floor` warning names each distinct task write path below configured `min-disk`; free space there or lower `[throttle] min-disk` in `~/.rimz/config.toml`. Disk readings cover machine and instance tasks plus granted project tasks from every known room, including each `each-worktree` task's owned fan-out checkouts; held project tasks are skipped. An `agent count` warning probes all known rooms when either machine cap is set; repair or remove the named workspace, or unset `[throttle] max-parallel-agents` and `max-parallel-automation` in that file. These fresh readings take no ticket or queue lock and write no workspace repairs; a warning can appear with no start currently held. JSON `loop_tasks.throttle_holds` is an array of `{hold, text}` fresh findings (`disk` or `store`), `[]` when none. A machine task with a missing, empty, or relative root is a Problem, not an unscheduled task; set an absolute `root` or remove it with `rimz loop remove <NAME>`. Refused repository task rows from `.rimz/config.toml` and whole-file repository task load failures also report as invalid Problems (reusing the task-row shape in JSON with `valid: false`), while healthy repository tasks stay out of the task table. A holding row says `holds worktree NAME` even without `--audit`; it is information, not a warning. JSON task rows always include `holds_worktrees`, an array of held RimZ-owned worktree paths (`[]` when none). The task table keeps its machine-and-instance scope for healthy tasks; `--audit` lists every such task with target (`check` for command-only tasks), trigger, root, and room state. Warns when a live clock task has neither an open room nor an active timer. |
| `LSP` | Running, starting, indexing, and crashed machine-wide shared servers, ordered by running then alarms then the rest, with checkout and server breaking ties, plus recorded crash exit/stderr. Other rows collapse into `N more dormant or not started`, with `rimz doctor --audit` as the hint; `--audit` shows them all. Current-checkout startup checks and the last unrecovered refusal or queue timeout follow, naming the event and its age. Memory-pressure and recycled dormancy are neutral, not warnings. |
| `REMOTE CONTROL` | Remote-control hosts and their readiness, or `off`. A host skipped at room birth reads `off for this run`, with its blocker and fixes underneath. |
| `STORAGE` | A hint to use `--audit` for RimZ's disk use by area. Default runs do not walk file trees; JSON omits `disk_usage`. With `--audit`, keeps the total and area/size/path table, then shows the room's path, total entries and bytes, and its ten state folders with entries and sizes. Entry counts include every name below the measured directory (files, directories, symlinks, and each hardlink name), not the directory itself. Sizes are apparent bytes, including directories; a hardlinked file's bytes are charged to its first-seen name in the home walk. Symlinks below the RimZ home are not followed. Warns above 150,000 entries only in folders RimZ never sweeps: `shared/`, `cache/`, and the team notes archive (`team-notes/`) while `gc.team_notes_retention` is `forever`. A duration retention makes that archive swept, so it never warns. Each warning's closing fix names the folder path and its largest direct child directory, when present. Nothing is deleted. JSON keeps `disk_usage.total_bytes` and `roots`, and adds `room` with `path`, `present`, `entries`, `bytes`, and ten `folders` in class order. Folder fields: `name`, `path`, `present`, `entries`, `bytes`, `never_swept`, optional `largest: {name, entries}`, and `fix` exactly when warned. With no resolved workspace, JSON omits `room` and human output says so. An uncreated room has `present: false` and ten absent rows in JSON; human output gives one line without a folder table. Absent folders show `-` cells. |
| `TEMP UNITS` | Machine-wide free space and configured floor, reclaimable unit count, count past the grace and the earliest time a unit still inside the grace becomes reclaimable (omitted when every reclaimable unit is already past the grace and waits for the next sweep), and in-use unit count. `--audit` adds byte totals for reclaimable and in-use units. With `gc.auto = false`, an uncounted `eviction` row names the pressure-eviction pause, even above the floor. Below the floor, warns when reclaimable units exist: normally `rimz gc --tmp-floor`; while paused, `rimz config set gc.auto true` resumes pressure eviction, and `rimz gc --all` is offered only when units are past the grace, with their count. With none reclaimable, reports a problem and asks you to stop or restart the agents holding the largest units (`rimz agents show @handle` prints the path). While paused, those stopped agents' units remain until eviction resumes, or a hand `rimz gc --all` removes them once past the grace. JSON: `temp_units.ready` contains filesystem byte figures, unit counts, `eviction_paused` (always present, true exactly when `gc.auto = false`), and nullable `earliest_reclaim` (null when no reclaimable unit is still inside the grace); `reclaimable_bytes` and `in_use_bytes` are present only with `--audit`. An unavailable inventory is `temp_units.unavailable.error`. Collection is read-only, with no cache writes. |
| `PROTOCOLS` | Conditional on a resolved workspace. Event and sidebar protocol versions, and build drift between writers. |
| `TRUST` | Conditional on a resolved workspace. Per-item summary (`no project items`, or counts such as `2 granted, 1 new, 1 changed`), with non-granted items indented beneath it (`<kind>:<name>  <state>`) and their grant fixes in the closing block, plus a `definitions` row listing `.rimz/` definition paths when present (JSON `trust.ready.items` carries `{id, kind, name, state, granted_at?, reason?}`, `trust.ready.definitions` omitted when empty, and `trust.ready.extra_unreadable_count` omitted when zero for unreadable repository files not already represented by an `unreadable` item). Each failed or unreadable repository Markdown definition prints a counted warning beneath the trust line attributed to its `.rimz/<namespace>/...` path, while each retired `.rimz/config.toml` definition row or project config load error is attributed to `.rimz/config.toml`; all of them appear in JSON `trust.ready.definition_errors` (omitted when empty). Each broken or unreadable repository workflow embedded definition prints a counted warning attributed to its project-relative file or directory path (with a fix naming that path) and appears in JSON `trust.ready.workflow_definition_errors` as `{path, message}` items (omitted when empty). In every state with a project config, each key no project reader reads (removed keys, machine-only keys, superseded `.rimz/config.toml` definition rows, and task-row machine-state keys) prints a counted warning beneath the trust line, with its own fix in the closing block, and appears in JSON `trust.ready.unread_keys` as `{key, message, fix}` items (omitted when empty). `key` is the TOML dotted key, with each segment that is not a bare key quoted and its control characters escaped. |
| `AGENTS` | Conditional on a resolved workspace. Live counts and failed or paused rows using card status, with handle, name (the agent's name written as an address when it differs from the handle, `-` otherwise), account, branch, reason, and age. A live Codex agent whose configured compaction count is lowered gets a counted warning even when otherwise healthy; the reason names the configured count, effective point, model, and raw session window. Its closing fix names the account's `config.toml` to raise `model_context_window`, or, when already at model capacity, a lower `auto-compact` count wherever the launch sets it (team role, profile, harness base, else `[harness] auto_compact`), naming the agent's launch profile when it has one. A live Claude session the RimZ mod never reported from, a child launched through `rimz subagents` included, gets a counted warning, `the RimZ mod never reported`; its closing fix is `rimz hooks install claude` (`rimz accounts add claude <name>` for a named account), then `rimz agents restart <handle>` (a new session when the agent cannot be restarted), and it names an organization policy or a `CLAUDE_CODE_PLUGIN_DIRS` set in Claude's own environment as what else keeps the mod from loading. A checked-in session whose row has finished a turn since it checked in gets a counted warning for each signal the mod has not sent: `the RimZ mod sent no readings` (no report carried a context window) and `the RimZ mod sent no turn report` (no tool-call or turn-end report whose transcript RimZ read); their closing fix is the same install and restart, to load the current mod. A Claude session on a login whose managed settings set `allowManagedModsOnly`, `allowManagedHooksOnly` or `disableAllHooks` gets neither warning; its reason reads ``RimZ mod blocked by `<key>` in <file>``, uncounted. Provider-native subagent rows, launches that have not registered a session yet, ended sessions, and other kinds never get these warnings, so a room with no live Claude session shows nothing new. Limit failures attributed to a spent or exhausted account are uncounted context; an independent compaction warning still counts. `--audit` includes all observed sessions. JSON rows add `handle`, `account`, nullable `turn_error`, and `attributed_to_account`, plus `compaction_lowered: {configured, effective, model, raw_window, max_window?}` only for live lowered counts, `mod_missing: true` only for a flagged Claude session, `mod_signals_missing`, listing `readings` and `turn_report`, only for a session missing either, and `mod_blocked: {key, file, disables_hooks}` only for a session on a blocked login. |
| `MESSAGES` | Conditional on a resolved workspace. Open-message counts and stuck deliveries needing attention. Recent terminal failures are one uncounted context line grouped by status, with `rimz message list --all --system` as the hint. `--audit` adds the retained failure table. JSON `failure_counts` counts failures before the ten-row table limit. |
| `DIAGNOSTICS` | Conditional on a resolved workspace. Incidents grouped from RimZ's diagnostic records, capped separately at twelve newest `investigate` and twelve newest settled incidents so routine records never hide an investigative finding. Plain mode prints the total post-watermark incident count, renders the retained investigative rows (noting any older investigative incidents omitted), and summarizes all post-watermark settled incidents by kind before trimming. `--audit` includes the retained settled incidents with their times and summaries as uncounted context and notes any older investigative or settled incidents omitted. JSON always carries `omitted_investigate`, `omitted_settled`, and `settled_counts` alongside `incidents` under `diagnostics` when ready. |
| `LAST INCIDENT` | Conditional. One context line naming how the previous session died and when. Lost-agent names, recovered count, and forensics path remain in JSON. |

Account-link upkeep is `contained` context, with removed names and moved-aside names and paths visible under `--audit`. A provider-state name set aside again for the same account is `investigate`, even across rooms; see [account linking](./accounts.md#add).

Rows have two tiers: `!` warnings and `✗` problems count as findings needing attention; `▸` context and `·` neutral background facts do not count. `✓` marks a healthy check. The closing block counts findings and names their sections, for example `✗ 2 problems in HOOKS, MESSAGES  ·  ! 1 warning in DIAGNOSTICS`, then lists problems followed by warnings. Findings in the same section with the same fix share one entry naming their count and subjects, with one `fix:` line; the headline still counts each finding. Entries keep the order of their first finding within each severity. With no counted findings, it prints only `✓ everything checked is healthy`. `--audit` widens rows, not the headline or fixes, with one exception: its `STORAGE` warnings on unswept folders count. Waiting agents are routed by the sidebar, and ended sessions are contextual history. Only diagnostic incidents still in the `investigate` state count toward it; `contained`, `recovered`, and `expected` incidents are summarized as context. Hook drain lag counts as one warning per episode until 15 quiet minutes pass; its row shows the worst sampled lag and peak sampled pending bytes.

The LSP startup checks use the current checkout's effective configuration and root markers. Running servers are not started again; held project servers are not executed. Checks run concurrently, waiting up to ten seconds for startup. Failures, invalid configurations, and held servers each count as a problem; a timeout is a warning. Fixes appear in the closing block (naming `rimz trust grant lsp:<name>` for held servers). An unrecovered refusal or queue timeout warns with readable memory figures and holders or its reason; for the same checkout and server, it disappears when a check finds the server `running`, or a running registry entry has a later ready timestamp (falling back to its start timestamp when readiness was not recorded). A `started` check also clears a refusal that names a reason, but never one with memory figures: the check starts the server without memory admission. A later dormant entry does not clear it. JSON adds `lsp.ready.checks`, sorted by server name, with outcomes `running`, `started`, `failed`, `timed_out`, `invalid`, or `held` (`held` rows carry `item`, `state`, and `fix`). No resolved workspace means an empty check array. When the checkout's `.rimz/config.toml` cannot be read or parsed, machine LSP checks still run, `lsp.ready.checks_error` carries the error, and doctor counts it as one problem.

`--clear` stamps the workspace, so records written before that moment stay out of this and every later report. The diagnostic files, server logs, and event log stay on disk. It fails when the current directory does not resolve to a workspace.

How to read each section and fix what it flags is the [troubleshooting guide](../../guide/troubleshooting.md#start-with-rimz-doctor). Static adapter coverage is a separate command, [`rimz coverage`](./maintenance.md#check-adapter-coverage).
