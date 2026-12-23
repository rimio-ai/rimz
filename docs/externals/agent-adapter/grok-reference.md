# Grok Build protocol reference

> RimZ's Grok adapter mapping lives in [adapter_grok.md](../../internals/agents/adapter_grok.md). The provider-neutral agent model is [model.md](../../internals/agents/model.md), the account and spend model is [providers.md](../../internals/agents/providers.md), and the adapter playbook is [agent-adapters.md](../../contributing/agent-adapters.md).

This page records the upstream surface of xAI's Grok Build CLI (`grok`) on the unified 2.0.x channel that a RimZ adapter binds to. It covers launch modes and CLI flags, unified `agent-host` session storage and transcripts, native lifecycle hooks, the status line, account identity and billing quota, folder trust, permissions, sandbox profiles, headless structured output, ACP mode, MCP servers, skills, rules, and TUI terminal controls. It describes what upstream ships and makes no claim about what RimZ supports.

## Baseline and sources

The release baseline is Grok Build **2.0.15** on the unified channel, checked 2026-12-12 against the installed Linux x64 binary (`~/.grok/bin/grok`). `grok --version` prints `grok 2.0.15 (f5c6f2a85b5a, public 1.0.106) [unified]`, and `grok version --json` prints `{"currentVersion":"2.0.15 (f5c6f2a85b5a, public 1.0.106)","channel":"unified"}`. This refresh extends the earlier 2.0.6 (2026-12-01, `grok 2.0.6 (945b2101f8a1, public 1.0.97) [unified]`) and 2.0.7 (2026-12-02, `grok 2.0.7 (11c359439e88, public 1.0.98) [unified]`) baselines; facts not re-observed at 2.0.15 keep their 2.0.6 or 2.0.7 tags.

Grok Build 2.0.x unifies the Grok CLI with the Cursor CLI `agent-host` daemon. The public source mirror [`xai-org/grok-build`](https://github.com/xai-org/grok-build/tree/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8) has no release tags and its last observed sync commit `2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8` (2026-09-29) predates the 2.0.x unified channel. The shipping binary extracts its current 29-chapter user guide into `$GROK_HOME/docs/user-guide/` on launch.

Evidence in this page comes from six tiers. Where the extracted user guide and the unified runtime disagree, this page follows the wire and records the disagreement in [Documentation drift and upstream scope](#documentation-drift-and-upstream-scope).

| Tier | Evidence | How this page marks it |
| --- | --- | --- |
| Installed 2.0.6 binary | `grok --version`, `grok version --json`, `grok help`, subcommand `--help`, `grok inspect --json`, binary string inspection, and isolated `GROK_HOME` flag/subcommand probes on 2026-12-01 (plus targeted 2.0.7 probes on 2026-12-02) | "2.0.6 help", "2.0.6 probe", "2.0.7 probe" |
| Extracted 2.0.6 user guide | The 29 Markdown chapters extracted by 2.0.6 into `$GROK_HOME/docs/user-guide/` (dated 2026-12-01) | cited by chapter filename, such as `10-hooks.md` |
| Live 2.0.6 unified captures | Read-only inspection of `~/.grok/agent-host/` session directories, `session.sqlite`, transcripts, `active_sessions.json`, `trusted_folders.toml`, and `auth.json` keys, plus live 2.0.6 unified daemon hook, status-line, `grok whoami`, and `grok usage` captures | "2.0.6 capture" |
| Extracted 2.0.15 user guide | The 29 Markdown chapters extracted by 2.0.15 into `$GROK_HOME/docs/user-guide/` (dated 2026-12-12) | "2.0.15 `<chapter>.md`" |
| Live 2.0.15 unified captures | Isolated `GROK_HOME` interactive TUI, headless `-p`, hook, status-line, `agent-host` storage, `grok whoami --format json`, and `grok usage --json` captures on 2026-12-12 | "2.0.15 capture" |
| Public 2.0.15 Linux x64 binary | Static disassembly and string inspection of [`agent-host-2.0.15-linux-x86_64`](https://x.ai/cli/unified/agent-host-2.0.15-linux-x86_64) (`sha256: 20ffe0ce67642d8e24092ec0e63d7ae0c3108c8aaf804f929066a63f583cf7cf`) and its embedded daemon bundle (`sha256: e0960cee38d3c53a2ebbc3385337edc82e003798e613aedbeab93ba24f812461`) | "2.0.15 binary" |

### Upstream chapters and sources

| Surface | Extracted user-guide chapter or upstream source |
| --- | --- |
| Install, launch, overview | `01-getting-started.md`, [installer script](https://x.ai/cli/install.sh) |
| Authentication, credentials, login flows | `02-authentication.md`, 2.0.6 `grok whoami --help`, 2.0.15 `grok whoami` and `grok usage` captures |
| TUI keyboard shortcuts and slash commands | `03-keyboard-shortcuts.md`, `04-slash-commands.md`, 2.0.15 `04-slash-commands.md` |
| Configuration layers, `[compat.*]`, `[ui]` | `05-configuration.md`, `26-config-reference.md`, 2.0.15 `26-config-reference.md` |
| MCP servers, OAuth, `headers_helper` | `07-mcp-servers.md`, 2.0.6 `grok mcp --help` |
| Skills, commands, `--plugin-dir`, project rules | `08-skills.md`, `09-plugins.md`, `12-project-rules.md` |
| Lifecycle hooks, matchers, decisions, HTTP | `10-hooks.md`, 2.0.15 `10-hooks.md`, 2.0.6 and 2.0.15 live daemon hook captures |
| Headless flags, output formats, spend | `14-headless-mode.md`, 2.0.15 `14-headless-mode.md`, 2.0.6 `grok help` |
| Agent Client Protocol (ACP) | `15-agent-mode.md`, 2.0.6 `grok agent --help` |
| Subagents, plan mode, background tasks | 2.0.15 `16-subagents.md`, 2.0.15 `19-plan-mode.md`, 2.0.15 `20-background-tasks.md`, 2.0.15 captures |
| Sessions, worktrees, `grok usage` | `17-sessions.md`, 2.0.15 `17-sessions.md`, 2.0.6 and 2.0.15 `agent-host` storage captures |
| Sandbox profiles and OS confinement | `18-sandbox.md` |
| Permissions, rules, folder trust | `22-permissions-and-safety.md`, 2.0.15 `22-permissions-and-safety.md`, `10-hooks.md` |
| External OpenTelemetry monitoring | 2.0.15 `24-monitoring-usage.md` |
| Status line config and JSON payload | `25-status-line.md`, 2.0.15 `25-status-line.md`, 2.0.6 and 2.0.15 live status-line captures |

## Surface map

The table maps lifecycle, session, context, and billing signals to their Grok Build 2.0.x unified carriers.

| Signal | Upstream 2.0.x unified surface |
| --- | --- |
| Session identity | `sessionId` (`session_id`) on every hook envelope and status-line payload, and `meta.json` under `$GROK_HOME/agent-host/sessions/<id>/` |
| Session start and end | `SessionStart` and `SessionEnd` hooks |
| Turn start | `UserPromptSubmit` hook |
| Turn end | `Stop` (`reason: "end_turn"`), `StopFailure`, or `StopCancelled` hook. Teardown emits a trailing `Stop` with `reason: "shutdown"` or `"channel_closed"` alongside `SessionEnd` |
| Tool activity | `PreToolUse`, `PostToolUse`, and `PostToolUseFailure` hooks (Grok snake_case wire tool names) |
| Awaiting the user | `Notification` hook (`permission_prompt`, `elicitation_dialog`) |
| Compaction | `PreCompact` and `PostCompact` hooks, plus `grok-session-tally` `compactions` counter |
| Subagents | `SubagentStart` from the parent session, `SubagentStop` (`SubagentEnd`) inside the child session |
| Model, effort, title | `$GROK_HOME/agent-host/sessions/<id>/` (`meta.json`, `grok-session-model`, `grok-session-effort`, `session.sqlite` `agentHost:turnModel`), and `[ui.status_line]` payload |
| Live context fill | `[ui.status_line]` stdin JSON (`context_window.context_tokens`, `context_window_size`, `used_percentage`, `remaining_percentage`) |
| Completed-turn usage and cost | `$GROK_HOME/agent-host/sessions/<id>/usage.json`, `grok usage <session-id> [turn]`, and `[ui.status_line]` `cost` and `context_window.session_usage` |
| Transcript | `$GROK_HOME/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl` (exported as `transcriptPath` on hooks, PascalCase tool names) |
| Active sessions | `$GROK_HOME/active_sessions.json` |
| Supervised run result | `grok -p --output-format streaming-json` (`end`/`error`), `streaming-messages-json` (`result`), or `stream-json` (`result/success`) |
| Account identity | `grok whoami --format json`, and `$GROK_HOME/auth.json` metadata (`cursor::session` or `https://auth.x.ai::...`) |
| Billing quota windows | `grok usage --json`, ACP `x.ai/billing`, or the TUI's `/usage` |
| Folder trust | `$GROK_HOME/trusted_folders.toml` |

## Executable, architecture, and launch modes

The official installer places symlinks in `$GROK_HOME/bin/` (default `~/.grok/bin/`). In 2.0.6, both `grok` and `agent` symlink to `agent-host`, which symlinks to `../downloads/agent-host-2.0.6-linux-x86_64` (2.0.6 probe). On startup, the binary extracts its bundled Node runtime (`node >= 22.13`), the JavaScript daemon bundle `xai-grok-agent-host.cjs`, the native hook service addon `grok-host-server.node`, and the 29-chapter user guide under `$GROK_HOME/runtime/<hash>/` and `$GROK_HOME/docs/user-guide/` (2.0.6 `grok agent-host run --help`).

Grok Build 2.0.x documentation distinguishes two runtime routes: the **daemon route** (the default on the 2.0.x unified channel, where the `grok` Rust TUI or headless frontend delegates turns and tool execution to the external Node `xai-grok-agent-host.cjs` daemon) and the **shell route** (the legacy Rust-in-process harness, called "shell route" or "native shell route" in the extracted user guide). Where the extracted guide describes shell-route-only behavior (such as `updates.jsonl` or `hashline_*` tools), this page marks it as shell-route behavior.

On the daemon route, a running session executes through a supervised Node `agent-host` process tree (2.0.6 capture):

```text
grok -> sh grok-agent-host-supervisor -> node xai-grok-agent-host.cjs -> [sh -c ->] <hook command>
```

A literal executable hook path runs directly as a child of `node` without `sh -c`, while a shell command string runs through `sh -c` (`10-hooks.md`, 2.0.6 capture). By default, every interactive TUI starts its own per-window daemon (`$GROK_HOME/agent-host/daemon-<pid>.sock`, logged as `mode: "own"`, `source: "default"`, `reason: "off"`), so hooks inherit that window's environment (including `TMUX_PANE` and `RIMZ_*`) and keep that window's `grok` TUI PID in their ancestor chain (2.0.6 capture). If the TUI is killed abruptly (`SIGKILL`), the surviving daemon still dispatches `SessionEnd` and `Stop` (`reason: "shutdown"`) with ancestors reparented to PID 1 before exiting (2.0.6 capture).

Shared-leader mode is opt-in through `--leader`, `--no-leader`, `--leader-socket <PATH>`, `features.shared_daemon` (env `GROK_SHARED_DAEMON`, which a remote rollout can also enable when unset), and `cli.use_leader` (2.0.6 `grok agent --help`, `26-config-reference.md`, 2.0.6 capture). When a second window joins a shared leader, it spawns no daemon of its own and its hooks run from the leader's `node`, carrying the leader starter's environment and pane variables (such as the starter's `TMUX_PANE`) and the leader's ancestor chain rather than the joining TUI PID (2.0.6 capture). With `GROK_SHARED_DAEMON=1`, Grok refuses to join a leader whose environment differs in unrecognized extra variables (`reason: "unsuitable_environment"`, `environment_kinds: ["other"]`) or a hand-started leader without environment provenance (`reason: "unsuitable_unknown"`), falling back to a per-window daemon; a differing `TMUX_PANE` alone does not prevent the join (2.0.6 capture). Daemon socket paths depend on how the daemon starts (2.0.6 `grok agent-host run --help`, `grok agent-host status --help`, 2.0.6 capture):

- Per-window TUI daemon (default): `$GROK_HOME/agent-host/daemon-<pid>.sock` (with `daemon-<pid>.sock.lock`).
- Foreground `grok agent-host run`: `$GROK_HOME/agent-host/daemon.sock` (or `$GROK_HOME/daemon/run/<profile>/daemon.sock` under `strict` and custom sandbox profiles, or `daemon-<digest>.sock` in a private `grok-<uid>` directory when the path exceeds Unix socket length limits). On Windows, the configured socket path holds a file naming the daemon's named pipe.
- Shared leader (`grok agent leader` or auto-spawned `agent-host-<ver> agent leader`): listens at `$GROK_HOME/agent-host/daemon.sock` and `$GROK_HOME/agent-host/daemon.sock.leader.sock` (even though help text names `~/.grok/leader.sock` as the default); `--leader-socket <PATH>` listens beside `<PATH>` at `<PATH>.daemon` (2.0.6 capture).

| Mode | Invocation | Surface |
| --- | --- | --- |
| Interactive TUI | `grok [flags] [PROMPT]` | Terminal UI backed by the unified daemon, plus file hooks and optional status line |
| Headless | `grok -p <prompt> --output-format <fmt>` | Single-turn stdout stream (`plain`, `json`, `streaming-json`, `streaming-messages-json`, `stream-json`), plus file hooks. Each headless run starts its own daemon (`14-headless-mode.md`) |
| ACP stdio | `grok agent [opts] stdio` | JSON-RPC 2.0 over stdin and stdout |
| ACP WebSocket server | `grok agent [opts] serve [--bind <addr>] [--secret <token>]` | JSON-RPC 2.0 over WebSocket (`--bind` defaults to `127.0.0.1:2419`, secret auto-generated or `GROK_AGENT_SECRET`) |
| ACP WebSocket relay | `grok agent [opts] headless --grok-ws-url <url>` | Headless agent connected through a WebSocket relay |
| Shared leader | `grok agent --leader`, `grok agent leader` | Shared backend over `$GROK_HOME/agent-host/daemon.sock` and `daemon.sock.leader.sock` (refused under any non-`off` sandbox profile) |
| Foreground daemon | `grok agent-host run`, `grok agent-host status` | Run or probe the `agent-host` daemon directly (alias `grok ah`) |

### Top-level CLI flags

The flags below are verified against 2.0.6 `grok help` and isolated flag probes.

| Flag | Effect |
| --- | --- |
| `-p`, `--single [<PROMPT>]` | Headless single-turn prompt. Reads stdin when no prompt words are given, or when `-` is passed as the prompt |
| `--prompt-file <PATH>`, `--prompt-json <JSON>` | Headless prompt from a file or JSON content blocks |
| `--output-format <FORMAT>` | `plain` (default, alias `text`), `json`, `streaming-json`, `streaming-messages-json`, or `stream-json` |
| `--include-partial-messages` | Emit incremental text and thinking deltas in `streaming-messages-json` and `stream-json` (alias `--stream-partial-output`) |
| `--json-schema <SCHEMA>` | Constrain structured output to a JSON Schema. Implies `--output-format json` |
| `-m`, `--model <MODEL>` | Model ID |
| `--reasoning-effort <EFFORT>` | Reasoning effort (alias `--effort`). Levels are `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` (each model accepts only the levels its menu advertises; models without effort levels ignore the flag, 2.0.15 `14-headless-mode.md`, 2.0.6 capture). At 2.0.15, `grok-4.7` supports reasoning effort levels: fresh launches default to `high`, and `/model grok-4.7` preserves the active effort such as `low` (2.0.15 capture; at 2.0.6, `grok-4.7` had no effort levels) |
| `--permission-mode <MODE>` | `default`, `acceptEdits`, `auto`, `dontAsk`, `bypassPermissions`, or `plan`. On the daemon route, `acceptEdits` is scoped to `grok --permission-mode acceptEdits agent stdio` / `acp` (2.0.15 `22-permissions-and-safety.md`); interactive TUI launches with `--permission-mode acceptEdits` fall back to `permissionMode: "default"` and prompt on file edits (2.0.15 capture, one preserved run) |
| `--always-approve` | Auto-approve tool calls, equivalent to `--permission-mode bypassPermissions`. Hidden aliases `--yolo` and `--dangerously-skip-permissions` are accepted by the parser (2.0.6 probe) |
| `--allow <RULE>`, `--deny <RULE>` | Repeatable permission rules. Compat aliases: `--allowedTools` and `--allowed-tools` for `--allow`, `--disallowedTools` for `--deny` |
| `--tools <CSV>`, `--disallowed-tools <CSV>` | Built-in tool allowlist and removal list. `--disallowed-tools` removes offered tools and differs from `--disallowedTools` (which adds a deny rule). In 2.0.7 probes, `--tools` accepts Claude aliases (`Bash`, `Edit`, `Agent`, `AskUserQuestion`, `LS`, `MultiEdit`, `NotebookEdit`) alongside Grok native names, and one unrecognized `--tools` name prints a warning and drops the entire allowlist; `--disallowed-tools` accepts Grok native names only and silently ignores Claude aliases. On the daemon route, a `--tools` entry naming a subagent type such as `Agent(explore)` stops with an error (`14-headless-mode.md`) |
| `--no-plan` | Disable plan mode. Combining `--no-plan` with `--permission-mode plan` exits with `--permission-mode plan cannot be combined with --no-plan` (2.0.6 probe) |
| `--no-subagents`, `--disable-web-search` | Disable subagent spawning, or disable web search and web fetch tools |
| `--system-prompt <PROMPT_OR_PATH>` | Override the system prompt with a readable UTF-8 file (at most 512 KiB, non-blank) or the literal value |
| `--system-prompt-file <PATH>` | Override the system prompt with the text of a file (at most 512 KiB) |
| `--system-prompt-override <PROMPT>` | Override the system prompt with literal text (never read as a file) |
| `--rules <RULES>` | Append extra rules to the system prompt (alias `--append-system-prompt`) |
| `--cwd <CWD>` | Working directory |
| `--add-dir <DIR>` | Repeatable extra directory in `grok help`, rejected on the unified daemon route with `Invalid params: "additionalDirectories is not supported: a session works only in its cwd"` (2.0.6 capture) |
| `--sandbox <PROFILE>` | Sandbox profile or `enabled` / `disabled` (env `GROK_SANDBOX`) |
| `--max-turns <N>` | Maximum agent turns (headless-only; in 2.0.7 TUI probes, ignored silently with no screen, stderr, or log warning despite the user guide stating it warns) |
| `-r`, `--resume [<ID_OR_TITLE>]`, `-c`, `--continue` | Resume by ID or title (or latest in TUI), or continue the latest session for the cwd |
| `--fork-session`, `-s`, `--session-id <UUID>` | Fork into a new session ID on resume, or set the UUID of a new or forked session |
| `-w`, `--worktree [<NAME>]`, `--worktree-ref <REF>` | Run in a new git worktree (alias `--ref`), optionally based on `<REF>` |
| `--restore-code` | Restore a remote session's repository snapshot on resume (requires `--worktree`) |
| `--agent <NAME>`, `--agents <JSON>` | Select an agent name or definition path, or supply headless inline subagent JSON |
| `--trust` | Grant folder trust for the project (hidden flag accepted by the parser, 2.0.6 probe) |
| `--plugin-dir <DIR>` | Repeatable plugin directory (hidden on top-level, listed on `grok agent`). On the 2.0.6 daemon route (`grok_session_plugin_dir_hooks.v1`), binds only the plugin's hooks at `session/new` for local sessions. Ignored on `session/load` and ignored under a shared leader without `--no-leader` (`09-plugins.md`, 2.0.6 probe) |
| `--fullscreen`, `--minimal`, `--no-alt-screen` | Session-scoped TUI rendering mode overrides |
| `--memory-flush`, `--no-memory` | Wait for cross-session memory capture before headless exit, or disable memory for this process |
| `--verbatim` | Send the prompt text literally without slash-command or skill parsing |
| `--oauth` | Force browser loopback login on the welcome screen |
| `--debug`, `--debug-file <FILE>` | Enable debug logging, or write debug logs to `<FILE>` |
| `--leader-socket <PATH>` | Override the default `$GROK_HOME/leader.sock` socket path |

### Subcommands

Top-level subcommands in 2.0.6 `grok help` are:

- Session and usage: `sessions` (`list [-n <N>] [--all]`, `search [-n <N>] <QUERY>`, `delete <ID>`), `usage [SESSION_ID] [TURN] [--json]`, `export <SESSION_ID> [OUTPUT] [-c|--clipboard]`, `worktree`, `persist` (`list`, `attach`, `stop`), `memory`, `trace`.
- Auth and account: `login [--oauth] [--device-auth|--device-code]`, `logout`, `whoami [--format text|json]`, `team`.
- Configuration and extensions: `inspect [--json]`, `models`, `mcp` (`list [--json]`, `add`, `remove`, `enable`, `disable`, `list-tools`, `login`, `doctor [--json]`), `plugin` (`list`, `install`, `uninstall`, `update`, `enable`, `disable`, `details`, `validate`, `tag`, `marketplace`), `setup`, `automations`, `bedrock`.
- Runtime and diagnostics: `agent` (`stdio`, `serve`, `headless`, `leader`), `agent-host` (`run`, `status`, alias `ah`), `leader` (`list`, `info`, `kill`, `worker`), `update [--check] [--json] [--force-reinstall] [--version <V>] [--alpha|--stable]`, `version [--json]` (alias `v`), `doctor`, `du` (alias `disk-usage`), `completions`, `dashboard`, `cloud`, `env`, `clone`, `worker`, `wrap`.

## Unified session storage

Grok mints UUIDv7 session IDs. `-s`/`--session-id <UUID>` names a new session and fails if the value is not a UUID or already exists. With `-r`/`--resume` or `-c`/`--continue`, `-s` is valid only alongside `--fork-session` to name the forked session (`17-sessions.md`, 2.0.6 `grok help`).

| Operation | TUI | Headless | Identity effect |
| --- | --- | --- | --- |
| New | launch, or `/new` (`/clear`) | default `grok -p`, or `-s <uuid>` | New ID |
| Resume | `/resume [id-or-title]` | `-r <id-or-title>` (bare `-r` errors in headless, works in TUI) | Same ID |
| Continue latest | `/resume` picker | `-c` / `--continue` | Same ID, most recent session for cwd |
| Fork | `/fork [--worktree\|--no-worktree] [directive]` | `-r <id> --fork-session`, `-c --fork-session` | New ID |
| Rewind | `/rewind` (`/undo`), or double-`Esc` on empty prompt | none | Same ID, truncates conversation history while leaving files on disk as-is |
| Compact | `/compact`, or automatic at context threshold (default 85%) | automatic | Same ID (compaction never rotates to a successor session ID, `17-sessions.md`, 2.0.15 capture) |

`--resume` treats UUID-shaped values as session IDs and matches non-UUID values against session titles for the current directory, ignoring case and separator differences. Among duplicate titles, a single manually renamed session wins, and otherwise resume fails as ambiguous (in the interactive daemon TUI, no-match or ambiguity opens a filtered picker). On the daemon route, a session ID also resolves sessions in the repository's main checkout or any `grok -w` worktree, including sessions saved by earlier Grok or Cursor CLI builds (`17-sessions.md`). Under `strict` and custom sandbox profiles, the daemon isolates its socket and blob/session store under `$GROK_HOME/daemon/run/<profile>/`, while other built-in profiles share `$GROK_HOME/agent-host/` (`17-sessions.md`, 2.0.6 `grok agent-host run --help`).

### Directory layout under `$GROK_HOME/agent-host/`

On the unified 2.0.x channel, the `agent-host` daemon stores session metadata, usage, SQLite state, and transcripts under `${GROK_HOME:-~/.grok}/agent-host/` (2.0.6 capture):

```text
${GROK_HOME:-~/.grok}/
  active_sessions.json
  agent-host/
    daemon.sock
    daemon.sock.leader.sock
    daemon-<pid>.sock
    data.sqlite
    grok-task-depths/
      <child-session-id>
    sessions/
      <session-id>/
        meta.json
        usage.json
        session.sqlite
        grok-fork
        grok-fork-created-at
        grok-headless
        grok-manual-title
        grok-session-model
        grok-session-effort
        grok-session-tally
        grok-session-turns
        grok-side-question
        grok-side-question-lift
        grok-started-run
        grok-last-active-at
        grok-last-turn-summary
        grok-sandbox-profile
        grok-system-prompt
        grok-title-refresh
        grok-trust-headless
        grok-unopened-fork
        memory-notice
        grok-task-ends/
          <toolUseId>.json
    projects/
      <workspace-slug>/
        agent-transcripts/
          <session-id>/
            <session-id>.jsonl
            subagents/
              <child-session-id>/
                <child-session-id>.jsonl
              <child-session-id>.jsonl
```

`data.sqlite` is the daemon-wide SQLite store (tables `ItemTable` and `cursorDiskKV`). The `<workspace-slug>` directory under `projects/` encodes the workspace path with leading `/` removed and path separators replaced by `-` (for example, `home-user-workspace-project`).

### `meta.json`

`$GROK_HOME/agent-host/sessions/<session-id>/meta.json` stores per-session metadata (2.0.6 schema, synthetic IDs and paths):

```json
{
  "schemaVersion": 1,
  "sessionId": "019d0000-0000-7000-8000-000000000001",
  "origin": "host-native",
  "createdAtMs": 1796137800000,
  "updatedAtMs": 1796137887269,
  "title": "Simple ping connectivity check",
  "isArchived": false,
  "workspacePaths": ["/workspace/project"],
  "latestRootBlobIdHex": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
}
```

| Field | Meaning |
| --- | --- |
| `schemaVersion` | Integer schema revision (observed `1`) |
| `sessionId` | Session UUID |
| `origin` | Session origin string (observed `"host-native"`, and `"migrated-from-renderer-cas"` on forked sessions and `/btw` ephemeral side sessions, 2.0.6 capture, 2.0.15 capture) |
| `createdAtMs`, `updatedAtMs` | Creation and last-update timestamps in Unix milliseconds (`updatedAtMs` rewrites on every turn, 2.0.6 capture) |
| `title` | Current session title (absent on subagent child sessions, 2.0.6 capture) |
| `isArchived` | Boolean archive flag |
| `workspacePaths` | Array of workspace directory paths associated with the session |
| `latestRootBlobIdHex` | 64-character hex blob ID pointing to the latest state root in `session.sqlite` |

### `usage.json` and `grok usage <session-id>`

`$GROK_HOME/agent-host/sessions/<session-id>/usage.json` (locked via `usage.json.lock`) stores persisted session and per-turn token totals (2.0.6 schema, synthetic IDs with observed token proportions). `grok usage <session-id> [turn]` always prints JSON without a flag and rejects `--json` (`error: the argument '--json' cannot be used with '[SESSION_ID]'`, 2.0.6 probe).

```json
{
  "sessionId": "019d0000-0000-7000-8000-000000000001",
  "updatedAt": "2026-12-01T15:11:27.269654735Z",
  "session": {
    "inputTokens": 20345,
    "outputTokens": 30,
    "cachedReadTokens": 2560,
    "cacheCreationTokens": 0,
    "reasoningTokens": 0,
    "totalTokens": 20375,
    "modelCalls": 1,
    "turnCount": 1,
    "primaryModelId": "grok-4.7",
    "modelUsage": {
      "grok-4.7": {
        "inputTokens": 20345,
        "outputTokens": 30,
        "cachedReadTokens": 2560,
        "cacheCreationTokens": 0,
        "reasoningTokens": 0,
        "totalTokens": 20375,
        "modelCalls": 1
      }
    }
  },
  "turns": [
    {
      "turnNumber": 1,
      "endedAt": "2026-12-01T15:11:27.269654735Z",
      "turnId": "019d0000-0000-7000-8000-000000000002",
      "inputTokens": 20345,
      "outputTokens": 30,
      "cachedReadTokens": 2560,
      "cacheCreationTokens": 0,
      "reasoningTokens": 0,
      "totalTokens": 20375,
      "modelCalls": 1,
      "turnCount": 1,
      "primaryModelId": "grok-4.7",
      "modelUsage": {
        "grok-4.7": {
          "inputTokens": 20345,
          "outputTokens": 30,
          "cachedReadTokens": 2560,
          "cacheCreationTokens": 0,
          "reasoningTokens": 0,
          "totalTokens": 20375,
          "modelCalls": 1
        }
      }
    }
  ]
}
```

Token accounting and lifecycle semantics in `usage.json` differ from headless JSON and status-line output:

- `usage.json` is rewritten whole at the end of each turn: `turns[]` grows in turn order, prior rows stay as written, `turnId` matches that turn's hook `promptId` on completed turns (or takes `unfinished:<promptId>` for an interrupted turn resumed later, `usage:<promptId>` for a cancelled turn's token row, and `usage:<child-id>:...` for subagent work), and `session.*` equals the sum of all turn rows (2.0.6 capture, 2.0.15 capture).
- In `usage.json`, `inputTokens` **includes** `cachedReadTokens` and `cacheCreationTokens`, so `totalTokens = inputTokens + outputTokens` (verified in 2.0.6 `usage.json`: `20345 + 30 = 20375` with `cachedReadTokens = 2560`).
- In `grok -p --output-format json`, `streaming-json` `end`, and `[ui.status_line]` `context_window.session_usage`, `input_tokens` is **uncached input only**, and total input is `input_tokens + cache_read_input_tokens + cache_creation_input_tokens` (`14-headless-mode.md`, `25-status-line.md`).
- `outputTokens` includes `reasoningTokens`. At 2.0.15, `grok-4.7` turns record non-zero `reasoningTokens` (2.0.15 capture).
- When cost is reported, `costUsdTicks` uses 10,000,000,000 ticks per USD (`1e10`, `17-sessions.md`), and optional `costIsPartial` and `usageIsIncomplete` mark incomplete rows (2.0.6 `grok usage <session-id>` probe). Cursor-managed `grok-4.6` and `grok-4.7` turns omit `costUsdTicks`, `costIsPartial`, and `usageIsIncomplete` entirely (2.0.6 capture, 2.0.15 capture). Absence of cost means unreported, never free.
- `usage.json` records no per-turn or per-call generation duration (`generation_ms`) and no prompt-cache TTL (2.0.6 capture, 2.0.15 capture).
- Subagent child sessions keep only `meta.json` and `session.sqlite` under `$GROK_HOME/agent-host/sessions/<child-id>/` with no `usage.json`, start with their own independent context without replaying parent turns, and are marked by `$GROK_HOME/agent-host/grok-task-depths/<child-id>` holding the decimal depth (such as `1`) until the session is deleted. The child's tokens land inside the parent's `usage.json` as an extra turn row with a synthetic `turnId` (`usage:<child-id>:...`) and a repeated `turnNumber`, included in the parent's `session.*` totals (2.0.6 capture, 2.0.15 capture).
- Headless `grok -p` runs write `agent-host/sessions/<id>/` (`meta.json`, `usage.json`, sidecars, and `session.sqlite`) and leave `agent-transcripts/` empty, whereas interactive TUI sessions write transcripts under `agent-transcripts/` (2.0.15 capture).
- Forking (`-r <id> --fork-session`) copies the ancestor's entire `usage.json` (every prior turn row, including rewound turns, with identical `turnId` and `endedAt`, and cumulative `session.*` totals) into the forked session directory and writes `$GROK_HOME/agent-host/sessions/<fork-id>/grok-fork` containing the plain-text parent session UUID (`meta.json` carries no parent field, 2.0.6 capture).
- `/compact` appends an all-zero row to `usage.json` (`inputTokens`, `outputTokens`, `totalTokens`, and `modelCalls` all `0`, incrementing `session.turnCount`, with `turnId` matching the `PreCompact`/`PostCompact` `promptId`) without counting compaction tokens, and `grok-session-tally`'s `compactions` counter updates on the following turn (2.0.6 capture).
- `/rewind` leaves `usage.json` untouched (retaining the rewound turn's spent tokens) and fires no hook (2.0.6 capture).
- `grok usage <session-id>` prints `Error: Session '<id>' not found.` when the ID is missing (2.0.6 probe). Passing `[turn]` returns the same envelope containing only that turn row.

### Sidecar files and `session.sqlite`

Each `$GROK_HOME/agent-host/sessions/<session-id>/` directory also carries plain-text and JSON sidecars plus a SQLite database (2.0.6 capture, 2.0.15 capture):

| File | Format and content |
| --- | --- |
| `grok-fork` | Plain text holding the parent session UUID with no trailing newline (mode `0600`), written when a session is forked (`meta.json` carries no parent field, 2.0.6 capture, 2.0.15 capture) |
| `grok-fork-created-at` | Plain text RFC 3339 nanosecond timestamp written in forked sessions (2.0.15 capture) |
| `grok-headless`, `grok-trust-headless` | 0-byte sentinel files present in headless `grok -p` sessions (2.0.15 capture) |
| `grok-manual-title` | Plain text custom session title with no trailing newline live, written by `/rename <title>` and copied on `/fork` (2.0.15 capture) |
| `grok-session-model` | Plain text holding the active model ID (for example `grok-4.6` or `grok-4.7`), rewritten live on `/model` switch and on error-modal model switch (2.0.15 capture; written once at session open at 2.0.6) |
| `grok-session-effort` | Two-line plain text rewritten each turn: line 1 is the model ID, line 2 is the active effort level (empty on models without effort levels; at 2.0.15, `grok-4.7` writes `grok-4.7\nhigh` or `grok-4.7\nlow`, 2.0.15 capture; at 2.0.6, `grok-4.7\n` had an empty line 2). With `--reasoning-effort low`, `grok-session-effort` can transiently hold `high` at `SessionStart` before settling to `low` by the first statusline push (2.0.15 capture) |
| `grok-session-tally` | JSON `{"toolCalls": N, "compactions": M}` (`compactions` updates on the turn following `/compact`, 2.0.6 capture) |
| `grok-session-turns` | JSON `{"turns": N}` written once two or more turns run in a session (2.0.15 capture) |
| `grok-side-question`, `grok-side-question-lift`, `grok-unopened-fork` | Three 0-byte sentinel files written beside `grok-fork` in an ephemeral `/btw` forked side session (2.0.15 capture) |
| `grok-started-run` | Plain text active turn `promptId`, present while a turn runs and removed at turn end (2.0.15 capture) |
| `grok-last-active-at` | Plain text RFC 3339 timestamp with nanosecond precision (locked via `grok-last-active-at.lock`) |
| `grok-last-turn-summary` | Plain text short summary of the latest turn |
| `grok-sandbox-profile` | Plain text effective sandbox profile (for example `off`) |
| `grok-system-prompt` | Persisted system prompt text |
| `grok-title-refresh` | JSON integer counter for title refresh state |
| `memory-notice` | Plain text (observed `delivered=0:0`), written after turn activity and absent before the first prompt (2.0.15 capture) |
| `grok-task-ends/<toolUseId>.json` | Per-subagent summary JSON `{"tool_calls": N, "turns": M, "duration_ms": D}` in the parent session directory; `<toolUseId>` can contain a literal newline (2.0.6 capture) |
| `session.sqlite` | SQLite database (WAL mode) with tables `ItemTable` and `cursorDiskKV` |

Observed `ItemTable` keys in `session.sqlite` are `agentHost:sessionManifest`, `agentHost:owningClientInstanceId`, `agentHost:listingProjection`, `agentHost:turnModel`, and at 2.0.15 `agentHost:fileCheckpointsFromFirstTurn` (`{"v":1}`) (2.0.6 capture, 2.0.15 capture). While the daemon is live, `session.sqlite` holds uncheckpointed tables in `session.sqlite-wal`: opening `file:<path>?mode=ro` reads `ItemTable` and `cursorDiskKV` cleanly with no lock error, whereas `immutable=1` skips the WAL and fails with `no such table: ItemTable` (2.0.6 capture). `agentHost:turnModel` stores the daemon's per-model turn-model parameter list (2.0.6 capture, 2.0.15 capture):

- `grok-4.7`: `{"modelId":"grok-4.7","parameters":[{"id":"context","value":"256k"},{"id":"reasoning_effort","value":"high"},{"id":"fast","value":"false"}]}` (2.0.6 capture, 2.0.15 capture).
- `grok-4.6`: `{"modelId":"grok-4.6","parameters":[{"id":"effort","value":"low"},{"id":"fast","value":"false"}]}` (uses `"effort"` rather than `"reasoning_effort"`, and omits `"context"`, 2.0.15 capture).
- `claude-haiku-5-5`: `{"modelId":"claude-haiku-5-5","parameters":[{"id":"thinking","value":"true"},{"id":"context","value":"300k"},{"id":"reasoning_effort","value":"high"}]}` (`"thinking"` was observed on this one model, paired with a named `"reasoning_effort"`; no model with `"thinking"` enabled and no named effort level was captured, 2.0.15 capture).
- Subagent child sessions can carry a combined model and effort string in `modelId` with no `parameters` array (such as `{"modelId":"cursor-grok-4.6-low"}` at 2.0.15 or `"grok-4.7-medium"` at 2.0.6, while `usage.json` keys `modelUsage` by the base model ID, 2.0.6 capture, 2.0.15 capture).

`cursorDiskKV` stores content-addressed session state blobs referenced from `meta.json`'s `latestRootBlobIdHex`. No file in the session directory outside `session.sqlite` holds the context window, context windows vary by model and `/context-window` choice with no single provider-wide fallback window, and no file on disk holds live context occupancy (2.0.6 capture, 2.0.15 capture, 2.0.15 `04-slash-commands.md`).

### Transcripts (`agent-transcripts`)

Root session transcripts live at `$GROK_HOME/agent-host/projects/<workspace-slug>/agent-transcripts/<session-id>/<session-id>.jsonl` (2.0.6 capture). Hooks export this exact path in `transcriptPath` (`transcript_path`) once created. Subagent children write two transcript files under the parent's transcript directory (2.0.6 capture):

- `$GROK_HOME/agent-host/projects/<workspace-slug>/agent-transcripts/<parent-id>/subagents/<child-id>/<child-id>.jsonl`: same `{role, message:{content}}` line shape with `tool_use.id`, exported as `transcriptPath` on child hooks.
- `$GROK_HOME/agent-host/projects/<workspace-slug>/agent-transcripts/<parent-id>/subagents/<child-id>.jsonl`: omits `id` on `tool_use` blocks and ends with a `turn_ended` row (`{"type":"turn_ended","status":"success"}`, `{"type":"turn_ended","status":"error","error":"..."}`, or `{"type":"turn_ended","status":"aborted"}`, 2.0.6 capture, 2.0.15 capture).

Transcripts are not strictly append-only across `/rewind`: immediately after `/rewind` the file stays at its pre-rewind length, on the following turn's `UserPromptSubmit` Grok truncates it to the rewind point, and on `Stop` writes the replacement turn (2.0.6 capture, 2.0.15 capture). Across `/compact` at 2.0.15, the transcript keeps its pre-compaction lines at `PostCompact` and before exit (`SessionEnd` / `Stop` `shutdown`) appends two `user` rows (an `<available_subagent_types>` compaction summary row and a replayed `<user_query>` row) with no `compact_boundary` or post-compaction token count (2.0.15 capture; at 2.0.6 no record was observed appended). Forking copies the ancestor's post-rewind transcript before appending the fork's new turns (2.0.6 capture, 2.0.15 capture). Subagent transcripts start fresh at line 1 with the child's own `<user_query>` and replay zero parent turns (2.0.15 capture).

Each line in a root transcript (and in the nested `<child-id>/<child-id>.jsonl` child transcript) is a JSON object with `role` (`"user"` or `"assistant"`) and `message.content` containing an array of `text` and `tool_use` content blocks; observed daemon-route root transcripts contain no `tool_result`, thinking/reasoning blocks, request-start records, error records (a zero-turn root `StopFailure` leaves the root transcript at 0 bytes, whereas the flat `<child-id>.jsonl` subagent transcript appends a `turn_ended` row with `"status": "error"` or `"status": "aborted"`), generation durations, or per-record timestamps outside the user text's `<timestamp>` tag (2.0.6 capture, 2.0.15 capture, synthetic prompt text). While waiting on an unanswered `ask_user_question` prompt, the assistant `tool_use` row is not flushed to disk before settlement (2.0.15 capture):

```json
{"role":"user","message":{"content":[{"type":"text","text":"<timestamp>Tuesday, Dec 1, 2026, 9:10 AM (UTC-6)</timestamp>\n<user_query>\nCheck the failing test\n</user_query>"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"Reading the test file."},{"type":"tool_use","id":"call_1","name":"Read","input":{"path":"src/lib.rs"}}]}}
```

2.0.6 formats `<timestamp>` with `Intl.DateTimeFormat` local time and UTC offset (falling back to ISO-8601 only on formatter error). Transcript `tool_use` blocks use PascalCase tool names (`Read`, `StrReplace`, `Write`, `Shell`, `Grep`, `Glob`, `GetDynamicTools`, `CallDynamicTool`; observed subagent spawns record as `GetDynamicTools` followed by `CallDynamicTool` rather than `Task`, 2.0.6 capture), whereas daemon-route hook payloads carry Grok snake_case wire tool names (`read_file`, `search_replace`, `write`, `run_terminal_command`, `grep`, `list_dir`, `spawn_subagent`) plus unmapped PascalCase names such as `GetDynamicTools` (2.0.6 capture). Observed `tool_use.id` and hook `toolUseId` (`tool_use_id`) values contain a literal newline (for example `call-<id>-0\nfc_<id>_0`, 2.0.6 capture).

### Active sessions registry

`$GROK_HOME/active_sessions.json` (locked via `active_sessions.lock`) holds a JSON array of currently open interactive TUI session rows (2.0.6 capture):

| Field | Type | Meaning |
| --- | --- | --- |
| `session_id` | string | Session UUID |
| `pid` | integer | Process ID of the owning `grok` TUI process (even when joined to a shared leader) |
| `pid_start` | integer | OS process start time (`/proc/<pid>/stat` field 22 on Linux, 2.0.6 capture) |
| `cwd` | string | Session working directory |
| `opened_at` | string | RFC 3339 timestamp with nanosecond precision |

A row is written when the TUI opens (before the first prompt) and removed on `/exit`. After `SIGKILL`, the row remains stale until the next TUI launch prunes it. Headless `grok -p` runs and subagent children never get a row (2.0.6 capture). If a new session finds malformed JSON in `active_sessions.json`, Grok backs up the original as `active_sessions.json.corrupt`, salvages valid rows, and disables age-based worktree GC while the corrupt backup exists (`17-sessions.md`).

## Hooks

A native hook is a command or HTTP endpoint that Grok runs at a lifecycle event with one JSON object on stdin (`10-hooks.md`). Five events can gate or alter execution: `PreToolUse`, `UserPromptSubmit`, `Stop`, `SubagentStop`, and `PostToolUse` (plus `PostToolUseFailure` on the shell route for error replacement and stopping the turn). Every other event is passive, though most passive events still read a top-level `systemMessage` (except `StopFailure`, `PreCompact`, `PostCompact`, and `SessionEnd`).

### Discovery, compatibility, and folder trust

Grok merges enabled hook sources in discovery order (`10-hooks.md`):

| Order | Source | Trust and scope |
| --- | --- | --- |
| 1 | TOML policy and config layers: `/etc/grok/requirements.toml`, signed `$GROK_HOME/requirements.toml`, `/etc/grok/managed_config.toml`, `$GROK_HOME/managed_config.toml`, `$GROK_HOME/config.toml` | Organization `managed_config.toml` and `requirements.toml` hooks run pre-trust. User `config.toml` and unsigned requirements wait for folder trust in interactive sessions |
| 2 | `$GROK_HOME/hooks/*.json`, plus absolute paths listed in `$GROK_HOME/hooks-paths` | Waits for folder trust in interactive sessions. Runs in headless |
| 3 | `~/.claude/settings.json` and `~/.claude/settings.local.json` (Claude compat) | On by default. Disable via `[compat.claude] hooks = false` or `GROK_CLAUDE_HOOKS_ENABLED=false`. Waits for folder trust in interactive sessions |
| 4 | `~/.cursor/hooks.json` (Cursor compat) | On by default. Disable via `[compat.cursor] hooks = false` or `GROK_CURSOR_HOOKS_ENABLED=false`. Waits for folder trust in interactive sessions |
| 5 | Project layers from repo root down to launch cwd: `<dir>/.grok/hooks/*.json`, `<dir>/.claude/settings.json`, `<dir>/.claude/settings.local.json`, `<dir>/.cursor/hooks.json` | Requires folder trust in both interactive and headless sessions |
| 6 | Installed plugin hooks and agent-definition inline hooks | Does not deduplicate with other layers. Waits for folder trust in interactive sessions, and project plugins/agents require folder trust in headless |

In interactive sessions, an untrusted folder holds back all user-scoped hooks alongside project hooks. Only organization `managed_config.toml` and `requirements.toml` hooks run before the folder is trusted (`10-hooks.md`). In headless mode (`grok -p`), user-scoped hooks run without a trust grant while project hooks and project-agent hooks still require folder trust. Home, filesystem root, and shared temp directories load no project hooks.

Deduplication collapses identical `(resolved command + args + env)` or `(URL + env)` handlers across matching groups in config order. When copies differ in `timeout`, the first copy wins unless a later copy has higher authority. When copies differ in `failClosed`, the run fails closed if any copy sets it.

Enforced hooks (`[policy]`, which user settings cannot disable) come only from `/etc/grok/requirements.toml`, `/etc/grok/managed_config.toml`, or a validly signed `$GROK_HOME/requirements.toml` cache. `$GROK_HOME/managed_config.toml` runs pre-trust but is distributable rather than enforced (`10-hooks.md`). Setting `allow_managed_hooks_only = true` (alias `allowManagedHooksOnly`) in a policy layer restricts dispatch to enforced hooks plus ACP client-registered hooks, skipping all other hook sources until restart. Grok has no separate per-hook hash or hook-trust consent store apart from unified folder trust (`trusted_folders.toml`) and managed policy (`10-hooks.md`).

### Configuration shape

A JSON hook file contains a top-level `hooks` object mapping PascalCase event names to matcher groups (`10-hooks.md`):

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          { "type": "command", "command": "bin/safety-check.sh", "timeout": 10, "env": { "POLICY": "strict" } }
        ]
      }
    ]
  }
}
```

TOML config layers use `[[hooks.<Event>]]` tables with an inner `hooks = [...]` array (or nested `[[hooks.<Event>.hooks]]`).

| Handler field | Meaning |
| --- | --- |
| `type` | `"command"` or `"http"`. Cursor `type: "prompt"` is reported not runnable |
| `command` | Executable path (relative to the hook file, except relative paths with `/` in Claude settings resolve against workspace root) or inline shell command |
| `args` | Optional string array. When present (including `[]`), runs `command` directly with no shell |
| `url` | Endpoint URL for `http` handlers |
| `timeout` | Seconds (non-negative float allowed, `0` keeps the event default) |
| `failClosed` (alias `fail_closed`) | Boolean. On `PreToolUse` and `UserPromptSubmit`, stops the chain and blocks when the hook fails or times out |
| `onFailure` | `"block"` applies the same fail-closed behavior on `PreToolUse` and `UserPromptSubmit` |
| `env` | Extra environment variables for the handler (cannot override reserved runner variables) |

Cursor direct hook entries (without matcher groups) are disabled by default behind `[features] cursor_hook_entries`. When enabled, they run only for `preToolUse` on the shell tool from `~/.cursor/hooks.json` or project-root `.cursor/hooks.json` and use Cursor's flat reply shape (`permission`, `updated_input`, `user_message`, `agent_message`, `additional_context`). Matcher groups inside Cursor hook files still load when direct entries are disabled (`10-hooks.md`).

### Matchers and tool names

A matcher tests one event-specific field. An omitted, empty, or `*` matcher matches every occurrence. A plain list of names separated by `|` or `,` compares exact names (and aliases). Any other pattern runs as a regular expression. `StopFailure` splits plain lists on `|` only. `Stop` and `UserPromptSubmit` ignore matchers with a warning (`10-hooks.md`).

| Event | Matcher target |
| --- | --- |
| `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionDenied` | Tool name |
| `Notification` | `notificationType` |
| `SubagentStart`, `SubagentStop` | Subagent type |
| `SessionStart` | `source` (`new` or `load`) |
| `SessionEnd` | `reason` |
| `PreCompact`, `PostCompact` | Compaction trigger (`manual` or `auto`) |
| `StopFailure` | `error` class |
| `StopCancelled` | `reason` |
| `Stop`, `UserPromptSubmit` | Ignored (always fires) |

On the daemon route, hook payloads carry Grok snake_case wire tool names (`read_file`, `list_dir`, `grep`, `search_replace`, `write`, `run_terminal_command`, `spawn_subagent`, `ask_user_question`) plus unmapped PascalCase names such as `GetDynamicTools` and `CreatePlan` (with `read_file`'s `toolInput` using `target_file` rather than `path`), and shell-route `hashline_*` (line-hash edit) tools never fire (`10-hooks.md`, 2.0.6 capture, 2.0.15 capture). Subagents omit `AskQuestion` (`ask_user_question`) from their dynamic tool catalog (2.0.15 capture, one run). MCP calls match both `server__tool` and `mcp__server__tool`. Matchers expand common Claude and Cursor aliases (`10-hooks.md`):

| Matcher alias | Matched Grok wire tools |
| --- | --- |
| `Bash`, `Shell` | `run_terminal_command` |
| `Read` | `read_file` |
| `Edit`, `Write`, `MultiEdit` | `search_replace` (and `write` / `hashline_edit` depending on route) |
| `StrReplace`, `EditNotebook` | `search_replace`, `hashline_edit` |
| `Grep` | `grep` |
| `Glob`, `LS`, `List` | `list_dir` |
| `WebSearch` | `web_search` |
| `Fetch` | `web_fetch` |
| `Task`, `Agent` | `spawn_subagent` |

### Common input envelope

Every hook receives one JSON line terminated by a newline on stdin. On 2.0.6, the envelope emits both camelCase keys and snake_case compatibility duplicates on the wire (`10-hooks.md`, 2.0.6 capture, synthetic IDs and paths):

```json
{
  "hookEventName": "pre_tool_use",
  "hook_event_name": "PreToolUse",
  "sessionId": "019d0000-0000-7000-8000-000000000001",
  "session_id": "019d0000-0000-7000-8000-000000000001",
  "cwd": "/workspace/project",
  "workspaceRoot": "/workspace/project",
  "timestamp": "2026-12-01T15:11:20Z",
  "transcriptPath": "/home/user/.grok/agent-host/projects/workspace-project/agent-transcripts/019d0000-0000-7000-8000-000000000001/019d0000-0000-7000-8000-000000000001.jsonl",
  "transcript_path": "/home/user/.grok/agent-host/projects/workspace-project/agent-transcripts/019d0000-0000-7000-8000-000000000001/019d0000-0000-7000-8000-000000000001.jsonl",
  "permissionMode": "default",
  "permission_mode": "default",
  "toolName": "read_file",
  "tool_name": "read_file",
  "toolUseId": "call_1",
  "tool_use_id": "call_1",
  "toolInput": { "path": "src/lib.rs" },
  "tool_input": { "path": "src/lib.rs" },
  "toolInputTruncated": false
}
```

| Field | Presence | Meaning |
| --- | --- | --- |
| `hookEventName` / `hook_event_name` | always | `hookEventName` is snake_case (`pre_tool_use`, `stop_cancelled`). `hook_event_name` is PascalCase (`PreToolUse`, `StopCancelled`) |
| `sessionId` / `session_id` | always | Session UUID |
| `cwd`, `workspaceRoot` | always | Working directory and workspace root |
| `timestamp` | always | RFC 3339 dispatch timestamp |
| `transcriptPath` / `transcript_path` | optional | Path to `$GROK_HOME/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl` (or `<parent>/subagents/<child>/<child>.jsonl` in a child). Omitted on `SessionStart` with `source: "new"`, on a new session's first `UserPromptSubmit`, and on a child session's `UserPromptSubmit` (2.0.6 capture) |
| `promptId` | optional | Turn identifier (matches `usage.json` `turnId` on completed turns; 2.0.15 captures also observe `unfinished:<promptId>` for an interrupted in-flight turn resumed later and `usage:<promptId>` for a cancelled turn's token row, alongside `usage:<child-id>:...` for subagent work). Absent on session-scoped events (`SessionStart`, `idle_prompt` `Notification`, session-end `Stop`) and tool events (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`; 2.0.15 `10-hooks.md`, 2.0.15 capture) |
| `permissionMode` / `permission_mode` | optional | Emits `default`, `auto`, `plan`, or `bypassPermissions`. Never emits `acceptEdits` or `dontAsk` (`10-hooks.md`). Inside subagent child hooks on the daemon route, `permissionMode` reports `"default"` even when the parent runs under `--permission-mode auto` (2.0.15 capture) |

Additional top-level snake_case duplicates emitted alongside camelCase fields are `tool_name`, `tool_input`, `tool_use_id`, `tool_response` (copy of `toolResult`), `duration_ms`, `is_interrupt`, `stop_hook_active`, `last_assistant_message`, `error_details`, and `notification_type`. Observed `toolUseId` (`tool_use_id`) values contain a literal newline (`\n`, such as `call-<id>-0\nfc_<id>_0`, 2.0.6 capture). Nested entries inside `backgroundTasks` and `sessionCrons` stay camelCase on the wire (`10-hooks.md`).

Truncation caps (`10-hooks.md`):

- `toolInput` over 128 KiB keeps all keys and clips long strings at a shared threshold of at least 4 KiB with a ` [truncated]` marker, setting `toolInputTruncated: true`.
- `toolResult` over 128 KiB becomes the model-facing text with `toolResultTruncated: true`.
- `lastAssistantMessage` clips at 32,768 characters. `errorDetails`, `reasonDetails`, and free-text fields in `backgroundTasks` / `sessionCrons` clip at 1,000 characters. `cancelTrigger` clips at 64 characters.

### Event catalog

Grok defines 15 canonical hook events plus `SubagentEnd` as an alias for `SubagentStop` (`10-hooks.md`). Grok defines no separate API-request-start hook event, no compaction-driven `SessionStart` rotation, and no async queued-question hook event (`10-hooks.md`, 2.0.15 capture). Where `10-hooks.md` does not enumerate every event-specific wire JSON key, the table names documented and captured fields and matcher targets.

| Event | Fires | Documented and captured event-specific fields |
| --- | --- | --- |
| `SessionStart` | Root session starts (never for subagents or compaction) | `source`: `new` (includes `/new` and `/clear`, omits `transcriptPath`, 2.0.6 capture, 2.0.15 capture) or `load` (`--resume`, `--continue`, `/resume`, forked sessions, and ephemeral `/btw` side sessions; forked, resumed, and `/btw` sessions carry `source: "load"` and `modelId`, 2.0.6 capture, 2.0.15 capture). `/fork --no-worktree` immediately emits `Stop` and `SessionEnd` (`reason: "shutdown"`) on the parent, whereas `/clear` keeps the prior session open until TUI exit when both sessions emit `Stop` and `SessionEnd` (`reason: "shutdown"`) (2.0.15 capture). Claude matchers `startup`, `resume`, `clear`, `compact` never match |
| `UserPromptSubmit` | Prompt enters a turn | `prompt`, `promptId`, optional `subagentType` in a child. Omits `transcriptPath` on a new session's first prompt and on child prompts (2.0.6 capture, 2.0.15 capture). Does not fire for ephemeral `/btw` side questions (2.0.15 capture) or for background-shell and background-subagent auto-wake turns on the daemon route, where the wake turn emits `Stop` (`reason: "end_turn"`) with a new `promptId` and no `UserPromptSubmit` (2.0.15 capture: `background_shells.json`, `parent_parked_child.json`) |
| `PreToolUse` | Before a tool executes | `toolName`, `toolUseId`, `toolInput`, `toolInputTruncated`, optional `subagentType` |
| `PostToolUse` | After a tool executes (including non-zero shell exits) | Pre-tool fields plus `toolResult` (`tool_response`), `toolResultTruncated`, `durationMs` (`duration_ms`), `isBackgrounded`. For `ask_user_question`, `toolInput` carries `title` and `questions: [{id, prompt, options: [{id, label}]}]` (with optional `allow_multiple` on multi-select questions, 2.0.15 capture, one run) and `toolResult` carries the settlement or cancel payload (2.0.15 capture) |
| `PostToolUseFailure` | Tool dispatch fails or MCP tool returns an error | Tool fields plus `error`, `durationMs`, `isInterrupt` (`is_interrupt`) |
| `PermissionDenied` | Permission system denies a tool call | `toolName`, `toolUseId`, `toolInput`, `toolInputTruncated` |
| `Notification` | User-attention or status notification | `notificationType` (`notification_type`), `message` (display text), optional `level`, and `promptId` on turn-scoped prompts. `elicitation_dialog` carries only `message: "User question requested"` with no question text or options (2.0.15 capture). Child tool permission prompts fire `Notification` on the parent's `sessionId` and `promptId` with neither `subagentType` nor `subagentId` (2.0.15 capture) |
| `Stop` | Turn completes, or session tears down | `reason`, `stopHookActive` (`stop_hook_active`), `lastAssistantMessage` (`last_assistant_message`), `backgroundTasks`, `sessionCrons` |
| `StopFailure` | Turn ends on an API error (replaces `Stop`) | `error`, `errorDetails` (`error_details`), `lastAssistantMessage` (rendered error text), optional `subagentType` |
| `StopCancelled` | Turn ends without completing (replaces `Stop`) | `reason`, `cancelledBy`, optional `cancelTrigger` (omitted on interactive `Ctrl+C` and permission declines at 2.0.15, 2.0.15 capture), `reasonDetails`, `lastAssistantMessage`, optional `subagentType` |
| `SubagentStart` | Parent spawns a child | Fires in the parent session with `subagentId` (child session UUID), `subagentType`, `description`, `promptId`, and parent `transcriptPath` (2.0.6 capture, 2.0.15 capture). Under `--permission-mode default`, spawning a subagent first raises a parent `Notification` (`permission_prompt`, `"Tool permission requested"`); `SubagentStart` and the child's `UserPromptSubmit` can arrive in either order (2.0.15 capture) |
| `SubagentStop` | Child's turn ends (fires inside the child) | `phase` (`"gate"`), `subagentId`, `subagentType`, `stopHookActive`, `lastAssistantMessage`, `promptId`, and child `transcriptPath` (2.0.6 capture, 2.0.15 capture) |
| `PreCompact`, `PostCompact` | Before or after compaction | `source` (`manual` or `auto`) and `promptId` matching the zero-usage `usage.json` row (2.0.6 capture, 2.0.15 capture). `[session] auto_compact_threshold_percent` and `[model.<id>] context_window` are ignored on the hosted daemon route (2.0.15 capture), and subagents run no slash commands (2.0.15 `16-subagents.md`) |
| `SessionEnd` | Session terminates | `reason` (observed `"shutdown"`), carries `subagentType` in a child session (2.0.6 capture, 2.0.15 capture) |

Hooks that fire inside a subagent session include `subagentType` (absent in root sessions), so a root-session busy/idle observer exits early whenever `subagentType` is present (`10-hooks.md`). On the 2.0.15 daemon route, a child tool permission prompt is an exception: its `Notification` (`permission_prompt`) fires on the parent's `sessionId` and `promptId` with `subagentType` and `subagentId` omitted (2.0.15 capture).

Cursor camelCase event names map onto Grok events when loaded from Cursor hook files: `sessionStart` -> `SessionStart`, `sessionEnd` -> `SessionEnd`, `preToolUse` / `beforeShellExecution` / `beforeMCPExecution` / `beforeReadFile` -> `PreToolUse`, `postToolUse` / `afterShellExecution` / `afterMCPExecution` / `afterFileEdit` / `afterAgentResponse` / `afterAgentThought` -> `PostToolUse`, `postToolUseFailure` -> `PostToolUseFailure`, `beforeSubmitPrompt` -> `UserPromptSubmit`, `subagentStart` -> `SubagentStart`, `subagentStop` -> `SubagentStop`, `preCompact` -> `PreCompact`, `stop` -> `Stop` (`10-hooks.md`).

### Turn-end reports and notifications

A completed turn reports at most one of `Stop` (`reason: "end_turn"`), `StopFailure`, or `StopCancelled` (except an interrupt while a `Stop` hook is already running can produce a completed `Stop` followed by `StopCancelled`). Interactive turns that settle normally do so through one of those hooks or `Notification` (`idle_prompt`), with no separate hookless review-settle path (`10-hooks.md`); exceptions where no turn-end report fires (including a turn superseded by send-now, where the next `UserPromptSubmit` arrives without an intervening `Stop`, `StopCancelled`, or `idle_prompt`, 2.0.15 capture) are listed in the consumer caveats below. On session exit, Grok dispatches `SessionEnd` (`reason: "shutdown"`) and a trailing observe-only `Stop` with `reason: "shutdown"` (or `"channel_closed"`) and no `lastAssistantMessage`, ignoring any block decision; `SessionEnd` and the trailing `Stop` can arrive in either order a few milliseconds apart (`10-hooks.md`, 2.0.6 capture, 2.0.15 capture).

`StopFailure.error` classifies API failures into six closed values with no distinct safety-classifier outage class (2.0.15 `10-hooks.md`), and root API failures write no non-hook error record to root transcripts, statusline, or sidecars (observed on a zero-turn root `rate_limit` `StopFailure`, while a failed subagent's flat `<child-id>.jsonl` transcript writes `{"type":"turn_ended","status":"error","error":"..."}`, 2.0.15 capture):

| `StopFailure.error` | Cause |
| --- | --- |
| `rate_limit` | HTTP 429, capacity errors (503, 529), and hosted weekly-plan model entitlement refusals (for example `claude-haiku-5-5` on a Grok-only weekly plan, preceded by `Notification` `agent_error` and a 3-choice TUI modal where `Enter` switches model and `Shift+x` dismisses, 2.0.15 capture) |
| `authentication_failed` | HTTP 401 |
| `invalid_request` | Other 4xx |
| `server_error` | Other 5xx |
| `max_output_tokens` | Output limit reached |
| `unknown` | Unclassified API error |

`StopCancelled.reason` classifies non-completion turns:

| `StopCancelled.reason` | `cancelledBy` | Cause |
| --- | --- | --- |
| `user_interrupt` | `user` | `Ctrl+C`, client stop button, or ACP `session/cancel` (`cancelTrigger` omitted on interactive `Ctrl+C` at 2.0.15, 2.0.15 capture) |
| `permission_rejected` | `user` | User declined a tool call (`reasonDetails: "<tool>: ..."` and `cancelTrigger` omitted for both root and child declines at 2.0.15, 2.0.15 capture) |
| `permission_cancelled` | `user` | User dismissed the permission prompt |
| `max_turns` | `runtime` | `--max-turns` reached |
| `no_progress` | `runtime` | Repeated no-op rounds |
| `hook_blocked` | `runtime` | Blocked by a `UserPromptSubmit` hook |
| `hook_stopped` | `runtime` | Stopped by a hook returning `continue: false` |
| `unknown` | `unknown` | Unclassified non-completion, including closing the TUI while an unanswered root permission or question modal is open (2.0.15 capture) |

Consumer caveats for turn-end reports (`10-hooks.md`, 2.0.15 capture):

- A cancelled turn's report can arrive after the next turn's `UserPromptSubmit`. Correlate by `promptId`, not arrival order or `timestamp`.
- When a `Stop` hook blocks, `Stop` fires again for each continuation with `stopHookActive: true`. After 8 continuations, Grok ends the turn without consulting hooks.
- No turn-end report fires for successful bash-mode (`!`) or built-in slash commands, send-now (cancel-and-send), rewind, removed queued prompts, forced continuation cap, or reports still queued at teardown. An interrupted bash-mode command fires `StopCancelled` with no preceding `UserPromptSubmit`.
- Inside a child session, a parent `user_interrupt` does not fire `StopCancelled`. The child's own `max_turns`, `no_progress`, or declined permission does; at 2.0.15, declining or aborting a child's tool permission emits child `StopCancelled` (`reason: "permission_rejected"`, `cancelledBy: "user"`, `subagentType` set, `cancelTrigger` omitted) without `SubagentStop`, followed by parent `PostToolUseFailure` (`spawn_subagent`) and child `SessionEnd` (`reason: "shutdown"`) (2.0.15 capture).
- `Stop.backgroundTasks` entries carry `id`, `type` (`shell`, `monitor`, or `subagent` only; no `workflow` or ask-yielding background code-mode script type is emitted, 2.0.15 `10-hooks.md`), `status`, and optional `command`, `description`, or `agentType`. `Stop.sessionCrons` entries carry `id`, `schedule`, `recurring`, and `prompt`.
- While a turn is blocked on a foreground permission prompt with a background shell running, the turn stays blocked at the prompt and emits no parked `Stop` (`end_turn`) (2.0.15 capture, one run). Because 2.0.15 child tool permission prompts fire `Notification` on the parent's `promptId`, a background subagent raising a permission prompt before or while the parent parks is an untested path to a parked parent holding an open ask.
- On the daemon route, `SessionEnd` hooks run sequentially with a 60-second overall ceiling (see timeouts below for per-hook bounds).

`Notification` hooks fire with `notificationType` (`permission_prompt`, `elicitation_dialog`, `agent_error`, `idle_prompt`, `task_complete`) and display `message` text that can vary across releases. `permission_prompt` fires only when a permission UI is actually waiting on the user, never before an `auto`-mode classifier decision (and no permission-settle hook fires when `auto` allows a call, `10-hooks.md`, 2.0.15 `22-permissions-and-safety.md`). `idle_prompt` fires about 60 seconds after the session settles following at least one ended turn and is cancelled by a new user message (`10-hooks.md`). On the 2.0.15 daemon route (2.0.15 capture):

- File-edit (`StrReplace`) permission prompts emit `Notification` (`permission_prompt`, `message: "Tool permission requested"`), never `"Diff review requested"` (2.0.15 capture; 2.0.15 `10-hooks.md` notes shell-route inline `permission_prompt` chains for diff review and plan approval).
- Plan approval (`CreatePlan` followed by `Stop` `reason: "end_turn"`) opens the TUI plan-approval bar (`a approve | s request changes | ...`) with zero `Notification` hooks (`"Plan approval requested"` does not fire on the 2.0.15 daemon route, 2.0.15 capture).
- Child tool permission prompts fire `Notification` (`permission_prompt`, `message: "Tool permission requested"`) on the parent's `sessionId` and `promptId` without `subagentType`, `subagentId`, or `toolUseId`, so child `PostToolUse` (which carries `toolUseId` and omits `promptId`) shares no native key with the parent notification (2.0.15 capture, 2.0.15 `10-hooks.md`).
- User questions (`ask_user_question`) are blocking with no async queued-question surface, and their wait-time `Notification` (`elicitation_dialog`) sends only `message: "User question requested"` without question text, options, or multi-select flags (2.0.15 capture).

### Decisions, exit codes, and timeouts

Events that inspect stdout accept these JSON shapes (`10-hooks.md`):

| Event | Output JSON contract |
| --- | --- |
| `PreToolUse` | `{"decision": "allow" \| "deny" \| "ask" \| "defer", "reason": "..."}` or canonical `hookSpecificOutput.permissionDecision` with `permissionDecisionReason` (nested overrides top-level, legacy `approve`/`block` accepted). `allow` means not blocked and does not skip permission prompts. `defer` neither blocks nor approves, drops `updatedInput` and `additionalContext`, logs a warning, and ranks below `ask`. `hookSpecificOutput.updatedInput` replaces the full tool input (schema failure denies, last rewrite wins). `hookSpecificOutput.additionalContext` adds model context (dropped on deny). `{"continue": false, "stopReason": "..."}` stops the turn (on the external `agent-host` daemon, denies the call while the turn continues) |
| `UserPromptSubmit` | `{"decision": "block", "reason": "..."}` or `{"continue": false, "stopReason": "..."}` blocks typed prompts. Stdout of an allowing hook is discarded (no `additionalContext`). `10-hooks.md` marks auto-wake turns (task/subagent completions, scheduler fires) and subagent prompts observe-only; in 2.0.15 daemon-route captures (`background_shells.json`, `parent_parked_child.json`), background-shell and background-subagent wake turns emit `Stop` with a new `promptId` and no `UserPromptSubmit` |
| `PostToolUse` | `{"decision": "block", "reason": "..."}` feeds back to the model (does not cancel the already-run tool). `hookSpecificOutput.additionalContext` adds model context. `hookSpecificOutput.updatedToolOutput` (or MCP-only `updatedMCPToolOutput`) replaces the model's copy of the tool output while keeping the original in the transcript. `continue: false` stops the turn on the shell route |
| `PostToolUseFailure` | Supports `hookSpecificOutput.additionalContext`, error output replacement (shell route only, ignored on daemon), and `continue: false` |
| `Stop`, `SubagentStop` | `{"decision": "block", "reason": "..."}` or `hookSpecificOutput.additionalContext` keeps the agent working. `{"continue": false, "stopReason": "..."}` overrides blocks and ends the turn |

Exit code semantics (`10-hooks.md`):

| Exit code | Effect |
| --- | --- |
| `0` | Parse stdout JSON when present. Empty or plain stdout allows |
| `2` | `PreToolUse`: deny (beats `allow`/`ask`/`defer`, first stderr line used if JSON gives no reason). `UserPromptSubmit`: block with stderr. `Stop`/`SubagentStop`: block with stderr only when no readable JSON reply is present. `PostToolUse`: feed stderr to the model |
| Other non-zero | Fails open by default, except explicit `PreToolUse` `deny` / `continue: false` or valid `Stop` decision JSON still apply, and `failClosed: true` / `onFailure: "block"` blocks on `PreToolUse` and `UserPromptSubmit`. Non-zero exits drop `updatedInput`, `additionalContext`, and output replacements |

Reply parsing caps at 8 MiB and 524,288 JSON values/keys, with `updatedInput` and output-replacement nesting capped at 124 levels. `Stop`/`PostToolUse` feedback and `PreToolUse` `additionalContext` clip at 10,000 characters, and output replacements may grow at most 64 KiB beyond the original text (`10-hooks.md`).

Default per-event timeouts (`10-hooks.md`):

| Event | Default timeout |
| --- | --- |
| `Stop`, `SubagentStop`, `PostToolUse`, `PostToolUseFailure` | 600 s |
| `UserPromptSubmit` | 30 s |
| `SessionEnd` | 1.5 s (`GROK_SESSION_END_HOOKS_TIMEOUT_MS`, max 60,000 ms) |
| All other events, including `PreToolUse` | 5 s (60 s for direct Cursor hook entries) |

### Command runner, environment, and HTTP hooks

When `args` is present, Grok starts `command` directly without a shell. Without `args`, shell expressions run under `sh -c` on Unix (or PowerShell / Git Bash on Windows), and literal executable paths run directly. The working directory is the workspace root (`10-hooks.md`).

Grok strips its own credentials (such as `XAI_API_KEY` and `GROK_AUTH_PATH`) from hook environments while preserving other launcher environment variables (such as `RIMZ_*`). Reserved variables set by the runner cannot be overridden by handler `env`:

| Variable | Set for |
| --- | --- |
| `GROK_HOOK_EVENT` | Every hook (snake_case event name) |
| `GROK_HOOK_NAME` | Every hook (the runner's label for that hook, plugin-prefixed for plugins) |
| `GROK_SESSION_ID` | Every hook |
| `GROK_WORKSPACE_ROOT`, `CLAUDE_PROJECT_DIR` | Every hook (workspace root) |
| `GROK_PLUGIN_ROOT`, `GROK_PLUGIN_DATA` (plus `CLAUDE_PLUGIN_*`) | Plugin hooks |
| `CURSOR_PROJECT_DIR`, `CURSOR_VERSION` | Direct Cursor hook entries only |

`$VAR` and `${VAR}` expand in `command` and `url`. In `args`, only handler `env`, plugin, and reserved runner variables expand (`$HOME` and unset names remain literal).

HTTP hooks POST the full JSON event envelope to an HTTPS URL or HTTP loopback (`127.0.0.0/8`, `::1`, `localhost`). Both schemes reject RFC 1918 private ranges, CGNAT (`100.64.0.0/10`), link-local / cloud metadata (`169.254.0.0/16`, `fe80::/10`), ULA (`fc00::/7`), multicast, and reserved addresses across all resolved IPs, follow no redirects, and do not support custom `headers`. On Linux under a restricted-network sandbox, non-managed HTTP loopback hooks are blocked (`10-hooks.md`).

## Status line

Grok Build 2.0.x includes an optional status row at the bottom of the TUI, disabled by default (`25-status-line.md`). Configure it in `$GROK_HOME/config.toml` (or managed config) under `[ui.status_line]`. Repository `.grok/config.toml` files and remote config patches cannot set `[ui.status_line]`.

```toml
[ui.status_line]
type = "command"
command = "~/.grok/statusline.sh"
padding = 0
refresh_interval = 300
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `type` | string | `"disabled"` | `"builtin"`, `"command"`, or `"disabled"` (`"off"`, `"none"`, `"hidden"` accepted) |
| `items` | array | `["cwd", "model", "context"]` | Built-in segments (`cwd`, `model`, `context`, `cost`, `turn-timer`, `session-name`) |
| `command` | string | none | Command line or executable path (`~/` expands) for `type = "command"` |
| `padding` | integer | `0` | Horizontal spacing per side (0 to 16) |
| `refresh_interval` | integer | unset | Timer interval in seconds (1 to 86,400) for `command` rows. Timer runs set `"trigger": "refresh_interval"` and reuse the last state payload |

### Execution and daemon-route behavior

A `command` status line runs as a fresh process on each update (`25-status-line.md`, 2.0.6 capture, 2.0.15 capture):

- Output: up to 5 lines, each clipped at 1,024 characters (counting ANSI escapes), 64 KiB stdout cap, 10-second timeout. ANSI colors and `http`/`https`/`mailto` OSC 8 hyperlinks render. Printing nothing removes the status row with no fallback to built-in segments. Anything printed is shown even on a non-zero exit. Stderr is never painted.
- Environment: inherits launcher environment variables (including `RIMZ_*`), strips Grok credentials (`XAI_API_KEY`, `GROK_AUTH_PATH`), clears `BASH_ENV` and `ENV`, sets `GIT_OPTIONAL_LOCKS=0`, neutralizes pagers/editors, and sets `COLUMNS` and `LINES` to the status row's dimensions. Background child processes are killed when the script exits.
- Refresh cadence on the daemon route: `25-status-line.md` documents updates on session open or client attach, turn start, turn end, model or effort switch, model-list refresh, and compaction summary arrival, debounced at 300 ms (100 ms for resize, a new snapshot, or switching agents) without cancelling an in-flight command (so a queued update waits for the running script to finish before its debounce elapses), and claims the daemon route does not refresh on git HEAD moves or continuously during a running turn (2.0.15 `25-status-line.md`). Live 2.0.15 daemon-route captures show three additional details (2.0.15 capture): the status line is suppressed on the welcome screen until the first prompt activates agent view (matching 2.0.15 `25-status-line.md`) or `/quit` runs before teardown; while a turn is active (including while held at a permission prompt or running `/compact`), Grok re-invokes the command with `"trigger": "state"` payloads paced by the 300 ms debounce plus the script's own runtime and stops once idle (`prompt_id` absent), with payloads not identical across a turn as fields such as `session_name`, `cost.total_duration_ms`, and `context_window.context_tokens` update (in a three-call tool turn, `context_tokens` changed only in the push just before `Stop`; in a subagent turn, `context_tokens` changed twice before `Stop`, once at subagent completion and again before parent `Stop`); and `/clear`, `--resume <id>`, `/rename <title>`, and `/rewind` trigger immediate `"trigger": "state"` pushes (with `/rewind` dropping `context_tokens` to the target turn while firing zero hooks). A turn started outside the TUI client (such as a wake turn or another client's turn) carries `prompt_id` `remote-turn-<turn id>`.
- Timer runs (`refresh_interval`): failures keep the last painted output for the first two consecutive failures and display an error on the third consecutive failure (logging failures to `$GROK_HOME/logs/unified.jsonl`).

### Stdin JSON payload

Grok writes one trailing-newline JSON object to stdin. Fields Grok cannot source are omitted rather than null-filled. On the daemon route, `transcript_path` is omitted (`25-status-line.md`, 2.0.6 capture, illustrative example with synthetic IDs):

```json
{
  "schema_version": 1,
  "cwd": "/workspace/project",
  "session_id": "019d0000-0000-7000-8000-000000000001",
  "session_name": "Simple ping connectivity check",
  "prompt_id": "prompt-1",
  "model": { "id": "grok-4.7", "display_name": "Grok 4.7" },
  "workspace": {
    "current_dir": "/workspace/project",
    "repo_root": "/workspace/project",
    "branch": "main",
    "repo": { "host": "github.com", "owner": "org", "name": "project" }
  },
  "version": "2.0.6",
  "cost": { "total_duration_ms": 12450, "total_api_duration_ms": 4200, "total_cost_usd": 0.012 },
  "context_window": {
    "context_window_size": 256000,
    "context_tokens": 20345,
    "session_input_tokens": 20345,
    "session_output_tokens": 30,
    "session_usage": {
      "input_tokens": 17785,
      "output_tokens": 30,
      "cache_creation_input_tokens": 0,
      "cache_read_input_tokens": 2560
    },
    "used_percentage": 8,
    "remaining_percentage": 92,
    "auto_compact_threshold_percent": 85
  },
  "turn": { "started_at_ms": 1796137800000 },
  "trigger": "state"
}
```

| Field | Presence | Meaning |
| --- | --- | --- |
| `schema_version`, `version` | always | Payload schema integer (test with `>=`) and display Grok version |
| `cwd`, `session_id` | always | Working directory and session UUID |
| `session_name` | optional | Tab/session title |
| `prompt_id` | in-turn only | Current TUI prompt UUID, or `remote-turn-<turn id>` on the daemon route for turns started outside the TUI client. In 2.0.15 captures, `prompt_id` carries a TUI-local UUID distinct from hook `promptId` and `usage.json` `turns[].turnId` (2.0.15 capture) |
| `transcript_path` | omitted on daemon | Points to `updates.jsonl` on the shell route only, omitted on the daemon route |
| `model.{id,display_name}` | optional | Current model ID and display name |
| `workspace.{current_dir,repo_root,branch,git_worktree,repo}` | optional subfields | Workspace paths, branch (omitted on detached HEAD), worktree name, and `origin` remote `{host,owner,name}` |
| `cost.{total_duration_ms,total_api_duration_ms,total_cost_usd}` | optional | Process-attached duration, API wait, and optional session cost (omitted when unknown or unreadable). In 2.0.15 daemon-route captures, `total_api_duration_ms` stays `0` and `total_cost_usd` is omitted throughout (2.0.15 capture; 2.0.15 `25-status-line.md` notes `total_cost_usd` is absent until something in the session carries a price) |
| `context_window.context_window_size`, `.context_tokens` | optional | Model context window and live active tokens in the window. `25-status-line.md` describes `context_tokens` as active input tokens that drop after compaction; in 2.0.15 captures, single-call turns report `inputTokens + outputTokens` (`usage.json` `totalTokens`) and `/rewind` drops `context_tokens` to the target turn's count. Two `/compact` captures of a one-turn session (about 15k tokens, nearly all system prompt) show the same `context_tokens` before `PreCompact` and after `PostCompact` until exit, which cannot show whether a longer conversation drops (2.0.15 capture) |
| `context_window.used_percentage`, `.remaining_percentage` | optional | Whole numbers `0` to `100` (omitted if size or tokens are unknown) |
| `context_window.auto_compact_threshold_percent` | optional | Auto-compaction threshold percentage (`25-status-line.md`, 2.0.6 capture; omitted across 2.0.15 daemon-route captures, 2.0.15 capture) |
| `context_window.session_input_tokens`, `.session_output_tokens` | optional | Cumulative session input and output tokens (can exceed `context_window_size`) |
| `context_window.session_usage.{input_tokens,output_tokens,cache_creation_input_tokens,cache_read_input_tokens}` | optional | Cumulative session buckets. `input_tokens` is uncached input, and `input_tokens + cache_creation_input_tokens + cache_read_input_tokens == session_input_tokens` |
| `effort.level` | optional | Reasoning effort when supported by the active model (present on `grok-4.6` and `grok-4.7` at 2.0.15, 2.0.15 capture; omitted for `grok-4.7` at 2.0.6) |
| `turn.started_at_ms` | in-turn only | Unix milliseconds when the active turn started |
| `worktree.{name,path,branch,main_worktree_root}` | in linked worktree | Linked worktree metadata |
| `trigger` | always on stdin | `"state"` or `"refresh_interval"` |

The status-line payload omits lines-changed counts, rate-limit summaries (5-hour, weekly, other-duration, model sub-limit, or gateway spend limits), thinking or fast-mode flags, prompt-cache TTL, turn errors, and any provider-wide fallback context window (2.0.15 `25-status-line.md`, 2.0.15 capture).

## Authentication, account identity, and usage quota

### `grok whoami --format json`

`grok whoami` prints the active account following the Cursor CLI `agent status` format (2.0.6 `grok whoami --help`). The JSON flag is `--format json` (`--json` is rejected with exit 2, 2.0.6 probe).

Authenticated schema (2.0.6 capture, synthetic user info; in 2.0.15 captures `userInfo.userId` is an integer and `userInfo.createdAt` carries millisecond `.fffZ` precision, 2.0.15 capture):

```json
{
  "status": "authenticated",
  "isAuthenticated": true,
  "hasAccessToken": true,
  "hasRefreshToken": true,
  "userInfo": {
    "email": "user@example.com",
    "userId": "user-id",
    "firstName": "Example",
    "createdAt": "2026-01-01T00:00:00Z"
  }
}
```

Unauthenticated output (exits 0 across absent or empty `auth.json` and API-key-only setups, 2.0.6 probe, 2.0.15 capture):

```json
{
  "status": "unauthenticated",
  "isAuthenticated": false,
  "hasAccessToken": false,
  "hasRefreshToken": false,
  "message": "Not logged in"
}
```

### `grok usage --json`

Without a session ID, `grok usage --json` queries the background `agent-host` daemon for the active account's plan usage limit (2.0.6 capture, 2.0.6 `grok usage --help`, 2.0.15 capture):

```json
{
  "status": "ok",
  "plan": "Free",
  "period": null,
  "usedPercent": 2.5,
  "resetsAt": "2026-12-03T14:53:24Z",
  "payAsYouGo": { "mode": "disabled" },
  "partialFailure": null
}
```

The 2.0.15 JSON serializer (`0x8d5dcc0`, 2.0.15 binary) writes `status` as one of six strings: `"ok"`, `"managedByTeam"`, `"apiKey"`, `"modelEndpoint"`, `"selfMetered"`, or `"noBillingData"`. Every non-`"ok"` status serializes an object with only `status` (exit codes for non-`"ok"` statuses under `--json` are unprobed). On `"ok"`, the serializer always writes `status`, `plan` (string or `null`), `period` (`"weekly"`, `"monthly"`, or `null`, 2.0.15 binary `0x8d5e2b0` / `0x8ef10c0`), `usedPercent` (number or `null`), `resetsAt` (RFC 3339 or `null`), `payAsYouGo` (always an object), and `partialFailure` (string or `null`; non-null text unprobed). `payAsYouGo` (`0x8d5e300`, 2.0.15 binary) takes five shapes with whole signed integer cent counts (`0x8ef3dc0`): `{"mode":"disabled"}`, `{"mode":"limited","usedCents":<i64>,"limitCents":<i64>}` (`limitCents` is converted from the upstream dollar hard limit as `BigInt(hardLimit) * 100n` in the bundled daemon), `{"mode":"unlimited","usedCents":<i64>}`, `{"mode":"noPersonalLimit","usedCents":<i64>}`, and `{"mode":"unknown"}`. On a Free login `period` is `null` and `payAsYouGo` is `{"mode": "disabled"}` (2.0.6 capture). On a Premium login `period` is `"weekly"` and `payAsYouGo` is `{"mode": "unlimited", "usedCents": 0}` (2.0.7 capture on `grok 2.0.7 (11c359439e88, public 1.0.98) [unified]`, re-confirmed in 2.0.15 capture). Without a session login (including absent or empty `auth.json` and API-key-only setups), `grok usage --json` exits 1 with empty stdout (`""`) and a multi-line stderr error starting `Error: Not signed in.` that points to `grok login --device-code` and `grok login` (2.0.6 probe, 2.0.15 `17-sessions.md`, 2.0.15 capture). On a team-metered deployment, plain `grok usage` exits 0 with `Usage limits are managed by your team.` (`17-sessions.md`). The 2.0.15 `grok usage --json` output defines no lapsed, expired, or cancelled subscription status or field: when upstream returns no plan usage, the bundled daemon's `toAccountUsageSummary` emits `MANAGED_BY_TEAM` for enterprise users and `UNAVAILABLE` otherwise, and what upstream returns for a lapsed account is unprobed (2.0.15 binary, 2.0.15 capture). Passing `<session-id> [turn]` prints the persisted `usage.json` token totals for that session without `--json` (see [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id)). `grok usage --json` exposes one account plan window (`period` is `"weekly"`, `"monthly"`, or `null`) with percentage `usedPercent` and reset timestamp `resetsAt`; it carries no 5-hour window, no per-model sub-limit, no gateway USD spend limit, and no numeric weekly allowance capacity (2.0.6 capture, 2.0.7 capture, 2.0.15 capture, 2.0.15 binary).

### Credential store (`auth.json`) and precedence

`grok login` authenticates via browser OAuth (`--oauth`, default, called SpaceXSI OAuth in `02-authentication.md`) or device code (`--device-auth` / `--device-code`). `grok logout` (`0xdf435d0` -> `0xf402e60`, 2.0.15 binary) removes the current scope, `auth_command::session`, `cursor::api_key`, `cursor::xai_api_key`, and any key containing `#supergrok:` while leaving `xai::api_key` intact; it never unlinks `auth.json`, rewriting the file atomically with mode `0600` (`0xf475aa0`) as `{}` (empty map serializer `0xf41c2c0`, no trailing newline) when no scopes remain, when `auth.json` was absent, or after backing up a corrupt store. Grok also supports customer OIDC (`[grok_com_config.oidc]` or `GROK_OIDC_ISSUER` + `GROK_OIDC_CLIENT_ID`) and an external auth provider command (`[auth] auth_provider_command` or `GROK_AUTH_PROVIDER_COMMAND`, which receives `GROK_AUTH_EXPIRED=1` on headless refreshes and unset on interactive sign-ins, printing a bare token or JSON `{access_token, refresh_token?, expires_in?, issuer?}` on stdout) (`02-authentication.md`).

Credentials live in `GROK_AUTH_PATH` when set and non-empty, otherwise `$GROK_HOME/auth.json` (mode `0600`, hot-reloaded on the next API call). The file maps scope keys to credential objects whose serializer (`0xf38db20`, 32-field table `0x1311ce80`, `auth_mode` variants `web_login`, `oidc`, `external`, `api_key` at `0x1311d090`, 2.0.15 binary) always emits `key`, `auth_mode`, `create_time`, `user_id`, `email` (`null` when unset), and `coding_data_retention_opt_out` and skips unset optional fields (2.0.6 capture, 2.0.15 binary):

- `cursor::session`: unified Cursor/Grok login (`auth_mode: "oidc"`, `oidc_issuer: "https://cursor.com"`). The unified daemon uses `cursor::session` when present. Observed fields: `auth_mode`, `coding_data_retention_opt_out`, `create_time`, `email`, `expires_at`, `key`, `oidc_issuer`, `refresh_token`, `user_id`.
- `https://auth.x.ai::<id>`: xAI (SpaceXSI) OAuth login (`auth_mode: "oidc"`, `oidc_issuer: "https://auth.x.ai"`). Observed fields add `coding_data_team`, `oidc_client_id`, `principal_id`, `principal_type`, `profile_image_asset_id`, `team_id`, and `team_zero_data_retention`.
- `xai::api_key`: stored API key record written by `0xf473610` (default record `0xf3a0ac0`, 2.0.15 binary) with `key`, `auth_mode: "api_key"`, `create_time`, `user_id: ""`, `email: null`, and `coding_data_retention_opt_out: true` while preserving other scopes in the file.

Credentials without a server-provided expiry default to a 30-day lifetime, and Grok proactively refreshes 300 seconds before expiry (`GROK_AUTH_EARLY_INVALIDATION_SECS`).

Per-request credential precedence, highest to lowest (`02-authentication.md`):

1. Per-model `api_key` or `env_key` under `[model.<name>]` in `config.toml`.
2. Active session token in `auth.json` (populated in order: external auth provider > enterprise OIDC > xAI OAuth2 / unified session).
3. `XAI_API_KEY` environment variable (fallback when no session token is active, unless API-key auth is disabled by policy).

## Folder trust, permissions, and sandbox

### Folder trust (`trusted_folders.toml`)

Folder trust is stored in `$GROK_HOME/trusted_folders.toml` (locked via `trusted_folders.toml.lock`) with one TOML table per trusted absolute directory (2.0.6 capture):

```toml
[folders."/abs/path"]
trusted = true
decided_at = 1796137754
```

`decided_at` is Unix seconds. Trusting a folder covers subdirectories of the same git repository, but a nested git checkout is a separate workspace and is not covered (`10-hooks.md`). In 2.0.7 probes, keys inside a linked worktree resolve to the main checkout root (trusting the worktree path or a repository subdirectory trusts nothing), keys outside Git match the exact canonical directory, `$HOME` (exact, not children) and `/` are always trusted, stored keys match with or without a trailing `/` without canonicalizing symlinks, `trusted = false` (written by `/hooks-untrust`) prompts again at startup, and `[folder_trust] enabled = false` is honored from `$GROK_HOME/config.toml` and `$GROK_HOME/managed_config.toml` but not from an unsigned `$GROK_HOME/requirements.toml`.

One folder-trust grant gates all of these project surfaces together (`10-hooks.md`, `22-permissions-and-safety.md`, `05-configuration.md`):

- Hooks (project hooks in both interactive and headless modes, plus user-scoped hooks in interactive sessions).
- Project MCP servers and LSP servers.
- Project instructions (`AGENTS.md`, `CLAUDE.md`, `.grok/rules/`, compat rules) and project skills/commands.
- Project permission rules (`.grok/config.toml`, `.claude/settings.json`), project `[env]`, project `[mcp] max_output_bytes`, and project `.grok/workflows`.

Grant trust via `--trust`, `/hooks-trust`, or the startup folder-trust prompt, and revoke it via `/hooks-untrust` (the `/hooks` modal does not grant project trust, `04-slash-commands.md`). Disable the folder-trust gate across all surfaces with `GROK_FOLDER_TRUST=0` or `[folder_trust] enabled = false` (`10-hooks.md`).

### Permission modes and rules

| Mode | `--permission-mode` value | Behavior |
| --- | --- | --- |
| Ask | `default` | Allows read-only tools and built-in read-only shell commands, prompts for everything else. Default for `grok -p` and `grok agent` |
| Accept edits | `acceptEdits` | Allows file edits without prompting. On the daemon route, 2.0.15 `22-permissions-and-safety.md` scopes `--permission-mode acceptEdits` to `grok --permission-mode acceptEdits agent stdio` and `acp` (refused on the native route and shared leader); an interactive 2.0.15 TUI launch with `--permission-mode acceptEdits` fell back to `permissionMode: "default"` in hooks and prompted on `StrReplace` (2.0.15 capture, one preserved run) |
| Auto-review | `auto` | Classifier allows safe calls and blocks or escalates others before any `permission_prompt` notification fires, emitting no permission-settle hook on auto-allowed calls (2.0.15 `22-permissions-and-safety.md`, `10-hooks.md`). Default for the interactive TUI when auto-review is enabled |
| Do not ask | `dontAsk` | Runs only pre-approved tools and built-in read-only operations |
| Always-approve | `bypassPermissions` | Skips interactive prompts (`--always-approve` / `--yolo`). `deny` rules, hooks, and matching shell `ask` rules still apply |
| Plan | `plan` | Headless `--permission-mode plan` holds plan and refuses every edit except the plan file on both shell and daemon routes. Interactive plan mode on the daemon route permits markdown file edits and refuses workflows (`22-permissions-and-safety.md`) |

Authorization runs in five steps: `PreToolUse` hooks -> permission rules (`deny` > `ask` > `allow`) -> remembered grants -> built-in auto-approvals -> prompt policy. `bypassPermissions` short-circuits after permission rules (skipping remembered grants and non-shell `ask` rules, while keeping `deny` rules, hooks, and shell `ask` rules). Project configs cannot set `always-approve` as the default, and `requirements.toml` can lock it off with `[ui] disable_bypass_permissions_mode = true` (or legacy `yolo = false`) (`22-permissions-and-safety.md`).

Permission rules load once at session start from global `config.toml`, project `.grok/config.toml` (repo root to cwd), user/project `.claude/settings*.json`, `managed_config.toml`, and `/etc/grok/requirements.toml`. Rule strings use recognized tool names `Bash`, `Read` (also governs `grep`), `Edit` (and `Write`), `Grep` (and `Glob`), `MCPTool` (`MCPTool(server__tool)` or compat `mcp__server__tool`), `WebFetch` (`WebFetch(domain:example.com)`), `WebSearch`, or `*` (`22-permissions-and-safety.md`). In 2.0.7 probes, `--allow` shell prefixes (`Bash(prefix:*)`, `Bash(prefix)`) are word-bounded and match both the bare verb and trailing arguments (whereas `Bash(prefix *)` requires arguments), do not peel `VAR=val`, `env`, `cd ... &&`, pipes to non-matching commands, or absolute binary paths, and abort headless with exit 1 on lowercase tool names or specifiers on unsupported tools (such as `Skill(...)`, `Task(...)`, `MultiEdit(...)`, `Agent(...)`, `Execute(...)`). `--deny` rules keep raw (non-word-bounded) prefix matching and peel `VAR=val`, `env`, and `cd ... &&` wrappers while still missing absolute binary paths.

### Sandbox profiles

Profile selection for a new session resolves `--sandbox <PROFILE>` / `GROK_SANDBOX` > `[sandbox] profile` > `off`. Resumed sessions restore their saved profile and reject a different explicit profile (unless `requirements.toml` pins one). Custom profiles live in `~/.grok/sandbox.toml` and `.grok/sandbox.toml` (`extends`, `restrict_network`, `read_only`, `read_write`, `deny`, `workspace_write`). On the CLI only, `--sandbox enabled` aliases `workspace` and `--sandbox disabled` aliases `off` unless shadowed by a custom profile (`18-sandbox.md`).

| Profile | Read | Write (per `18-sandbox.md`) | Child network (Linux) |
| --- | --- | --- | --- |
| `off` (default) | Unrestricted | Unrestricted | Allowed |
| `workspace` | Everywhere | CWD + `~/.grok/` + `/tmp` + `/var/tmp` | Allowed |
| `devbox` | Everywhere | All top-level dirs except `/data` and virtual filesystems | Allowed |
| `read-only` | Everywhere | `~/.grok/` + `/tmp` + `/var/tmp` | Blocked (seccomp) |
| `strict` | CWD + system paths + `~/.grok` | CWD + `~/.grok/sessions` + `~/.grok/daemon/run/strict` + `/tmp` + `/var/tmp` | Blocked (seccomp) |
| `minimal` | CWD + `~/.grok` + minimal system paths | `~/.grok/sessions` + `~/.grok/daemon/run/minimal` | Blocked (seccomp) |

Confinement mechanics and failure behavior (`18-sandbox.md`):

- Linux uses Landlock (kernel 5.13+, truncation from 6.2 / ABI v3), bubblewrap (`bwrap`) for `deny` read/write bind-overs and read-only mounts, and seccomp for `restrict_network`. macOS uses Seatbelt (`restrict_network` is a no-op on macOS). Built-in in-process HTTP calls (LLM API, web search/fetch, HTTPS hooks) are unaffected by child-network blocking.
- Fail-closed rules: explicitly requested custom profiles, Linux `deny` paths when `bubblewrap` is missing, malformed globs, and non-`devbox` global/project hook write-protections refuse to start if confinement cannot be applied. Built-in profiles without those requirements print `warning: sandbox could not be applied: <reason>` on stderr and continue without enforcement.
- Requesting any non-`off` profile refuses the shared leader (each session runs its own backend instead of attaching to `leader.sock`) and disables auto-updates. `strict`, `read-only`, and `minimal` disable git worktree creation.

## Headless structured output

Headless mode activates with `-p`/`--single`, `--prompt-file`, `--prompt-json`, or a positional prompt when stdin is not a TTY and no controlling terminal is present. The same native hooks run in headless mode. A tool call needing approval is refused (exit code stays `0`) unless `--always-approve` or allow rules cover it (`14-headless-mode.md`).

| `--output-format` | Output shape |
| --- | --- |
| `plain` (alias `text`, default) | Human-readable text (omits `Task` subagent text, prints workflow agent text) |
| `json` | Single JSON object: `text`, `stopReason`, `sessionId`, `requestId`, `cwd`, `num_turns`, `usage`, `modelUsage`, `total_cost_usd`, `total_cost_usd_ticks`, optional `thought` and hook `error`. Failure emits `{"type":"error","message":"..."}` |
| `streaming-json` | NDJSON of `type`-tagged records derived from ACP updates: `thought`, `tool_call`, `tool_call_update`, `text`, `usage`, `plan`, `available_commands`, `end`, `error` (non-exhaustive, also `max_turns_reached`, `auto_compact_*`) |
| `streaming-messages-json` | NDJSON in Anthropic Messages API format: `system`/`init` (includes `mcp_servers[].status`: `connected`, `failed`, `needs-auth`, `pending`, `disabled`), `assistant`, `user` (`tool_result`), `result` (`subtype`, `is_error`, `duration_ms`, `duration_api_ms`, `num_turns`, `result`, `stop_reason`, `total_cost_usd`, `usage`, `modelUsage`, `session_id`, `uuid`, `structured_output`, `errors[]`). `--include-partial-messages` adds `stream_event` frames |
| `stream-json` | Cursor-unified NDJSON where every event carries `session_id`: `system/init`, `user`, `thinking/delta`, `thinking/completed`, `assistant`, `tool_call/started`, `tool_call/completed`, `retry/starting`, `result/success` (with `usage`: `inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens`, optional `reasoningTokens`). `timestamp_ms` appears on `thinking/*`, pre-tool or partial `assistant`, `tool_call/*`, and `retry/starting`, and is omitted on `system/init`, `user`, the final `assistant` message, and `result/success` |

Spend and stop-reason policy (`14-headless-mode.md`):

- In `json` and `streaming-json` `end`, `usage.input_tokens` and `modelUsage.*.inputTokens` are uncached input only, and `total_tokens = input_tokens + cache_read_input_tokens + cache_creation_input_tokens + output_tokens`. `end`'s spend already sums the entire run, so do not sum `usage` lines onto it.
- `total_cost_usd` and `total_cost_usd_ticks` (`1e10` ticks/USD) appear only when cost is complete. Setting `cost_is_partial` or `usage_is_incomplete` omits all cost floats (including per-model `costUSD`). By contrast, `streaming-messages-json` zero-fills missing `usage` and `total_cost_usd` with a stderr warning.
- `end.stopReason` values include `end_turn`, `max_tokens`, `max_turn_requests`, `refusal`, `cancelled`, `hook_blocked`, and `hook_stopped` (non-exhaustive).
- Exit codes: `0` success, `1` error (auth, network, runtime, background timeout, hook stop, or later-turn failure), `130` SIGINT, `143` SIGTERM. A `Stop` or `SubagentStop` hook returning `continue: false` still ends with `end_turn` and exit `0`.
- Background wait flags: `--background-wait-timeout <secs>` (default 600 s after latest turn), `--no-wait-for-background`, and daemon-only `--background-shell-timeout <secs>` (mutually exclusive with `--background-wait-timeout`).

## Agent Client Protocol (ACP)

`grok agent` serves JSON-RPC 2.0 over `stdio`, WebSocket `serve`, relay `headless`, or shared `leader` (`15-agent-mode.md`, 2.0.6 `grok agent --help`). Agent-level flags (`-m`/`--model`, `--reasoning-effort`/`--effort`, `--always-approve`, `--agent-profile`, `--plugin-dir`, `--leader`/`--no-leader`, `--reauth`) go between `agent` and the transport subcommand.

Standard ACP methods include `initialize`, `session/new`, `session/load`, `session/resume`, `session/prompt`, `session/update`, `session/cancel`, `session/list`, `session/close`, and `session/set_config_option`. `session/new` and `session/load` return typed `configOptions` for `model` and `reasoning_effort`. ACP `reasoning_effort` accepts `minimal`, `low`, `medium`, `high`, and `xhigh` (`15-agent-mode.md`, excluding the CLI's `none` and `max`).

`session/new` accepts `_meta` fields (`yoloMode` and `autoMode` also work on `session/load` and `session/resume`): `rules`, `systemPromptOverride`, `agentProfile`, `yoloMode`, `autoMode`, `pluginDirs`, and `x.ai/hooks` (client-registered hooks). On the daemon route, `agentProfile` supports a user or bundled agent name for its prompt and hooks, does not apply its `mcpServers` or `model`, and does not pass the agent's hooks to `Task` subagents (`15-agent-mode.md`).

Grok extension methods live under `x.ai/*` (discoverable from `initialize`, non-exhaustive):

| Category | Methods and notifications |
| --- | --- |
| Workspace and terminal | `x.ai/fs/*`, `x.ai/git/*`, `x.ai/git/worktree/*`, `x.ai/search/*`, `x.ai/terminal/*` |
| Session and conversation | `x.ai/session/fork`, `x.ai/session/resolve_local_for_worktree_resume`, `x.ai/prompt_history`, `x.ai/rewind/*`, `x.ai/compact_conversation`, `x.ai/btw` |
| Auth and billing | `x.ai/auth/*`, `x.ai/billing` (account credit usage and billing period) |
| Client-registered hooks | `x.ai/hooks/run` (awaited gate callback), `x.ai/hooks/event` (passive notification) |
| Server-to-client notifications | `x.ai/session/update`, `x.ai/session_notification`, `x.ai/fs_notify`, `x.ai/fs/index`, `x.ai/fs/index/delta`, `x.ai/search/fuzzy/status`, `x.ai/git/worktree/status` |

## MCP servers, skills, rules, and compatibility

### Configuration layers and harness compatibility

Config layers merge from lowest to highest priority as follows (`05-configuration.md`, `26-config-reference.md`):

1. Compiled defaults.
2. `/etc/grok/managed_config.toml`, then `$GROK_HOME/managed_config.toml` (fleet defaults that user `config.toml` can override, except `/etc/grok/managed_config.toml` hooks remain enforced).
3. `$GROK_HOME/config.toml` (user settings).
4. Project `.grok/config.toml` (repo root down to cwd): only `[mcp_servers]`, `[plugins]`, `[permission]`, `[env]`, and `[mcp] max_output_bytes`.
5. `GROK_CONFIG` (inline JSON) or `GROK_CONFIG_PATH` (JSON/TOML file) allowlisted overlay (`models`, `features`, narrowed `toolset`, `shell_environment_policy` filters).
6. `$GROK_HOME/requirements.toml`, then `/etc/grok/requirements.toml`, then macOS MDM `ai.x.grok` (admin layer).
7. `GROK_*` environment variables.
8. CLI flags.

Keys marked `pin` in `requirements.toml` or MDM override every layer above them, including environment variables and CLI flags (`26-config-reference.md`).

Vendor compatibility cells under `[compat.claude]` and `[compat.cursor]` default to `true` (`05-configuration.md`, 2.0.6 `grok inspect --json`). Environment variables override `config.toml`:

| Vendor | Cells | Environment overrides | Notes |
| --- | --- | --- | --- |
| `claude` | `skills`, `rules`, `agents`, `mcps`, `hooks`, `sessions` | `GROK_CLAUDE_{SKILLS,RULES,AGENTS,MCPS,HOOKS}_ENABLED` | Scans `~/.claude/`, `<dir>/.claude/`, `~/.claude.json`. `sessions` is staged with no scanner |
| `cursor` | `skills`, `rules`, `agents`, `mcps`, `hooks`, `sessions` | `GROK_CURSOR_{SKILLS,RULES,AGENTS,MCPS,HOOKS}_ENABLED` | Scans `~/.cursor/`, `<dir>/.cursor/`, `.cursorrules`. `sessions` is staged with no scanner |
| `codex` | `skills`, `rules`, `agents`, `mcps`, `hooks`, `sessions` | none documented | Reserved and inert in 2.0.6 (`05-configuration.md`). `grok inspect --json` emits only `codex.sessions` (`enabled: true`) |

### MCP servers

MCP servers live under `[mcp_servers.<name>]` in `$GROK_HOME/config.toml` and project `.grok/config.toml`, with transports `stdio` (`command`, `args`, `env`), `http` (`url`, `headers`), and `sse` (`url`, `headers`). Compatibility sources merge in priority order: `config.toml` > `~/.claude.json` > `~/.cursor/mcp.json` and `<project>/.cursor/mcp.json` > project `.mcp.json` (`07-mcp-servers.md`). Same-named project definitions replace user definitions whole unless pinned by `requirements.toml`/MDM. In 2.0.7 TUI probes, the daemon scrubs stdio MCP child environments to `HOME` and `PATH` only (dropping `GROK_HOME` and custom launch variables); explicit `env` entries using `${VAR:-}` expand from the launching environment and pass empty strings when unset.

- CLI management: `grok mcp list [--json]`, `add [-t stdio|http|sse] [-s user|project] [-e KEY=val] [-H 'Name: Val'] <NAME> [CMD_OR_URL] [-- ARGS...]`, `remove`, `enable`, `disable`, `list-tools`, `login`, `doctor [--json]`.
- Tool naming: qualified as `server__tool` (max 256 chars, server starts with ASCII letter or `_` and cannot end with `_`, tool chars `[A-Za-z0-9_-]`), invoked by the model through `search_tool` and `use_tool`. On the daemon route, JavaScript workflow `Execute` cells can also call MCP tools through `host.mcp`.
- Timeouts and caps: default startup timeout 30 s (`MCP_TIMEOUT` ms or `GROK_MCP_STARTUP_TIMEOUT_SECS` s), default tool timeout 6,000 s, inline result cap 20,000 bytes (`[mcp] max_output_bytes`, `GROK_MAX_MCP_OUTPUT_BYTES`, or `MAX_MCP_OUTPUT_BYTES`).
- Auth: OAuth tokens save to `$GROK_HOME/mcp_credentials.json` (`0600`) with configurable loopback `oauth.{clientId,clientSecretEnvVar,scopes,callbackPort,redirectHost}`. Remote servers also support `bearer_token_file` (re-read per request, max 16 KiB) and `headers_helper` (10 s timeout, JSON object stdout, blocked under MCP org policy or Linux restricted-network sandboxes).
- Runtime reload: on the daemon route, changes made via `grok mcp` or `/mcps` apply when a session restarts (`07-mcp-servers.md`).

### Skills, commands, and project rules

Grok discovers skills (`skills/**/SKILL.md`) and slash commands (`commands/*.md`, non-recursive) from `.grok/`, `.agents/`, `.claude/`, and `.cursor/` in priority order: launch cwd > parent directories up to repo root > home directory, plus `[skills] paths`, managed server skills, bundled skills (`$GROK_HOME/bundled/skills/`), and enabled plugins (`08-skills.md`). Skill discovery ignores `.gitignore`, and project roots require folder trust. Within one directory, `skills/` beats `commands/`. Collisions with built-in commands stay invocable under qualified names (`local:`, `repo:`, `user:`, `bundled:`, or `<plugin>:`). On the daemon route, `$ARGUMENTS` and `$N` skill placeholders work, while other shell-route placeholders (`${SKILL_DIR}`, `${SESSION_ID}`) are not guaranteed.

Home rules (`$GROK_HOME/rules/*.md`, `~/.claude/rules/`, `~/.cursor/rules/`, `[paths] extra_rule_dirs`) load regardless of folder trust. Project instructions require folder trust at startup and load from repo root down to cwd (`Agents.md`, `Claude.md`, `CLAUDE.md`, `CLAUDE.local.md`, `AGENT.md`, `AGENTS.md`, plus `<dir>/.grok/rules/*.md`, compat rules, and repo-root `.cursorrules`). Deeper files appear later and win on conflict (`12-project-rules.md`).

## TUI keybindings and slash commands

### Terminal control keys

Keybindings verified against `03-keyboard-shortcuts.md` and `01-getting-started.md`:

| Key | Context | Effect |
| --- | --- | --- |
| `Enter` | Prompt focused (idle) | Send prompt |
| `Enter` | Prompt focused (turn running) | With draft: queue follow-up (or steer if `[ui] follow_up_behavior = "steer"`, or deliver immediately if agent is blocked waiting). On empty composer: send top queued item immediately |
| `Ctrl+Enter` / `Ctrl+I` | Prompt focused (turn running) | Send-now (cancels current turn while keeping background tasks/subagents and sends draft, action `interject_prompt`, called cancel-and-send in `10-hooks.md`). On terminals that strip `Ctrl+Enter` and map `Ctrl+I` to `Tab`, use `Enter Enter`. Apple Terminal uses `Ctrl+O`, VS Code family uses `Ctrl+L` (`\x0c`) |
| `Ctrl+C` | Turn running | First press with a non-empty draft clears the draft and keeps the turn. Second press (or press on an empty prompt) cancels the turn (shows a continue/stop panel when subagents are running). On an empty idle prompt, double-press quits |
| `Esc` | Turn running | Never cancels a turn (shows a reminder to press `Ctrl+C`). Exception: cancels an in-flight `/btw` aside. Idle double-`Esc` within 800 ms clears a draft or opens rewind on an empty prompt |
| `Shift+Tab` | Prompt focused | Cycle permission mode: Normal (ask) -> Plan -> Auto-review (when enabled) -> Always-approve |
| `Shift+Enter`, `Alt+Enter`, `\` + `Enter` | Prompt focused | Insert newline (`Ctrl+M` toggles multiline mode where `Enter` inserts a newline) |
| `Ctrl+Q` / `Ctrl+D` | Global | Double-press within 1,000 ms quits (3 s notice while workflows run, VS Code family uses `Ctrl+D` only) |

On the daemon route, `[features] keybindings = true` enables custom bindings in `$GROK_HOME/keybindings.toml`, but `send_prompt`, `cancel_turn`, `quit`, `interject_prompt`, and `cycle_mode` cannot be rebound (`03-keyboard-shortcuts.md`).

### Key slash commands

Slash commands verified against `04-slash-commands.md` and 2.0.15 `04-slash-commands.md`:

| Command | Effect |
| --- | --- |
| `/new` (alias `/clear`) | Start a fresh session and clear current context |
| `/resume [id-or-title]` | Open session picker or resume a unique match directly |
| `/fork [--worktree\|--no-worktree] [directive]` | Branch current session into a new peer session retaining history, model, and effort |
| `/rewind` (alias `/undo`) | Roll back conversation history to an earlier prompt (files on disk stay as-is) |
| `/compact` | Compress conversation history |
| `/rename <title>` (alias `/title`) | Pin a manual title (`/rename --auto` re-enables auto-titling) |
| `/quit` (alias `/exit`), `/delete`, `/home` | Quit TUI, permanently delete current session (with confirmation), or return to welcome screen |
| `/model <name>` (alias `/m`), `/effort`, `/context-window` | Switch model, reasoning effort, or context window size. Agents exposing serving-tier settings accept `name[setting=value]` (such as `grok-4.7[fast=true]`, `grok-4.7[fast=false]`) and flat variant IDs (such as `grok-4.7-high-fast`) via `/model` and `-m` (2.0.15 `04-slash-commands.md`) |
| `/always-approve`, `/auto-review`, `/plan [desc]` | Toggle permission modes or enter plan mode |
| `/hooks`, `/hooks-trust`, `/hooks-untrust`, `/mcps` (`/connectors`), `/skills` | Manage extensions, folder trust, MCP servers, and skills |
| `/usage` (alias `/cost`), `/login`, `/logout`, `/privacy`, `/btw` | Billing and session totals, re-authentication, data-retention settings, and ephemeral side questions (see [Event catalog](#event-catalog) and [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite)) |

Grok 2.0.15 exposes no separate hookless `/review` slash command that settles a turn without hooks (2.0.15 `04-slash-commands.md`).

## Documentation drift and upstream scope

Observed disagreements between the extracted 2.0.6 user guide and the 2.0.6 and 2.0.7 unified runtime:

| Topic | Extracted user guide | Observed 2.0.6 and 2.0.7 unified runtime |
| --- | --- | --- |
| Session storage | `17-sessions.md` documents the legacy 1.0.x `~/.grok/sessions/<encoded-cwd>/<id>/{summary.json,updates.jsonl,signals.json}` tree | The unified daemon writes `$GROK_HOME/agent-host/sessions/<id>/{meta.json,usage.json,session.sqlite,grok-*}` and transcripts at `$GROK_HOME/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl` |
| Sandbox write paths | `18-sandbox.md` names `~/.grok/sessions` alongside `~/.grok/daemon/run/strict` and `minimal` | `grok agent-host run --help` pins the daemon socket and blob/session store to `$GROK_HOME/daemon/run/<profile>` for `strict` and custom profiles |
| `--add-dir` | `grok help` and `14-headless-mode.md` list `--add-dir` as conditional | The unified daemon rejects `--add-dir` with `Invalid params: "additionalDirectories is not supported: a session works only in its cwd"` |
| `/hooks` modal trust | `10-hooks.md` line 892 mentions a modal Trust action while `04-slash-commands.md` says the modal does not grant trust | No Trust action exists in the `/hooks` modal. Grant trust via `--trust`, `/hooks-trust`, or the startup prompt |
| Hook default timeouts | `10-hooks.md` states both "Every other event keeps the 5-second default" and specific defaults of 30 s (`UserPromptSubmit`), 600 s (`PostToolUseFailure`), and 1.5 s (`SessionEnd`) | Specific per-event defaults apply |
| Headless `streaming-json` SIGINT | `14-headless-mode.md` states both an `error` closing line and an `end` line with `stopReason: "cancelled"` on SIGINT/SIGTERM | Treat either terminal record as cancellation |
| Project `.grok/config.toml` allowlist | `05-configuration.md` omits `[mcp] max_output_bytes` in one paragraph and includes it in another, and `12-project-rules.md` omits `[env]` and `[mcp] max_output_bytes` | `26-config-reference.md` lists the combined five sections: `[mcp_servers]`, `[plugins]`, `[permission]`, `[env]`, `[mcp] max_output_bytes` |
| `[compat.codex]` | `26-config-reference.md` describes Codex hooks/skills as scanning when present | `05-configuration.md` states Codex cells are reserved and inert, and `grok inspect --json` emits only `codex.sessions` |
| Shared leader socket | `grok help` and `--leader-socket` describe `~/.grok/leader.sock` as the default | `grok agent leader` listens at `$GROK_HOME/agent-host/daemon.sock` and `$GROK_HOME/agent-host/daemon.sock.leader.sock`; explicit `--leader-socket <PATH>` listens beside `<PATH>` at `<PATH>.daemon` (2.0.6 capture) |
| `--max-turns` in TUI | `grok help` and `14-headless-mode.md` say `--max-turns` is ignored with a warning in TUI | In 2.0.7 TUI probes, `--max-turns` is dropped silently with no screen, stderr, or `logs/unified.jsonl` warning; headless `-p` enforces it (`stopReason: max_turn_requests`) |
| `--allow` shell prefixes and wrappers | `22-permissions-and-safety.md` says prefix rules have no word boundary and peel `VAR=val` / `env` / `cd` wrappers | In 2.0.7 probes, `--allow` prefixes (`Bash(prefix:*)`) are word-bounded and do not peel `VAR=val`, `env`, `cd ... &&`, pipes, or absolute binary paths; `--deny` prefixes remain raw (non-word-bounded) and peel `VAR=val`, `env`, and `cd ... &&` |
| `--disallowed-tools` aliases | Listed beside `--tools` without distinguishing alias acceptance | In 2.0.7 probes, `--tools` accepts Claude aliases (`Bash`, `Edit`) and drops the whole allowlist on any unknown name, while `--disallowed-tools` accepts Grok native names only and silently ignores Claude aliases |
| Stdio MCP child environment | `07-mcp-servers.md` documents `env` overrides without noting a base scrub | In 2.0.7 TUI probes, the daemon scrubs stdio MCP child environments to `HOME` and `PATH`; extra launch variables reach the child only through explicit `env` `${VAR:-}` expansion |

Observed disagreements between the extracted 2.0.15 user guide and the 2.0.15 unified daemon runtime (2.0.15 capture):

| Topic | Extracted 2.0.15 user guide | Observed 2.0.15 unified runtime |
| --- | --- | --- |
| Status-line mid-turn cadence | `25-status-line.md` says the daemon route does not refresh continuously during a running turn | Interactive daemon-route sessions re-invoke the statusline command with `"trigger": "state"` payloads throughout an active turn (including while waiting on a permission prompt or running `/compact`) at the 300 ms debounce floor plus script runtime, stopping once idle. Payloads are not identical across a turn: `session_name` and `cost.total_duration_ms` update mid-turn, `context_tokens` changed only in the push just before `Stop` in a three-call tool turn, and `context_tokens` changed twice before `Stop` in a subagent turn |
| Status-line `context_tokens` and `/compact` | `25-status-line.md` describes `context_tokens` as active input tokens that drop after compaction | Single-call turns report `inputTokens + outputTokens` (`usage.json` `totalTokens`), and `auto_compact_threshold_percent` is omitted across daemon-route frames. `/compact` on a one-turn session leaves `context_tokens` as it was until exit, which neither confirms nor contradicts the documented drop |
| Status-line `prompt_id` | `25-status-line.md` describes `prompt_id` as the active turn's prompt ID | Status-line `prompt_id` is a TUI-local UUID distinct from hook `promptId` and `usage.json` `turns[].turnId` |
| `/compact` transcript records | Legacy notes described `/compact` as appending no transcript record | By `SessionEnd` after `/compact`, the transcript grows by two `user` rows (an `<available_subagent_types>` compaction summary row and a replayed `<user_query>` row) with no `compact_boundary` or `postTokens` field |
| Edit and plan-approval notifications | `10-hooks.md` notes shell-route inline `permission_prompt` chains for diff review and plan approval | On the daemon route, `StrReplace` prompts send `Notification` (`permission_prompt`, `message: "Tool permission requested"`), never `"Diff review requested"`, and plan approval (`CreatePlan` followed by `Stop` `end_turn`) sends zero `Notification` hooks |
| Child permission notifications and `permissionMode` | `10-hooks.md` scopes child events with `subagentType` and `subagentId` | Child tool permission prompts fire `Notification` on the parent's `sessionId` and `promptId` without `subagentType` or `subagentId`, and child hooks report `permissionMode: "default"` even under parent `--permission-mode auto` |
| `StopCancelled.cancelTrigger` | `10-hooks.md` lists `cancelTrigger` (such as `ctrl_c` for the bundled pager) | Interactive `Ctrl+C` (`reason: "user_interrupt"`) and root/child tool-permission declines (`reason: "permission_rejected"`) omit `cancelTrigger` |
| Hosted auto-compaction settings | `26-config-reference.md` exposes `[session] auto_compact_threshold_percent` and per-model `context_window` | Setting low `auto_compact_threshold_percent` or `context_window` overrides on `grok-4.6` did not trigger `PreCompact` on the hosted daemon route |
| Auto-wake `UserPromptSubmit` | `10-hooks.md` lists auto-wake turns (task/subagent completions, scheduler fires) as observe-only `UserPromptSubmit` hooks | Background-shell and background-subagent wake turns emit `Stop` (`reason: "end_turn"`) with a new `promptId` and no preceding `UserPromptSubmit` (2.0.15 capture: `background_shells.json`, `parent_parked_child.json`) |

## Element sources

Mapping from each catalog observation element applicable to Grok to the upstream surface section in this page (or `no upstream surface` with a cited source where Grok Build 2.0.15 exposes no such surface) and its check scenario when observed in the support report, `untested: <category>` when anchored and checked but unobserved, or empty for `no upstream surface` rows and elements without a catalog check ([Element sources](../../contributing/agent-adapters.md#element-sources)).

| Element | Upstream surface | Scenario |
| --- | --- | --- |
| `state.card_before_first_prompt` | [Event catalog](#event-catalog), [Unified session storage](#unified-session-storage), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite) | `session_startup` |
| `state.hand_started_session` | [Executable, architecture, and launch modes](#executable-architecture-and-launch-modes), [Unified session storage](#unified-session-storage), [Event catalog](#event-catalog) | |
| `state.resumed_session_attaches` | [Top-level CLI flags](#top-level-cli-flags), [Event catalog](#event-catalog), [Execution and daemon-route behavior](#execution-and-daemon-route-behavior), [Unified session storage](#unified-session-storage) | `resume_session` |
| `state.daemon_session_tracked` | [Executable, architecture, and launch modes](#executable-architecture-and-launch-modes), [Agent Client Protocol (ACP)](#agent-client-protocol-acp), [Unified session storage](#unified-session-storage) | |
| `state.turn_starts` | [Common input envelope](#common-input-envelope), [Event catalog](#event-catalog), [Stdin JSON payload](#stdin-json-payload) | `turn_starts` |
| `state.prompt_shown` | [Common input envelope](#common-input-envelope), [Event catalog](#event-catalog) | `turn_starts` |
| `state.mid_turn_description_updates` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Terminal control keys](#terminal-control-keys) | `mid_turn_steer` |
| `state.turn_ends` | [Common input envelope](#common-input-envelope), [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Stdin JSON payload](#stdin-json-payload) | `turn_ends` |
| `state.turn_error_label` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Stdin JSON payload](#stdin-json-payload) | untested: no trigger (no free non-rate-limit trigger) |
| `state.turn_limit_outcome` | [Top-level CLI flags](#top-level-cli-flags), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Headless structured output](#headless-structured-output) | untested: no trigger (headless-only) |
| `state.denial_vs_interrupt` | [Common input envelope](#common-input-envelope), [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Stdin JSON payload](#stdin-json-payload) | untested: not captured |
| `state.pre_tool_activity` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts) | untested: not captured |
| `state.current_tool` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names) | untested: reader gap (PreToolUse is not installed) |
| `state.tool_call_counted` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names) | `tool_progress` |
| `state.tool_loop_warning` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names) | untested: reader gap |
| `state.tool_effect_phase` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names) | `tool_progress` |
| `state.manual_compact_starts` | [Event catalog](#event-catalog), [Key slash commands](#key-slash-commands) | `manual_compact` |
| `state.compaction_finishes` | [Event catalog](#event-catalog), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts) | `manual_compact` |
| `state.clean_session_exit` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Execution and daemon-route behavior](#execution-and-daemon-route-behavior) | `clean_exit` |
| `state.closed_daemon_reaped` | [Executable, architecture, and launch modes](#executable-architecture-and-launch-modes), [Agent Client Protocol (ACP)](#agent-client-protocol-acp), [Event catalog](#event-catalog) | |
| `state.hookless_turn_error` | no upstream surface ([Turn-end reports and notifications](#turn-end-reports-and-notifications), [Stdin JSON payload](#stdin-json-payload), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts)) | |
| `state.no_request_alert` | no upstream surface ([Event catalog](#event-catalog), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts)) | |
| `state.follows_fresh_clear` | [Event catalog](#event-catalog), [Execution and daemon-route behavior](#execution-and-daemon-route-behavior), [Key slash commands](#key-slash-commands) | `fresh_clear` |
| `state.follows_same_pane_fork` | [Event catalog](#event-catalog), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [Key slash commands](#key-slash-commands) | `same_pane_fork` |
| `state.follows_compact_rotation` | no upstream surface ([Unified session storage](#unified-session-storage), [Event catalog](#event-catalog)) | |
| `state.rewind_updates_card` | [Execution and daemon-route behavior](#execution-and-daemon-route-behavior), [Stdin JSON payload](#stdin-json-payload), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts), [Key slash commands](#key-slash-commands) | `conversation_rewind` |
| `state.model_live_switches` | [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [Stdin JSON payload](#stdin-json-payload), [Key slash commands](#key-slash-commands) | `model_switch` |
| `state.reasoning_effort` | [Top-level CLI flags](#top-level-cli-flags), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [Stdin JSON payload](#stdin-json-payload) | `turn_ends` |
| `state.thinking_label` | [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite) | untested: not captured |
| `state.fast_mode_live` | [Key slash commands](#key-slash-commands), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite) | untested: not captured |
| `state.session_title_description` | [`meta.json`](#metajson), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [Execution and daemon-route behavior](#execution-and-daemon-route-behavior), [Stdin JSON payload](#stdin-json-payload), [Key slash commands](#key-slash-commands) | `session_title` |
| `state.usage_limit_pauses` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `usage_limit_pause` |
| `state.overload_pauses` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: no trigger |
| `state.late_tool_ignored` | no upstream surface ([Common input envelope](#common-input-envelope), [Event catalog](#event-catalog)) | |
| `state.editing_phase` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names) | `tool_progress` |
| `state.non_edit_progress` | [Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names) | `tool_progress` |
| `state.hookless_review_settles` | no upstream surface ([Turn-end reports and notifications](#turn-end-reports-and-notifications), [Key slash commands](#key-slash-commands)) | |
| `state.manual_compact_releases` | [Event catalog](#event-catalog), [Key slash commands](#key-slash-commands) | untested: not captured |
| `state.safety_outage_pauses` | no upstream surface ([Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `state.side_question_isolated` | [Event catalog](#event-catalog), [`meta.json`](#metajson), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [Key slash commands](#key-slash-commands) | untested: not captured |
| `state.live_permission_mode` | `permissionMode` ([Common input envelope](#common-input-envelope)) | `turn_ends` |
| `state.session_end_reason` | `SessionEnd` `reason` ([Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications)) | `clean_exit` |
| `state.request_retry` | no upstream surface (interactive hooks emit no retry event; `retry/starting` appears only on headless `stream-json`: [Event catalog](#event-catalog), [Headless structured output](#headless-structured-output)) | |
| `live_figures.context_fill` | [Stdin JSON payload](#stdin-json-payload), [Execution and daemon-route behavior](#execution-and-daemon-route-behavior) | `context_fill` |
| `live_figures.context_window_size` | [Stdin JSON payload](#stdin-json-payload), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite) | `context_fill` |
| `live_figures.compaction_point_scale` | [Stdin JSON payload](#stdin-json-payload) | untested: not captured |
| `live_figures.post_compaction_estimate` | no upstream surface ([Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts), [Stdin JSON payload](#stdin-json-payload)) | |
| `live_figures.latest_fresh_input` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `live_figures.latest_output_tokens` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `live_figures.latest_cache_read` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `live_figures.latest_cache_write` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `live_figures.session_token_totals` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Stdin JSON payload](#stdin-json-payload) | `context_fill` |
| `live_figures.session_cache_hit` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Stdin JSON payload](#stdin-json-payload) | `context_fill` |
| `live_figures.prompt_cache_countdown` | no upstream surface ([Stdin JSON payload](#stdin-json-payload), [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id)) | |
| `live_figures.session_elapsed_times` | [Stdin JSON payload](#stdin-json-payload) | untested: not captured |
| `live_figures.session_lines_changed` | no upstream surface ([Stdin JSON payload](#stdin-json-payload)) | |
| `live_figures.live_session_cost` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Stdin JSON payload](#stdin-json-payload) | `context_fill` |
| `live_figures.default_window_fill` | no upstream surface ([Stdin JSON payload](#stdin-json-payload), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite)) | |
| `history.details_effort_tokens` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts) | `context_fill` |
| `history.replay_finds_transcript` | [Unified session storage](#unified-session-storage), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts), [Common input envelope](#common-input-envelope) | `context_fill` |
| `history.replay_readable_messages` | [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts) | `tool_progress` |
| `history.stats_outside_rimz` | [Unified session storage](#unified-session-storage), [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | `outside_rimz_spend` |
| `history.spend_project_origin` | [`meta.json`](#metajson), [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | `spend_project_origin` |
| `history.historical_input_output` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | `context_fill` |
| `history.historical_cache_reads` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | `context_fill` |
| `history.historical_cache_writes` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `history.model_spend_dollars` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | `context_fill` |
| `history.fast_mode_pricing` | [Key slash commands](#key-slash-commands), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `history.spend_dedup` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite) | untested: not captured |
| `history.subagent_historical_spend` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Directory layout under `$GROK_HOME/agent-host/`](#directory-layout-under-grokhomeagent-host) | untested: not captured |
| `history.stats_tool_counts` | [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts), [Matchers and tool names](#matchers-and-tool-names) | untested: not captured |
| `history.model_tokens_per_sec` | no upstream surface ([`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts)) | |
| `account.provider_login_id` | [Credential store (`auth.json`) and precedence](#credential-store-authjson-and-precedence), [`grok whoami --format json`](#grok-whoami---format-json) | `account_status` |
| `account.subscription_plan` | [`grok usage --json`](#grok-usage---json) | `account_status` |
| `account.billing_mode` | [Credential store (`auth.json`) and precedence](#credential-store-authjson-and-precedence), [`grok usage --json`](#grok-usage---json) | `billing_mode` |
| `account.signed_out_status` | [Credential store (`auth.json`) and precedence](#credential-store-authjson-and-precedence), [`grok usage --json`](#grok-usage---json), [`grok whoami --format json`](#grok-whoami---format-json) | `signed_out` |
| `account.five_hour_window` | no upstream surface ([`grok usage --json`](#grok-usage---json), [Stdin JSON payload](#stdin-json-payload)) | |
| `account.weekly_window` | [`grok usage --json`](#grok-usage---json) | untested: reader gap |
| `account.other_duration_windows` | [`grok usage --json`](#grok-usage---json) | untested: reader gap |
| `account.model_sub_limit` | no upstream surface ([`grok usage --json`](#grok-usage---json), [Stdin JSON payload](#stdin-json-payload)) | |
| `account.extra_credits` | [`grok usage --json`](#grok-usage---json) | untested: reader gap |
| `account.gateway_spend_limit` | no upstream surface ([`grok usage --json`](#grok-usage---json), [Stdin JSON payload](#stdin-json-payload)) | |
| `account.weekly_allowance_size` | no upstream surface ([`grok usage --json`](#grok-usage---json)) | |
| `account.lapsed_subscription` | no upstream surface: 2.0.15 `grok usage --json` defines no lapsed, expired, or cancelled status or field ([`agent-host-2.0.15-linux-x86_64`](https://x.ai/cli/unified/agent-host-2.0.15-linux-x86_64), [`grok usage --json`](#grok-usage---json)) | |
| `account.credential_change_isolation` | [Credential store (`auth.json`) and precedence](#credential-store-authjson-and-precedence), [`grok usage --json`](#grok-usage---json) | `credential_switch` |
| `asks.waiting_clears` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.permission_waiting` | [Common input envelope](#common-input-envelope), [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `permission_waiting` |
| `asks.shell_permission_listed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts) | `permission_waiting` |
| `asks.edit_permission_listed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Permission modes and rules](#permission-modes-and-rules) | `edit_permission` |
| `asks.network_permission_listed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Permission modes and rules](#permission-modes-and-rules) | `network_permission` |
| `asks.auto_review_settles` | no upstream surface ([Permission modes and rules](#permission-modes-and-rules), [Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `asks.plan_approval_waiting` | [Matchers and tool names](#matchers-and-tool-names), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Permission modes and rules](#permission-modes-and-rules) | untested: not captured |
| `asks.question_waiting` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `question_waiting` |
| `asks.question_context_shown` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.question_options_shown` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.multi_select_marked` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.extra_questions_count` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.queued_questions_listed` | no upstream surface ([Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `asks.plain_reply_not_ask` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `turn_ends` |
| `asks.unrelated_tool_keeps_ask` | [Common input envelope](#common-input-envelope), [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `unrelated_tool_wait` |
| `asks.pane_answers_recorded` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.error_retires_ask` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: no trigger |
| `asks.parked_keeps_ask` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.resume_clears_stale_ask` | [Top-level CLI flags](#top-level-cli-flags), [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `resume_clears_ask` |
| `asks.child_permission_attributed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.child_question_ask_id` | no upstream surface ([Event catalog](#event-catalog), [Matchers and tool names](#matchers-and-tool-names)) | |
| `asks.untrusted_folder_guidance` | [Discovery, compatibility, and folder trust](#discovery-compatibility-and-folder-trust), [Folder trust (`trusted_folders.toml`)](#folder-trust-trustedfolderstoml) | `untrusted_folder` |
| `asks.hook_trust_consent` | no upstream surface ([Discovery, compatibility, and folder trust](#discovery-compatibility-and-folder-trust), [Folder trust (`trusted_folders.toml`)](#folder-trust-trustedfolderstoml)) | |
| `asks.detail_free_question_waits` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `asks.permission_tool` | no upstream surface (`Notification` `permission_prompt` carries only a generic `message` without `tool_name` or `tool_input`: [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `asks.plan_body` | no upstream surface (`Notification` `permission_prompt` carries only `"Plan approval requested"` without a plan-body payload: [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `subagents.child_appears_at_start` | [Event catalog](#event-catalog), [Common input envelope](#common-input-envelope) | `native_subagent` |
| `subagents.child_settles_on_stop` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `native_subagent` |
| `subagents.interrupted_child_stops` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `subagents.child_name_or_type` | [Event catalog](#event-catalog), [Common input envelope](#common-input-envelope) | `native_subagent` |
| `subagents.child_task_description` | [Event catalog](#event-catalog) | untested: not captured |
| `subagents.child_model` | [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite), [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `subagents.child_effort` | [Sidecar files and `session.sqlite`](#sidecar-files-and-sessionsqlite) | untested: not captured |
| `subagents.child_own_tokens` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Directory layout under `$GROK_HOME/agent-host/`](#directory-layout-under-grokhomeagent-host) | untested: not captured |
| `subagents.child_lifecycle_states` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | untested: not captured |
| `subagents.child_stop_outcome` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `child_stop_outcome` |
| `subagents.child_tool_credit` | [Event catalog](#event-catalog), [Common input envelope](#common-input-envelope) | `native_subagent` |
| `subagents.child_compacting_isolated` | [Event catalog](#event-catalog) | untested: no trigger |
| `subagents.replayed_turn_deduped` | no upstream surface ([`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Transcripts (`agent-transcripts`)](#transcripts-agent-transcripts)) | |
| `subagents.child_dollar_cost` | [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id), [Directory layout under `$GROK_HOME/agent-host/`](#directory-layout-under-grokhomeagent-host) | untested: not captured |
| `subagents.parent_parked_on_child` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `parent_parked_child` |
| `subagents.parked_parent_settles` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `parent_parked_child` |
| `subagents.background_shells_listed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `background_shells` |
| `subagents.background_shell_removed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `background_shells` |
| `subagents.background_script_shown` | no upstream surface ([Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `subagents.heading_count_and_cost` | [Event catalog](#event-catalog), [`usage.json` and `grok usage <session-id>`](#usagejson-and-grok-usage-session-id) | untested: not captured |
| `subagents.child_compaction_count` | [Event catalog](#event-catalog) | untested: no trigger |
| `subagents.child_clears_parent_wait` | no upstream surface ([Common input envelope](#common-input-envelope), [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications)) | |
| `subagents.child_reported_outcome` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications) | `interrupted_subagent` |
| `control.interrupt_confirmed` | [Event catalog](#event-catalog), [Turn-end reports and notifications](#turn-end-reports-and-notifications), [Terminal control keys](#terminal-control-keys) | `denial_vs_interrupt` |

This page describes upstream interfaces only. RimZ's installation, adapter mappings, and unsupported surfaces belong in [adapter_grok.md](../../internals/agents/adapter_grok.md).
