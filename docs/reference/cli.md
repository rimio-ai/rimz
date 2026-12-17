# CLI reference

`rimz` is one binary. Run bare `rimz` in a project and it opens that project's room, a Zellij or tmux session with the sidebar, and attaches you to it; every other command acts on the room for the directory you run it in, so the same command reaches the same room from any pane, worktree, or script on the machine. How RimZ picks the room from a directory is [the root model in ARCHITECTURE.md](../../ARCHITECTURE.md).

This page indexes every command and states the rules that hold across all of them. Each command page assumes these rules instead of repeating them, and `rimz <command> --help` prints the full flag list and defaults for any command or subcommand.

## Find a command

| Scene | Commands | Reference |
| --- | --- | --- |
| Open and attach a room | `rimz`, `start`, `attach`, `sessions`, `list` (alias `ls`), `setup`, `doctor` | [Getting started](./cli/getting-started.md) |
| Reach a room from elsewhere | `remote`, `web` | [Remote](./cli/remote.md) · [Web](./cli/web.md) |
| Run and steer agents | `agents`, `subagents`, `teams`, `asks`, `answer`, `submit`, `message` (alias `msg`), `shell`, `watch`, `transcript`, `pane`, `events` | [Agents](./cli/agents.md) · [Subagents](./cli/subagents.md) · [Teams](./cli/teams.md) · [Asks](./cli/asks.md) · [Submit](./cli/mcp.md#hand-in-an-answer) · [Message](./cli/message.md) · [Shell](./cli/shell.md) · [Watch](./cli/watch.md) · [Transcript](./cli/transcript.md) · [Pane](./cli/pane.md) · [Events](./cli/events.md) |
| Provider accounts and usage | `accounts` | [Accounts](./cli/accounts.md) |
| Shared code navigation | `lsp` | [Language servers](./cli/lsp.md) |
| Search cards, launch, run commands, and look up keys | `palette` | [Palette](./cli/palette.md) |
| Cost, usage, and budgets | `stats`, `budget` | [Stats](./cli/stats.md) · [Budget](./cli/budget.md) |
| Worktrees and schedules | `worktree`, `loop`, `workflow` | [Worktrees](./cli/worktree.md) · [Loop](./cli/loop.md) · [Workflow](./cli/workflow.md) |
| Hooks and trust | `hooks`, `trust` | [Hooks and trust](./cli/hooks-trust.md) |
| Configure appearance and behavior | `config`, `keys`, `list-themes`, `list-pets` | [Config](./cli/config.md) · [Room keys](#room-keys) |
| Refresh the data sources launch middleware reads | `middleware refresh` | [Middleware data sources](./middleware.md#rimz-middleware-refresh) |
| Load and customize definition and skill packs | `packs` | [Packs](./cli/packs.md) |
| Find RimZ's files | `paths` | [Paths](./cli/paths.md) |
| Save and list notes | `notes` | [Notes](./cli/notes.md) |
| Serve RimZ tools to a Claude, Codex, Antigravity, OpenCode, Pi, or Grok launch, and list them | `mcp serve`, `mcp tools` | [MCP server](./cli/mcp.md) |
| Read the sidebar | `sidebar frame` | [Sidebar frames](./cli/pane.md#render-a-sidebar-frame) |
| Navigate and act on cards | `sidebar walk`, `slot`, `last`, `filter`, `close`, `reopen` | [Sidebar cards](./cli/sidebar.md) |
| Show the dashboard, daemons tab, or a numbered terminal | `tab dashboard`, `tab daemons`, `tab terminal` | [Tab](./cli/tab.md) |
| Maintain and recover | `coverage`, `workspace`, `update`, `reload`, `sidebar repair`, `reset`, `gc`, `uninstall`, `ping` | [Maintenance](./cli/maintenance.md) |

Tab completion for commands, flags, and live room names is set up in the [shell completion guide](../guide/setup.md#shell-completion).

## Room keys

`rimz keys` prints the resolved per-machine room keymap, grouped by mode (modes with no bindings are left out), with each key's action name or quoted `rimz` command. It needs no running room. Inside a room, prefix `?` or `rimz palette --mode keys` opens the searchable [Keys tab](./cli/palette.md#keys). [Room keymap configuration](../guide/configuration.md#room-keymap) explains the style switch, prefix, and overrides.

## Global flags

These flags work on every command and in any position after `rimz`.

| Flag | Effect |
| --- | --- |
| `--root <PATH>` | Target the room for `PATH` instead of the one the current directory resolves to. See [Which room a command reaches](#which-room-a-command-reaches). |
| `--mux <zellij\|tmux>` | Use this backend for the invocation. See [Which backend a command uses](#which-backend-a-command-uses). |
| `--zellij`, `--tmux` | Shorthands for `--mux zellij` and `--mux tmux`. Passing more than one backend selector fails with `choose one of --mux, --zellij, --tmux` (exit `1`). |
| `--color <auto\|always\|never>` | When to color human output. Default `auto`. See [Color](#color). |
| `-h`, `--help` | Print the flags and defaults of the command it follows. `-h` prints the summary and `--help` the long form. |
| `-V`, `--version` | Print the RimZ version (top level only). |

Bare `rimz`, `start`, and `attach` also take launch options (`--attach`, `--no-attach` or its alias `--print`, `--no-resume`, `--refresh-ms <MS>`), and `start` takes `--account <KIND@NAME>`. `--attach`, `--no-attach`, and `--print` exclude each other. These options are covered in [Start the room](./cli/getting-started.md#start-the-room).

## Conventions

### Addressing agents

`message`, `transcript`, `pane`, and the `agents` management verbs name agents the same way: `@<handle>` for who, `#<channel>` for which named lane, worktree, or in-place team, or a raw pane id such as `tmux:%12`. The grammar is defined once, in [Addressing agents](./cli/agents.md#addressing-agents).

### Which room a command reaches

A command reaches the room for the directory it runs in. RimZ resolves that directory to its enclosing Git repository, else the nearest project-marker directory, else the directory itself, so every worktree of one repository shares one room.

Inside a room, panes carry the room's identity in `RIMZ_WORKSPACE_ID` and `RIMZ_PROJECT_ROOT`, set when the room is born. Commands that act on the running room or its agents (`accounts`, `agents`, `subagents`, `teams`, `asks`, `answer`, `submit`, `budget`, `message`, `shell`, `watch`, `loop` other than `loop add` and `loop explain`, `workflow`, `pane`, `palette`, `sidebar`, `transcript`, `events`, `hooks`, `gc`, `workspace rotate-events`) follow that identity, so they reach the same room even from a subdirectory that is its own repository. Commands that open, configure, or maintain a room by path (`start`, `attach`, `reset`, `web`, `worktree` other than `worktree status`, `trust`, `loop add`, `loop explain`, `doctor`, `setup`, `paths`, `workspace resolve`, `workspace migrate`) resolve from the directory alone. `worktree status` resolves its `PATH` (default `.`) to its Git top level and uses the pinned room when that top level lies under the pinned project root, otherwise static resolution. `middleware refresh` reaches no room. `notes` reaches no room: `notes add` records the pinned `RIMZ_PROJECT_ROOT` as the note's project when a pane carries it and resolves from the directory otherwise. A Git submodule is its own repository and gets its own room.

`--root <PATH>` overrides both. `loop add` and `loop explain` take their own `--root`, which defaults to `.`: for `loop add` it names the project root, and for `loop explain` the checkout to read. Use `--root` in a monorepo whose packages you run as separate rooms, or to reach a room from outside its directory.

A launch from an agent's pane with `--root` naming another room is refused; drop `--root` and use `--cwd <PATH>` to launch in another directory within the caller's room.

### Which backend a command uses

RimZ picks the multiplexer backend in this order and stops at the first step that decides:

1. `--mux`, `--zellij`, or `--tmux` on the command line.
2. The multiplexer you are already inside, detected from `ZELLIJ` or `ZELLIJ_PANE_ID`, then `TMUX` or `TMUX_PANE`.
3. `default` in the `[mux]` config table, when that backend is installed. When it is not, RimZ logs a warning and goes on to step 4.
4. The installed backend. When both Zellij and tmux are installed, RimZ uses tmux.

With neither installed, the command fails with `no multiplexer found: install zellij or tmux`. The `[mux]` table is described in the [configuration guide](../guide/configuration.md#multiplexer-room-options).

### Output for scripts

Parse `--json`, not the human tables. Read commands that print a table or card take `--json` and emit a machine-readable document; the human layout changes between releases to read better. Supervised runs (`rimz agents <spec> <prompt> -p`) shape their output with `--output-format text|json|stream-json` instead, described in [Supervised runs](./cli/agents.md#supervised-runs--p).

### Exit codes

Most commands exit with one of three codes:

| Code | Meaning |
| --- | --- |
| `0` | The command succeeded. |
| `1` | The command failed. The error is on stderr, usually with the fix. |
| `2` | The command line was invalid: an unknown command or flag, a value that does not parse, or `agents`, `subagents`, or `teams` run with neither a verb nor a launch target. |

Commands that report an outcome add their own codes, so a script branches without parsing output:

| Command | Codes | Reference |
| --- | --- | --- |
| `accounts redeem` | `0` reset, dry-run, or declined; `3` no credit; `4` nothing to reset; `5` already redeemed; `6` unknown; `7` cooldown; `1` refused or failed | [Redeem a credit](./cli/accounts.md#redeem) |
| `rimz`, `start`, `attach` | When the command enters the room, the multiplexer client's exit code once you detach | [Start the room](./cli/getting-started.md#start-the-room) |
| `remote connect` | `65` minor version difference, `66` major version difference, `67` path missing on the host, `127` no `rimz` on the host's `PATH`, `255` SSH failure. A fatal SSH run keeps its own status | [Remote exit codes](./cli/remote.md#exit-codes) |
| `agents -p`, `agents wait`, `subagents wait`, `teams wait` | The run's status: `0` completed, `1` failed, `122` launch refused (launch middleware or unreadable machine `config.toml`, on `agents -p`), `123` verify failed, `124` timed out, `125` budget exceeded, `130` canceled; `agents wait` and `subagents wait` also exit `75` while a run the waiting agent launched still runs, and the three waits when a prompt for the waiting agent is queued ([the message stop](./cli/agents.md#wait)) | [Supervised runs](./cli/agents.md#supervised-runs--p) |
| `agents <spec>`, `agents launch`, `agents resume`, `agents molt`, `agents fork`, `teams <team>`, `teams launch`, `message --create`, `workflow run` | `3` a non-interactive worktree launch (`-w`, or `--worktree` on `message --create`) needs terminal confirmation for a cross-repository root or an unmanaged worktree (`-p` and `--stay false` exit `2`); `4` the launch was declined at a cross-repository or unmanaged-worktree confirmation (`agents <spec>`, `agents launch`, `teams <team>`, `teams launch`, `message --create`, `subagents`, `-p`, and `--stay false`); `122` launch refused by [launch middleware](./middleware.md#results) or an unreadable machine `config.toml` (on `agents resume` when launching fresh seats, on `agents molt` with overrides, and on `workflow run -w` for a pre-run unreadable `config.toml`; a workflow step refusal fails the run rather than exiting `122`) | [Channel, worktree, and placement](./cli/agents.md#channel-worktree-and-placement) |
| `workflow wait` | `0` every awaited run ended done; `1` one ended failed or canceled; `2` an unknown run; `3` a run needs a person; `75` a prompt for the waiting agent is queued; `124` timed out | [`workflow wait`](./cli/workflow.md#workflow-wait) |
| `subagents <PROFILE>`, `subagents fanout` | `4` the launch was declined at a confirmation; `122` launch refused by [launch middleware](./middleware.md#results) or an unreadable machine `config.toml`; `125` a room or account cap, or a Qwen quota window, refused the launch; with `--wait`, the run's status | [Launch one child](./cli/subagents.md#launch-one-child) |
| `loop fire` | `0` when the fire started a run, a gate or overlap skipped it, or a delivery row delivered; `130` when Ctrl-C interrupts a watched command's check; `1` an error or a trust refusal | [Fire and stop a run](./cli/loop.md#fire-and-stop-a-run) |
| `lsp` queries and checks | `1` target or server-selection failure; `2` invalid query server name; `3` no server or stopped (except memory pressure); `4` not ready: indexing, no answer in time, or memory; `5` name not found; `6` name ambiguous; `7` anchors failed | [Shared language servers](./cli/lsp.md#exit-codes) |
| `lsp status`, `lsp stop` | `1` multiple servers, broker failure, or a stop that left an alarm recorded; `2` unknown server name or missing checkout path; `status` alone: `3` no matching server; `stop`: `0` on a no-op | [List and stop](./cli/lsp.md#list-and-stop) |
| `lsp attach` | `3` admission timeout/refusal, broker refusal, or broker connection closing/failing | [Editor attachment](./cli/lsp.md#attach) |
| `answer` | `2` the target is not asking, its ask is missing or replaced, or its pane cannot be reached; `3` the answer is invalid or must be given in the pane (the error gives a focus command); `4` the agent did not confirm before the deadline: check, do not resend | [Answer an ask](./cli/asks.md#answer-an-ask) |

### Durations

A duration is one integer followed by one unit: `30s`, `15m`, `4h`, `30d`. Compound values such as `1h30m` are rejected. The units are `ms`, `s`, `m`, `h`, and `d`, and each flag accepts the subset that fits it (a supervised `--timeout` takes `s` through `d`, and `agents top --interval` stops at `m` and also reads a bare integer as seconds). A value with a unit the flag does not accept fails at parse time and lists the units it takes:

```console
$ rimz gc --older-than 1h30m
error: invalid value '1h30m' for '--older-than <OLDER_THAN>': unknown duration unit `h30m`; use s/m/h/d

For more information, try '--help'.
```

### Color

`--color auto`, the default, colors stdout and stderr each when that stream is a terminal. The environment adjusts that decision, checked in this order:

| Condition | Result |
| --- | --- |
| `NO_COLOR` is set and non-empty | No color. |
| `CLICOLOR_FORCE` is set and non-empty | Color, even through a pipe. |
| `CLICOLOR=0` | No color. |
| The stream is a terminal, and `TERM` is set to something other than `dumb` (or `CLICOLOR` is set, or `CI` is set) | Color. |
| Anything else | No color. |

`--color always` and `--color never` skip these checks.

### Agent prose

Agent-authored text that a command prints in full, such as a supervised run's answer, a message body, or an ask's context, renders as Markdown when stdout is colored: headings, emphasis, links, lists, task lists, code, quotes, and tables, wrapped to the terminal width (at most 100 columns). When color is off (piped output, `--color never`, or the environment rules above), the same text prints exactly as the agent wrote it, which is what scripts and other agents read. `--color always` forces the rendered form through a pipe. `--json` output and one-line previews always carry the raw text.
