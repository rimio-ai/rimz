# DeepSeek Harness (`dsh-tui` and `dsh`) reference

Upstream protocol reference for DeepSeek Harness (`@deepseek-ai/dsh`) and its interactive terminal front end (`@deepseek-harness-tui/dsh-tui`). This page records what upstream ships and makes no claims about what RimZ supports.

| Field | Value |
| --- | --- |
| Upstream repositories | [deepseek-ai/deepseek-harness](https://github.com/deepseek-ai/deepseek-harness) (`@deepseek-ai/dsh`, MIT, `apps/cli`) and [ccch1mneyyy/dsh-TUI](https://github.com/ccch1mneyyy/dsh-TUI) (`@deepseek-harness-tui/dsh-tui`, MIT) |
| Refreshed against | `@deepseek-ai/dsh` `0.2.2-rc.5` and `@deepseek-harness-tui/dsh-tui` `0.20.2` (probed `2026-12-02`, Linux, Node.js `v26.12.1`) |
| Installed source read | Compiled ESM modules, `.d.ts` declarations, and YAML bundle patches under `~/.local/lib/node_modules/@deepseek-ai/dsh/` and `~/.dsh/profiles/dsh-tui/node_modules/@deepseek-harness-tui/dsh-tui/` |
| Live isolated probes (`2026-12-02`) | Interactive `dsh-tui` `0.20.2` on `dsh` `0.2.2-rc.5` under a throwaway `HOME` and `DSH_HOME` in a private tmux server with `pipe-pane` capture and a `cordis.patch.yml` observer plugin, covering `approval/request` waterfall pass-through, `ask_user_question` (`user-questions/request` and OSC 7501 `blocked:kind=question`), in-process subagent spawning, `/compact` (with and without arguments), `dsh-tui --resume <id>`, and Linux `pane_current_command` vs `/proc/<pid>/comm` |
| Bundled upstream docs | `@deepseek-ai/dsh/docs/` (`agent-lifecycle.md`, `tool-execution-pipeline.md`, `tool-catalog.md`, `config-catalog.md`, `persistence-catalog.md`). Where upstream docs and installed code or live probes disagree, this page follows the code and wire output and records the drift. |

## Architecture and binaries

DeepSeek Harness splits into two npm packages built on [Cordis](https://github.com/shigma/cordis) (`@deepseek-ai/cordis`), an inversion-of-control plugin and event framework. A DSH profile is a directory under `$DSH_HOME/profiles/<name>/` whose plugins are assembled at startup from YAML patch layers (profile composition). Most profiles build on `@deepseek-ai/dsh-base`, the shared core bundle that mounts sessions, persistence, LLM providers, sandboxing, permissions, compaction, instructions, skills, MCP, and baseline tools.

- `@deepseek-ai/dsh` (`0.2.2-rc.5`, Node `>=24.9.0`, binary `dsh`): the Cordis runtime, `dsh-base` bundle, session persistence store, LLM provider adapters, tool runtime, sandbox layer, approval and question services, subagent manager, and one-shot `headless` profile.
- `@deepseek-harness-tui/dsh-tui` (`0.20.2`, Node `^22.19 || >=24`, binaries `dsh-tui` and `dst`): the interactive React/Ink terminal front end installed into `$DSH_HOME/profiles/dsh-tui/` alongside a global delegating launcher.

### Launch delegation and process identity

Launching `dsh-tui` (or its alias `dst`) runs a launcher chain (`bin/dsh-tui.js`, `lib/types/dsh-adapter/host-entry.js`):

1. The global `dsh-tui` launcher on `PATH` checks whether the profile copy exists at `$DSH_HOME/profiles/dsh-tui/node_modules/@deepseek-harness-tui/dsh-tui/bin/dsh-tui.js`. If the profile is missing or uninitialized, the launcher installs it in place (`bootstrapProfile()`) before spawning the profile copy. Setting `DSH_TUI_NO_DELEGATE=1` skips delegation and runs the launcher copy directly.
2. By default, the profile launcher spawns `lib/types/dsh-adapter/host-entry.js`. That process loads the DSH profile composition in-process without invoking the `dsh` CLI binary.
3. If `DSH_TUI_HOST_ENTRY=0` is set, if a leading DSH host flag is passed, or if `host-entry.js` fails to boot, the profile launcher spawns `dsh --profile dsh-tui` instead.

Process naming differs by launch path:

- Both launcher processes (`bin/dsh-tui.js:43-49`, inline `writeFileSync('/proc/self/comm', 'dsh-tui')`) and `host-entry.js` (`lib/types/utils/processName.js`) set Linux `/proc/self/comm` to `dsh-tui`.
- The `dsh --profile dsh-tui` fallback process never calls `processName.js` or writes `/proc/self/comm`.
- Even when `/proc/<pid>/comm` is `dsh-tui`, Linux tmux `pane_current_command` still reports `node` because Node.js hosts the process (verified live on `2026-12-02` by writing `dsh-tui` to `/proc/self/comm` inside a tmux pane and reading both `/proc/<pid>/comm` and `#{pane_current_command}`).

### Home directory split and module resolution

Two separate root directories hold state:

- `$DSH_HOME` (defaults to `~/.dsh`): holds `.credentials.yaml`, `.anonymous-user-id`, machine-wide `cordis.patch.yml`, `profiles/<name>/`, `sessions/`, and `storages/`.
- `~/.dsh-tui` (`lib/types/utils/paths.js`): holds TUI preferences, history, resume pointers, mount locks, and inject sockets. It resolves from `os.homedir()` (falling back to `USERPROFILE` or `HOME`), ignores `DSH_HOME`, and has no dedicated override environment variable.

Inside `$DSH_HOME/profiles/dsh-tui/`, `@deepseek-ai/dsh-app-boot` installs a Node ESM resolver hook. That hook redirects `@deepseek-ai/*` imports from files physically located inside the active profile directory to `@deepseek-ai/dsh`'s own `node_modules`. Symlinking `$DSH_HOME/profiles/dsh-tui/node_modules` to another directory breaks this hook because Node resolves realpaths outside the profile directory, failing with `ERR_MODULE_NOT_FOUND` for `@deepseek-ai/schemastery` (observed live on `2026-12-02`).

### Kernel backends

`dsh-tui` accepts `--backend <id>` (or `DSH_TUI_BACKEND`) with built-in ids `dsh` (default), `claude`, and `codex`, plus `/kernel`, `/dsh`, `/codex`, and `/claude` slash commands. This reference covers the native `dsh` backend only.

## CLI surface and launch flags

### Interactive `dsh-tui` and `dst`

Both `dsh-tui` and `dst` execute `bin/dsh-tui.js`. Arguments are handled in three stages:

1. Exact `argv[2]` interception before delegation or host-flag parsing (`bin/dsh-tui.js:641-665`):
   - `version`, `--version`, or `-v`: prints `@deepseek-harness-tui/dsh-tui 0.20.2 (launcher|profile)` plus profile status and exits `0` without spawning `dsh`.
   - `help`, `--help`, or `-h`: prints help text and exits `0`.
   - CLI automation subcommands (`cli`, `run`, `-p`, `--print`, `session`, `models`, `skills`, `mcp`, `auth`, `capabilities`, `dsh`) and launcher subcommands (`update`, `migrate [agent]`, `doctor`, `safe [--rescue]`): dispatched directly without booting the TUI.
2. Leading DSH host flags placed before any TUI argument are forwarded verbatim and disable `host-entry.js` in favor of `dsh --profile`:
   - Value flags: `--profile <name>`, `--from-default-profile <name>`, `--patch <file>` (repeatable).
   - Switches: `--dump-config`, `--dump-default-config`, `--dump-config-schema`, `-V` (and `--version` only when placed after another leading DSH host flag, because `argv[2] === '--version'` is intercepted in stage 1).
3. TUI options and positionals (`bin/dsh-tui.js:1656-1740`):
   - `--resume [id]`, `--resume=<id>`, `-c`, or `--continue`: resumes a session by id (`DSH_TUI_RESUME_SESSION`). With no id, it reads the last session id from `~/.dsh-tui/resume.txt` and sets `DSH_TUI_RESUME_BACKEND=dsh` (exiting `1` if `resume.txt` is missing or empty).
   - `--backend <id>`: sets `DSH_TUI_BACKEND` (exits `2` on invalid syntax).
   - `-- <prompt...>`: ends option and workspace-target parsing. Placing `--` at `argv[2]` (for example, `dsh-tui -- run`) also bypasses stage 1 subcommand dispatch, and all trailing tokens pass through as prompt arguments.
   - Positional arguments: when `DSH_TUI_WORKSPACE_TARGET` is unset, `bin/dsh-tui.js` scans all non-flag positionals and consumes the first token that is an absolute path, a URL, or an existing path as `DSH_TUI_WORKSPACE_TARGET`. Remaining positionals form the initial prompt.

Interactive `dsh-tui` has no CLI flags for selecting a model, reasoning effort, or permission preset. Permission presets are controlled through `DSH_PERMISSION_MODE`, `~/.dsh-tui/permission.json`, or `/permission`. Model and reasoning effort have no dedicated environment variables and are controlled through `~/.dsh-tui/model.json`, `~/.dsh-tui/effort.json`, user settings, or `/model` and `/effort`.

### First-run overlays and unattended launch

On a fresh `dsh` boot without `--resume` (`dsh-adapter/plugin.js:3085-3117`), `dsh-tui` can open three full-screen overlays before chat input is ready:

- Workspace home (`openHomeOnBoot`): shown when `~/.dsh-tui/home.json` does not contain `{ "seen": true }` and no workspace target was given.
- Launchpad (`launchpadOnBoot`): shown unless `DSH_TUI_NO_LAUNCHPAD=1` is set.
- First-run onboarding wizard (`onboardingOnBoot`): shown when `~/.dsh-tui/onboarding.json` does not contain `{ "completed": true, "version": 1 }`.

Seeding both JSON files and setting `DSH_TUI_NO_LAUNCHPAD=1` opens directly into the interactive chat composer (verified live on `2026-12-02`).

### One-shot `dsh headless`

`dsh --profile headless [options] [task...]` runs `@deepseek-ai/dsh-headless` (`lib/startup.js`, `lib/index.js`, `lib/json-stream-Dc3g2Bl1.js`) over `dsh-base` without the TUI or web server.

| Flag | Effect |
| --- | --- |
| `[task...]` | Task words joined by spaces. Pass `-` (as the only positional) or pipe non-TTY stdin to read the task from stdin. |
| `--json` | Emit newline-delimited JSON commit events on stdout instead of plain final text. |
| `--session-id <id>` | Adopt an existing persisted session. Refuses unknown ids, sessions with an `agentPreset`, subagent sessions (`origin === "subagent"`), or sessions whose header `cwd` is missing or differs from the current directory. |
| `--permission-mode <preset>` | Select a configured permission preset for the run (also applies on resume). |
| `--approval-policy <ask\|never>` | Override approval policy after selecting the permission preset. |
| `--add-dir <path>` | Repeatable physical absolute directory added to `workspace-write` writable roots. |

Without `--json`, `dsh headless` streams live model reasoning to stderr (`dsh: reasoning:\n...`), prints the final committed assistant text to stdout, and exits.

With `--json`, `dsh headless` writes one JSON object per line derived from durable `session/event` commits (never un-retried live deltas). Strings and object keys are capped at 8192 UTF-8 bytes and each line at 32768 bytes (adding `truncated: true` when trimmed), except the terminal `final` line which is unbounded:

| `type` | Fields |
| --- | --- |
| `session` | `sessionId`, `cwd` (written first, before subscribing to session events) |
| `status` | `phase` (`turn_start`, `step_start`, `step_end`, `turn_end`), `turn`, optional `step`, optional `usage` (on `step_end`, summed across retried attempts and omitted if any attempt lacked usage), optional `reason` (on `turn_end`) |
| `thinking` | `text` (from committed `assistant/message` `reasoning` blocks) |
| `text` | `text` (from committed `assistant/message` `text` blocks) |
| `tool_call` | `callId`, `tool`, `input` (parsed JSON or raw string) |
| `tool_result` | `callId`, `status` (`completed` or `error`), `result` (joined text blocks), optional `error` |
| `error` | `message` (emitted for both CLI parse errors and fatal runtime/runner errors such as unknown `--session-id`, unadoptable session, or unhandled agent failures, followed by exit `1`) |
| `final` | `sessionId`, `reason` (`turn/end` reason or `null`), `text` |

### One-shot `dsh-tui run` (and `dst run`)

`dsh-tui run` (`cli/args.mjs`, `cli/engine.mjs`, `cli/adapters/dsh/index.mjs`) wraps `dsh headless` in a versioned `schemaVersion: 1` envelope (`text`, `json`, or `stream-json` output, with exit codes `0`, `1`, `2`, `3`, `4`, `124`, `130`, `143`). In `dsh-tui` `0.20.2`, `cli/adapters/dsh/index.mjs` validates the installed `dsh` version against a hardcoded allowlist (`0.2.0-rc.2` and `0.2.1-rc.2` through `0.2.1-rc.5`) and refuses `dsh` `0.2.2-rc.5` with `ADAPTER_UNAVAILABLE` (exit code `3`).

### Key environment variables

| Variable | Consumer | Effect |
| --- | --- | --- |
| `DSH_HOME` | `dsh`, `dsh-tui` | Root for `.credentials.yaml`, `cordis.patch.yml`, `profiles/`, `sessions/`, and `storages/` (default `~/.dsh`). Does not move `~/.dsh-tui`. |
| `DSH_PERMISSION_MODE` | `dsh-base`, `dsh-tui` | Pins initial `sandbox/mode` (`read-only`, `workspace-write`, or `danger-full-access`) and sets `approval/policy` to `never` for `danger-full-access` or `ask` otherwise. Outranks `~/.dsh-tui/permission.json` on fresh sessions. Does not accept `auto`. |
| `DSH_TUI_SESSION_ROOT` | `dsh-tui` | Overrides session directory root ahead of `$DSH_HOME/sessions`. |
| `DSH_TUI_PRESET` | `dsh-tui` | Pins the fresh-session agent preset (`standard`, `ptc`, `minimal`, `cordis`, `liangshen`) ahead of `~/.dsh-tui/agent-preset.json`. |
| `DSH_TUI_BACKEND` | `dsh-tui` | Selects kernel backend (`dsh`, `claude`, `codex`). |
| `DSH_TUI_RESUME_SESSION` | `dsh-tui` | Session id to resume on boot. |
| `DSH_TUI_RESUME_BACKEND` | `dsh-tui` | Source backend recorded when a bare `--resume`, `-c`, or `--continue` derives a session id from `resume.txt` (or a backend's own last-session file), so boot discards the id if it falls back to another backend. |
| `DSH_TUI_WORKSPACE_TARGET` | `dsh-tui` | Initial working directory target. |
| `DSH_TUI_NO_LAUNCHPAD` | `dsh-tui` | When `1`, skips the launchpad screen on boot. |
| `DSH_TUI_LANG` | `dsh-tui` | Forces UI language (`en` or `zh`) ahead of saved settings. |
| `DSH_TUI_HOST_ENTRY` | `dsh-tui` | When `0`, bypasses `host-entry.js` and spawns `dsh --profile dsh-tui`. |
| `DSH_TUI_NO_DELEGATE` | `dsh-tui` | When `1`, disables global-to-profile launcher delegation. |
| `DSH_TUI_PROGRAM_STATUS` | `dsh-tui` | Any falsy value (`0`, `false`, `no`, `off`) disables OSC 7501 output. |
| `DSH_TELEMETRY_DISABLED` | `dsh-base` | Any non-empty value (including `0` or `false`) appends a synthetic patch disabling `session-telemetry-otel`. |
| `DEEPSEEK_API_KEY` | `dsh-llm-deepseek` | Fallback API key for `deepseek-official` when absent from `$DSH_HOME/.credentials.yaml`. |
| `DEEPSEEK_BASE_URL` | `dsh-llm-deepseek` | Overrides the DeepSeek Messages API base URL (and `/balance` base URL). |

For shell tool subprocesses (`@deepseek-ai/dsh-shell-env`), DSH discards ambient `DSH_*` variables from the parent environment and injects `DSH_HOME`, `DSH_SHELL=1`, `DSH_NODE_EXECUTABLE` (unless single-executable build), `DSH_SESSION_ID`, `DSH_PROFILE`, `DSH_PROFILE_DIR`, and `DSH_INSTALL_DIR`. No transcript file path variable is injected.

## Hooks, Cordis plugin seams, and OSC 7501

### Shell hook packages are not installed in the default distribution

Default `dsh` (`0.2.2-rc.5`) and `dsh-tui` (`0.20.2`) ship no shell hook runner. Although `@deepseek-ai/dsh/docs/config-catalog.md` documents `@deepseek-ai/dsh-hooks-claude-code` and `@deepseek-ai/dsh-hooks-codex`, neither package is bundled in `@deepseek-ai/dsh/node_modules` or the `dsh-tui` profile.

### In-process Cordis plugin seam

`dsh` composes a profile from four ordered patch layers (`dsh/lib/profile-boot-QhDEDXsF.js:203-236`, `dsh-app-boot/lib/index.js:1913-1923`):

1. Bundle patches listed in the profile's `package.json` under `dsh.profile.bundles`.
2. Profile-level user patch at `$DSH_HOME/profiles/<name>/cordis.patch.yml` (for `dsh-tui`: `$DSH_HOME/profiles/dsh-tui/cordis.patch.yml`).
3. Home-level user patch at `$DSH_HOME/cordis.patch.yml` (machine-local overrides applied to every profile, outranking the per-profile patch).
4. CLI `--patch <file>` overlays in `argv` order, followed by a synthetic patch disabling `session-telemetry-otel` when `DSH_TELEMETRY_DISABLED` is non-empty.

`<profile>/cordis.yml` is not an input layer. `prepareProfile` overwrites it with an empty YAML list (`[]`) on every boot so the loader has a stable file anchor.

Each patch file is a YAML list whose items either update an existing row by `id` (replacing its whole `config`) or append rows with `- insert: [{ id, name, config?, disabled? }]`. `name` accepts an npm package specifier or a relative/absolute `.mjs` or `.js` module path resolved from the profile directory.

An in-process ESM plugin exports `name` (string), `inject` (optional array of required Cordis service names, such as `[]` for pure event observers or `["agents", "sessionProjections"]` when reading live services), and `apply(ctx)`. It activates cleanly inside both `host-entry.js` and `dsh --profile dsh-tui` (verified live on `2026-12-02`).

#### Root capability guard boundary

`dsh-tui` installs `guardRootCapabilities(root)` (`lib/types/dsh-adapter/host-access.js`) when the first TUI row activates. The guard blocks plugin activations from mutating the composition root directly (`root.events.on`, `root.events.once`, `root.events.register`, `root.events.unregister`, `root.inject`, `root.plugin`, `root.registry.delete`, `root.reflect.set`, and `root.fiber.*` where `callContext === root`). Normal subscriptions on the plugin's own context (`ctx.on(...)`) are unaffected and work under `host-entry.js` (verified live on `2026-12-02`).

#### Session and agent handles on Cordis events

Plugins correlate live events to sessions, working directories, and subagent trees using two object shapes (`dsh-session/lib/types/index.d.ts`, `dsh-agent/lib/types/runtime-types.d.ts`):

- `Session` (`session` parameter on `session/event`, or `agent.session`): exposes `session.id` (`SessionId` UUID string) and `session.header` (frozen `SessionHeader` with `cwd`, `origin`, `parentSession`, `delegationDepth`, `isSeeded`, and `agentPreset`).
- `Agent` (`agent` field on `agent/status`, `approval/request`, `user-questions/request`, and tool events): exposes `agent.id` (same `SessionId` as `agent.session.id`), `agent.session` (`Session`), and `agent.status` (`"idle" | "running"`).

#### Key Cordis events and waterfall semantics

Cordis `waterfall` events (`@deepseek-ai/cordis/src/events.ts:246-261`) run listeners outermost-first. Each listener either returns a terminal decision value to claim the request or delegates by calling `next()`. Passing `{ prepend: true }` to `ctx.on(...)` inserts the listener at the front of the chain.

`dsh-tui` registers its own handlers for `approval/request` (`dsh-adapter/plugin.js:2626`) and `user-questions/request` (`dsh-adapter/questions-answerer.js:40`) without `prepend`, and neither handler calls `next()` for the active foreground agent. An observer plugin loaded after `dsh-tui` (such as via `cordis.patch.yml`) never receives `approval/request` or `user-questions/request` unless it registers with `{ prepend: true }`, and it must `return next()` so `dsh-tui` still displays the interactive prompt and owns the decision. Both pass-through behaviors were verified live on `2026-12-02`.

| Cordis event | Kind | Payload and return contract |
| --- | --- | --- |
| `session/event` | Broadcast `(session, event)` | Live feed of every appended durable session event (`session.id`, `session.header`, `event.seq`, `event.type`, `event.data`) for both root and child subagent sessions. |
| `agent/status` | Broadcast `(payload)` | `{ status: "idle" \| "running", agent }`. Emitted on turn start and turn completion. |
| `approval/request` | Waterfall `(req, next)` | `req`: `{ agent, toolName, callId?, reason?, displayReason?, signal? }`. Return a `Promise<ApprovalOutcome>` (`"allowed-once" \| "rejected" \| "cancelled" \| "unavailable"`) to claim the decision, or `return next()` with `{ prepend: true }` to observe without swallowing. |
| `user-questions/request` | Waterfall `(req, next)` | `req`: `{ questions: [{ id, question, detail?, header?, options?, multiSelect?, intent? }], agent?, signal?, wait? }`. Return `Promise<{ answers: [{ id, selected: string[], custom?: string }] }>` to claim the answer, or `return next()` with `{ prepend: true }` to observe without swallowing. |
| `subagent/start` | Broadcast `(info)` | `{ runId, provider, parentSessionId, id, local }`. `info.id` is the child `SessionId` (matching `childId` in parent `subagent/catalog`). |
| `subagent/end` | Broadcast `(info)` | `{ runId, provider, parentSessionId, id, local, stopReason, lastAssistantMessage? }`, paired with `subagent/start` by `runId`. `stopReason` is one of `completed`, `aborted`, `error`, `max-tokens`, or `refusal`. |
| `tools/pre-execute` | Waterfall `(exec, next)` | Tool call metadata (`token`, `callId`, `rootCallId`, `name`, `arguments`, `agent`, `signal`, `toolSet`, `deferContext`, `concludeTurn`). |
| `tools/post-execute` | Waterfall `(exec, result, next)` | Three parameters: `exec` (`ToolExecution`), `result` (`Readonly<ToolExecutionResult>`), and `next` (`() => Promise<PostToolDecision>`). Treating the second parameter as `next` throws a tool execution error because it is `result`. |

### Native OSC 7501 program status

`dsh-tui` emits [OSC 7501 Program Status](https://www.superlogical.com/rex/docs/build/program-status) sequences directly to the terminal (`lib/types/ink/termio/osc7501.js`, `lib/types/ink/hooks/use-program-status.js`, `lib/types/screens/Chat.js:2282-2302`):

```text
ESC ] 7501 ; state=<state>[:kind=<kind>]:app=dsh-tui[:title=<b64>][:msg=<b64>] ESC \
```

Wire rules verified from `osc7501.js`, `use-program-status.js`, `plugin.js:3951-3964`, and live `pipe-pane` capture (`2026-12-02`):

- Sequences end with ST (`ESC \`), never BEL, and are never wrapped in tmux or screen DCS passthrough. `osc7501.js:133-136` keeps them unwrapped so multiplexers that parse OSC 7501 track per-pane record lifetimes directly.
- Every emission replaces the pane's active record whole, so `app=dsh-tui` and `title` repeat on each update.
- `title` (max 192 decoded UTF-8 bytes) and `msg` (max 2048 decoded UTF-8 bytes) are base64-encoded single-line UTF-8 with C0/C1/DEL and bidi control characters stripped. The whole sequence is capped at 4096 bytes.
- `use-program-status.js` intentionally does not emit `state=clear` on unmount or clean exit (`osc7501.js:196-198`) so terminal `done` and `error` records remain visible. On exit, `finishExit` (`dsh-adapter/plugin.js:3951-3964`) clears iTerm2 progress and tab status only.
- Set `DSH_TUI_PROGRAM_STATUS=0` (or `false`, `no`, `off`) to suppress emission.

`dsh-tui` maps durable `turn/end` `reason.kind` into `channel.turnOutcome` (`backend/translate.js:127-144`, `channel/projection.js:1015-1018`) before `useProgramStatus` (`use-program-status.js:68-78`) selects the terminal OSC 7501 state:

| State emitted | Trigger (`Chat.js:2282-2302`, `use-program-status.js:68-78`) | Verification (`2026-12-02`) |
| --- | --- | --- |
| `state=idle` | Startup before any live turn, session switch while idle, or a live turn ending with `turn/end` `reason.kind` of `aborted` (any cause, including `disposed`) or `interrupted`. | `state=idle:app=dsh-tui` captured live at startup. Interrupt-to-`idle` mapping read in source. |
| `state=working` | Agent turn is actively running and not blocked on a prompt. | `state=working:app=dsh-tui:title=<b64>` captured live. |
| `state=blocked:kind=permission` | Pending tool approval (`approvalSnapshot`). English `msg` is `Approval needed: <tool> · <detail>` (`等待授权：...` when UI language is `zh`). | Captured live during escalated `bash` approval. |
| `state=blocked:kind=question` | Pending `ask_user_question` (`questionSnapshot`, English `msg` `Waiting for your answer: <header ?? question>`, `zh` `等待回答：...`) or host dialog (`dialogSnapshot`, English `msg` `Waiting for input: <title>`, `zh` `等待输入：...`). | `ask_user_question` captured live. Host dialog and `zh` templates read in source (`i18n.js:523-525`). |
| `state=blocked:kind=auth` | Only when `questionSnapshot.question.purpose === "auth"`. | Unreachable on the `dsh` backend (read in source: only `backends/codex/auth/status.js:23` sets `purpose: "auth"`). |
| `state=done` | Live turn ending with `turn/end` `reason.kind === "completed"`. | `state=done:app=dsh-tui:title=<b64>` captured live. |
| `state=error` | Live turn ending with `turn/end` `reason.kind` of `error`, `blocked`, `max-tokens`, or `forked`. | `error` captured live (missing credentials). Other non-completed kinds read in source. |

### External prompt injection socket and Herdr integration

Two separate external integration hooks exist in `dsh-tui`:

- Prompt injection socket (`lib/types/dsh-adapter/inject-channel.js`): opens a per-session Unix domain socket at `~/.dsh-tui/inject/<sessionId>.sock` (`\\.\pipe\dsh-tui-inject-<sessionId>` on Windows) and maintains a discovery file at `~/.dsh-tui/inject/servers.json` containing a JSON array of `{ pid, sessionId, cwd, socketPath, startedAt }`. The socket accepts newline-delimited JSON messages `{ "type": "prompt.append", "text": "..." }` and `{ "type": "command.execute", "command": "prompt.submit" }`.
- Herdr pane reporting (`lib/types/herdr.js`): does not use Unix sockets. When `HERDR_ENV=1`, `HERDR_BIN_PATH`, and `HERDR_PANE_ID` are set, `dsh-tui` invokes `$HERDR_BIN_PATH pane report-agent` and `release-agent` to report `idle`, `working`, and `blocked` state transitions.

## Session identity, storage, and transcripts

### Directory layout and path encoding

`@deepseek-ai/dsh-session-persistence-jsonl` stores every session under:

```text
$DSH_HOME/sessions/<projectDirName>/<encodeSegment(sessionId)>/session.v4.jsonl.zstd
$DSH_HOME/sessions/<projectDirName>/<encodeSegment(sessionId)>/session.lock
```

`DSH_TUI_SESSION_ROOT` overrides `$DSH_HOME/sessions` for `dsh-tui`.

Path segment encoding (`dsh-session-persistence-jsonl/lib/index.js:858-910`):

- `projectDir(root, cwd)` selects `_no-cwd` when `cwd` is `undefined`, and otherwise calls `projectKey(cwd)`.
- `projectKey(cwd)` rejects empty strings. It replaces runs of `/`, `\`, and `:` with `-`, encodes any character outside `[A-Za-z0-9._-]` (and literal `~`) as `~XXXX` (4 uppercase hex digits of its UTF-16 code unit), strips leading `-` (falling back to `root`), truncates to 251 characters, and wraps the result in `--<encoded>--`. For example, `/tmp/dsh-probe-live/ws` encodes to `--tmp-dsh-probe-live-ws--`. Because this encoding is lossy, line 1 of the session file (`header.cwd`) is the authoritative working directory.
- `encodeSegment(id)` maps `.` to `~002E`, `..` to `~002E~002E`, and any character outside `[A-Za-z0-9._-]` (or literal `~`) to `~XXXX`. Standard session ids are lowercase UUIDv4 strings.
- `session.lock` is a 0-byte file locked via non-blocking POSIX `flock(2)` (`@deepseek-ai/node-addon-system/flock`) while a process owns the session. The file remains on disk after clean exit.

### File format: multi-frame concatenated Zstandard JSONL

Default compression is `zstd` (`session.v4.jsonl.zstd`), configurable to `none` (`session.v4.jsonl`). Each durable flush compresses its batch of newline-terminated JSON records as an independent Zstandard frame with a checksum and appends those bytes directly to the file. A live session log is therefore a multi-frame concatenated Zstandard stream (in the `2026-12-02` probe, one 95-line session spanned 44 concatenated Zstandard frames). Readers must use a streaming or multi-frame Zstandard decoder (Node's `zlib.zstdDecompressSync` decodes concatenated frames transparently).

#### Line 1: session header

```json
{"type":"session","version":4,"id":"3226eb74-5e12-4a5c-bd6d-c8f4c26cd51b","createdAt":1796234364900,"cwd":"/tmp/dsh-probe-live/ws","isSeeded":false,"delegationDepth":0,"agentPreset":"standard"}
```

Header fields (`dsh-session-persistence-jsonl/lib/index.js:844-846`): `type` (`"session"`), `version` (`4`), `id` (UUID), `createdAt` (epoch ms), and `isSeeded` (boolean), plus `delegationDepth` (integer, `0` for root). Optional fields are `cwd`, `parentSession` (parent UUID for subagents and forks), `origin` (`"subagent"` on delegated children), and `agentPreset` (creation preset id, updated later by `agent-preset/selected` events).

#### Lines 2+: session event envelope

Every subsequent line is a JSON object:

```json
{"type":"<event-type>","seq":0,"time":1796234364941,"data":{...},"surfaceOp":"append"}
```

- `seq`: dense 0-based monotonically increasing integer.
- `time`: epoch milliseconds.
- `surfaceOp`: present only on message-producing surface events (`system/message`, `developer/message`, `user/message`, `assistant/message`, `tool/result`). Its value is `"append"` for append-origin events or `{ "op": "replace", "startSeq": <n>, "endSeq": <m> }` for model-only replacement records (such as compaction checkpoints and pruned tool results). Human transcript readers read `surfaceOp === "append"` events, while model input reconstruction shadows replaced ranges.
- `sourceEventSeqs`: optional array of seqs referenced by a replacement event.
- `ignorable`: optional boolean allowing forward-compatible unknown event types from newer builds (`KNOWN_SESSION_EVENT_TYPES` in `@deepseek-ai/dsh-session/lib/index.js`).

### Core durable event vocabulary

`KNOWN_SESSION_EVENT_TYPES` in `@deepseek-ai/dsh-session` (`0.2.2-rc.5`) defines 63 built-in event types (`dsh-session/lib/types/types.d.ts`). The events most relevant to session lifecycle, approvals, compaction, subagents, and spend are:

| Event `type` | Purpose and `data` shape |
| --- | --- |
| `turn/start`, `turn/end` | Turn boundaries (`turn`: 1-based integer). `turn/end` `reason.kind` is one of `completed`, `aborted` (with cancel cause `user`, `parent`, `hook`, `disposed`, `legacy`), `blocked`, `error` (`{ message, code }`), `max-tokens`, `interrupted`, or `forked`. |
| `step/start`, `step/end` | Model and tool step boundaries within a turn (`turn`, `step`). |
| `user/message` | `data` is a `UserMessage` (`id`, `role: "user"`, `content`, `source: { kind }`, where `kind` includes `user`, `compact-checkpoint`, `user-question-reply`, `model-selection`, `goal`, `hooks-claude-code`, `hooks-codex`). |
| `assistant/message` | `data`: `{ turn, step, message: { id, role: "assistant", content, source: { kind: "model", provider, model, ... } }, stream: AssistantStreamRecord[], usage?: TokenUsage, interrupted?: true }`. `message.content` holds `reasoning`, `text`, and `tool-call` blocks. |
| `assistant/attempt` | `data`: `{ turn, step, stream: AssistantStreamRecord[] }` for a failed, retried, or cancelled attempt that committed no surface message. Carries no `provider`, `model`, or top-level `usage`. Billed usage (when reported) lives in a raw `{ type: "chunk", time, chunk: { type: "usage", usage: TokenUsage } }` entry inside `data.stream`, attributed to the preceding `request/header` route. |
| `tool/call`, `tool/result` | Tool invocation (`turn`, `step`, `callId`, `name`, `arguments`) and result (`turn`, `step`, `message: { id, role: "tool", toolCallId, content, isError, source }`, optional `error: { name, code, reason? }`, optional `meta`). |
| `request/header`, `request/context` | Per-step model request config (`header.config: { provider, model, reasoningEffort, maxTokens }`, tool schemas) and context window (`provider`, `model`, `contextWindow`, `systemPromptUpdate`). |
| `approval/asked`, `approval/decided` | Approval prompt (`id`, `toolName`, `callId?`, `reason?`) and resolution (`id`, `outcome`: `allowed-once`, `rejected`, `cancelled`, `unavailable`). |
| `permission/preset`, `sandbox/mode`, `approval/policy`, `plan/mode` | Folded policy state (`preset`, `mode`, `policy`, `active`). |
| `model/selection`, `agent-preset/selected` | Durable route switch (`provider`, `model`, `reasoningEffort?`) and preset switch (`agentPreset`). |
| `compaction/start`, `compaction/summary`, `compaction/end`, `compaction/prune` | Compaction lifecycle, summary payload plus billed `usage` (`TokenUsage`), and tool-result pruning markers. |
| `subagent/catalog`, `subagent/descriptor`, `subagent/model-selection-policy` | Parent catalog entry for a child (`childId`, `childCreatedAt`, `mode`, `label`, `name`), child's `seq: 0` descriptor (`mode`, `provider`, `label`, `agentProvider`, `agentModel`, `agentReasoningEffort`), and model-selection policy. |
| `session/title`, `session/end-seed` | Session title updates (`title`, `source.kind`: `fallback` or LLM) and resume/seed adoption boundary (`{}`). |
| `agent/inbox/spliced` | Queued message mutation (`target`: `"next-turn"` for follow-ups or `"next-step"` for `agent.steer` / `agent.inject`, `start`, `removedCount?`, `inserted`, `outcome?`). |
| `command/run`, `command/done` | Registry slash command execution and completion (`commandId`, `name`, `args`, `kind`). |
| `session-log-deepseek/delivery-accepted` | Incremental upload acknowledgement (`sessionId`, `sessionFormatVersion`, `throughSeq`). |

### Resume, fork, `/new`, and `/clear` behavior

- Resume (`dsh-tui --resume <sessionId>`, verified live on `2026-12-02`): adopts the existing session directory and appends directly to the same `session.v4.jsonl.zstd` file as new Zstandard frames. No new session file is created. `seq` and `turn` numbers continue monotonically (for example, `seq: 77` to `seq: 78` and `turn: 3` to `turn: 4`), and DSH appends a `session/end-seed` (`{}`) boundary event on adoption.
- Fork (`/fork`): creates a new session id with `parentSession` pointing to the source session and `isSeeded: true`.
- `/new` (`Chat.js:3012-3040`): calls `channel.newSession()`, creating a fresh session id while keeping the previous session persisted on disk for `/resume`.
- `/clear` (`Chat.js:3042-3054`, `channel/core/compose.js:996-999`): calls `channel.clear()`, clearing the visible TUI transcript rows without switching session id.

## Compaction

Context compaction is provided by three plugins in `dsh-base` and the `standard` preset:

- `@deepseek-ai/dsh-compaction-tool-result-pruner` runs first when mounted. It replaces oversized older `tool/result` records (`thresholdChars: 8192`, `headChars: 4096`, `tailChars: 1024`) with a `compaction/prune` event and a replacement `tool/result` carrying `surfaceOp: { op: "replace", startSeq, endSeq }`.
- `@deepseek-ai/dsh-compaction-basic` performs automatic and manual conversation summarization (`auto: true`, `thresholdRatio: 0.8`, `headroomTokens: 65536`, `retainRatio: 0.16`). Automatic compaction triggers on `agent/pre-step` (context pressure), `agent/request` (model switch), and `agent/request-error` (`CONTEXT_WINDOW_EXCEEDED`). It computes two token counts over shadowed nodes (`dsh-compaction-basic/lib/index.js:576-601`): route-weighted `shadowedRouteTokenCount` (used to refuse any summary that is not strictly smaller than the replaced range) and heuristic `shadowedTokenCount` (persisted on `compaction/summary`).
- `@deepseek-ai/dsh-compaction-image-offload` replaces oldest images with placeholders (`image/offload`) when an image-capable route rejects a request as over its image budget.

### Manual `/compact` behavior (TUI vs registry command)

Live probing on `2026-12-02` revealed two distinct code paths for `/compact`:

- Default `dsh-tui` local path (`screens/Chat.js:3055-3067`): when `compaction-basic` is mounted (`capabilities().compact.route === "local"`), `dsh-tui` intercepts `/compact` in the composer and calls `channel.compact()` with zero arguments. Any trailing arguments (such as `/compact keep foo`) are silently ignored, and compaction runs immediately without logging `command/run` or `command/done`.
- Registry command fallback (`@deepseek-ai/dsh-command-compact/lib/index.js:10,50`): used only when `compact.route === "registry"` (or outside `dsh-tui`). This path rejects any arguments with `Usage: /compact (no arguments)`.

### Durable compaction event sequence

Captured live on `2026-12-02` in `session.v4.jsonl.zstd`:

1. `compaction/start`: `{ compactionId, sourceCommandId?, turn: number | null }` (`turn` is `null` for manual compaction and the 1-based turn number for automatic compaction).
2. `compaction/summary`: `{ compactionId, sourceCommandId?, summary, rawOutput, llmStreamCall, shadowedRange: { start, end }, shadowedSeqs, shadowedTokenCount, provider, model, maxTokens, usage }`. Its `usage` field uses the standard `TokenUsage` schema (`inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens`, `totalTokens`) for the summarization LLM call.
3. Replacement `user/message`: `data.source` is `{ kind: "compact-checkpoint", compactionId, sourceCommandId? }` and `data.content` wraps the summary in `<compacted-summary>...</compacted-summary>`. Top-level `surfaceOp` is `{ op: "replace", startSeq, endSeq }`, and `sourceEventSeqs` lists `[startSeq, summarySeq, ...shadowedSeqs]`.
4. `compaction/end`: `{ compactionId, sourceCommandId?, turn: number | null, error? }`.

## Subagents

The `standard` preset mounts two in-process delegation providers and a shared control layer (`@deepseek-ai/dsh-subagent`, `dsh-subagent-spawn-in-process`, `dsh-subagent-fork-in-process`, `dsh-tool-subagent`, `dsh-tool-subagent-control`):

- `subagent` (`provider: "spawn"`): creates a fresh in-process child session (`isSeeded: false`). In the `standard` preset, `modelSelection` and `modelDiscovery` (`list_subagent_models`) are enabled.
- `subagent_fork` (`provider: "fork"`): creates a seeded child session inheriting parent history (`isSeeded: true`) without model-selection fields so KV cache prefixes stay aligned.
- Control tools: `list_agents`, `send_message`, `wait_agent` (`interrupt_agent` is disabled in `standard` via `interrupt: false`).

Verified live on `2026-12-02` for an in-process `subagent` spawn:

- Child session files land in the same project-key directory as the parent: `$DSH_HOME/sessions/<projectKey(parentCwd)>/<childId>/session.v4.jsonl.zstd` alongside a child `session.lock`.
- The child header stamps `parentSession: "<parentId>"`, `origin: "subagent"`, `delegationDepth: 1` (incremented per level), `isSeeded: false`, `cwd: "<parentCwd>"`, and `agentPreset: "standard"`.
- `dsh-subagent` pins `approval/policy: "never"` on delegated children (`child-agent.js`), and `dsh-tool-ask-user` rejects `ask_user_question` from subagents with `DELEGATED_CALLER`.
- Child `seq: 0` is `subagent/descriptor` `{ version: 3, mode: "continuable", provider: "spawn", label, agentProvider, agentModel, agentReasoningEffort }`.
- The parent logs `subagent/catalog` `{ version: 3, childId, childCreatedAt, mode: "continuable", label, name }`.
- Cordis emits live `subagent/start` (`{ runId, provider, parentSessionId, id, local: true }`) and `subagent/end` (`{ runId, provider, parentSessionId, id, local: true, stopReason, lastAssistantMessage }`), where `id` equals `childId`.

## Permissions, sandboxing, and approval flow

### Permission presets and plan mode

`@deepseek-ai/dsh-permission-presets` bundles two independent policy planes (`sandbox/mode` and `approval/policy`) into named presets (`dsh-base/cordis.patch.yml`, `dsh-permission-presets/lib/index.js:53-62`):

| Preset | `sandbox/mode` | `approval/policy` | Notes |
| --- | --- | --- | --- |
| `read-only` | `read-only` | `ask` | No writable roots. |
| `workspace-write` | `workspace-write` | `ask` | Default in `dsh-base`. Writes restricted to workspace root and `--add-dir` / extra roots. |
| `danger-full-access` | `danger-full-access` | `never` | Unconfined execution, no approval prompts. |
| `auto` (experimental) | `danger-full-access` | `ask` | Registered dynamically by the auto-review integration (`never` on delegated children). Session-only, never persisted across launches (`mode-permission-actions.js:384`), and not accepted by `DSH_PERMISSION_MODE`. |

Initial preset precedence on a fresh session (`mode-permission-actions.js:374-420`, `permissionPrefs.js:14`):

1. `DSH_PERMISSION_MODE` environment variable (`read-only`, `workspace-write`, or `danger-full-access`, outranking persisted preferences).
2. `~/.dsh-tui/permission.json` (`{ "permission": "<preset>" }`), unless the saved preset is `auto` or absent from the mounted roster.
3. Composition default (`workspace-write`).

Resumed sessions retain the policy folded from their own session log (`permission/preset`, `sandbox/mode`, `approval/policy`).

Plan mode (`@deepseek-ai/dsh-plan-mode`) is orthogonal to sandbox and approval state. Entering plan mode (`/plan` or Shift+Tab mode cycle) appends `plan/mode { active: true }` at the next accepted `agent/pre-step`, injects planning guidance into the system prompt, and progressively admits `exit_plan_mode`. Calling `exit_plan_mode` submits the plan through `ctx.userQuestions.ask` (`id: "plan-review"`, options `Approve` and `Keep planning`) and appends `plan/mode { active: false }` on approval.

### Linux sandboxing

`dsh-sandbox`, `dsh-sandbox-local`, and `dsh-bash-sandbox` enforce `read-only` and `workspace-write` for `bash` calls using bubblewrap (`bwrap`) or Landlock on Linux (`sandbox-exec` on macOS, ACL restricted-token runner on Windows). If no sandbox backend can start on the host (for example, inside an outer unprivileged bubblewrap sandbox that blocks nested user namespaces), `bash` fails closed with `SandboxUnavailableError` (`code: "SANDBOX_UNAVAILABLE"`, verified live on `2026-12-02`).

### Approval and user-question pipelines

- Tool approvals (`@deepseek-ai/dsh-user-approval`): tools invoke `ApprovalService.request` only when an operation requires escalation beyond the active sandbox policy (under `danger-full-access`, tools execute unconfined without calling `request`). When `request` is called, it requires an open turn, appends `approval/asked`, dispatches the `approval/request` waterfall, and appends `approval/decided` (`allowed-once`, `rejected`, `cancelled`, or `unavailable`). If `approval/policy` is `never` when an escalation is requested (such as in a sandboxed headless run or a delegated subagent), `request` returns `rejected` without prompting. If no handler answers, it fails closed with `unavailable`.
- User questions (`@deepseek-ai/dsh-user-questions`, `@deepseek-ai/dsh-tool-ask-user`): `ask_user_question` dispatches the `user-questions/request` waterfall. Default `mode` is `legacy` (blocks until answered or cancelled, returning `{"answers":[...]}` in `tool/result`). Optional `mode: "timed"` (default 120s timeout unless `timeout: -1`) returns `{ pending: true, callId, message }` in `tool/result` on timeout and steers a late reply as a `user/message` with `source: { kind: "user-question-reply", callId, outcome: "answered" }`.

## Tools, instructions, skills, and MCP

### Built-in tools in the `standard` preset

Verified directly against `@deepseek-ai/dsh-web-app/presets/standard.patch.yml` (loaded by `dsh-tui` via `dsh-adapter/bundled-presets.js`) and `docs/tool-catalog.md`:

| Group | Tools |
| --- | --- |
| Shell and jobs | `bash` (Unix) or `pwsh` (Windows), `job_list`, `job_output`, `job_kill`, `working_directory` (from `dsh-base`) |
| Filesystem and search | `read`, `read_image`, `write`, `edit` (`apply_patch` is disabled via `applyPatch: false` in both `dsh-base` and `standard.patch.yml`), `glob`, `grep` (bundled `@vscode/ripgrep`) |
| Planning, tracking, and user interaction | `ask_user_question`, `exit_plan_mode`, `todo_write`, `create_goal`, `get_goal`, `update_goal`, `schedule_create`, `schedule_edit`, `schedule_list`, `schedule_view` |
| Subagents and workflows | `subagent`, `subagent_fork`, `list_subagent_models`, `list_agents`, `send_message`, `wait_agent`, `workflow` (and `team_task_*` when Team mode is active) |
| Web, skills, office, deliverables, and plugins | `web_search`, `web_fetch`, `skill`, `present`, `office_convert`, `office_recalculate`, `office_render`, `plugin_manager`, and MCP resource tools (`list_mcp_resources`, `list_mcp_resource_templates`, `read_mcp_resource` from `dsh-base`) |

`dsh-tui` registers five bundled presets: upstream `standard`, `ptc` (exposes `run_code` via `@deepseek-ai/dsh-tool-executor-ptc`), `minimal`, `cordis` (`cordis_inspect_list`, `cordis_inspect_query`), plus its own `liangshen` preset.

### Instructions and skills

- Instructions (`@deepseek-ai/dsh-agent-instructions`, `maxBytes: 65536`): discovers `AGENTS.md`, `CLAUDE.md`, `AGENTS.local.md`, and `CLAUDE.local.md` along the workspace ancestry plus global files under `$DSH_HOME` and `$DSH_AGENTS_HOME` (default `~/.agents`).
- Skills (`@deepseek-ai/dsh-skill-filesystem`): ranks skill directories in order: `.dsh/skills` (100), `.agents/skills` (200), custom dirs (300), `$DSH_HOME/skills` (400), `$DSH_AGENTS_HOME/skills` (500), and bundled `DSH_BUNDLED_SKILL_DIR` (600, pointing to `dsh-tui`'s guide skills).

### MCP servers

`@deepseek-ai/dsh-mcp-manager` and `@deepseek-ai/dsh-mcp-client` manage configured MCP servers across two transports: `stdio` (spawning child processes with `scrubbedParentEnv`, which drops credential-shaped and stale `DSH_*` variables) and `streamable-http`. Model-facing tool names follow `mcp__<serverName>__<rawName>`, normalized to `[A-Za-z0-9_-]` and capped at 64 characters. Whenever normalization or truncation alters the string, DSH appends `_<12-char-sha256>` of `<serverName>\0<rawName>`.

## Models, authentication, usage, and telemetry

### Providers, credentials, and balance checks

`@deepseek-ai/dsh-credentials-local` resolves credential references in precedence order:

1. Managed `$DSH_HOME/.credentials.yaml` (mode `0600`, YAML `version: 1`, never exported into the process environment).
2. Inherited process environment (`DEEPSEEK_API_KEY`, `DEEPSEEK_BASE_URL`).
3. Workspace `<cwd>/.env`.
4. User `$DSH_HOME/.env`.

`$DSH_HOME/.credentials.yaml` contains two top-level mappings (`dsh-credentials-local/lib/index.js:194-210`, `dsh-deepseek-account/lib/index.js:686-693`):

- `refs:` maps POSIX-identifier names to secret strings (for example, `DEEPSEEK_API_KEY` for `deepseek-official`).
- `records:` maps `<scope>/<id>` keys to structured objects. `@deepseek-ai/dsh-deepseek-account` stores its OAuth grant under `deepseek-account-platform/default` (`{ version: 1, token, issuer }`) and its device UUID under `deepseek-account-platform/device` (`{ id }`). No email, plan tier, or expiry timestamp is stored in the grant record. Expiry is detected on HTTP 401 or top-level JSON envelope `code` 40003 (`AccountUnauthorizedError`, `dsh-deepseek-account/lib/index.js:332, 374`).

Built-in provider routes in `dsh-base`:

- `deepseek-official` (`@deepseek-ai/dsh-llm-deepseek-api-key`): default route in `dsh-base` (`deepseek-flash`), authenticates with `DEEPSEEK_API_KEY`. `dsh-tui`'s `/balance` command (`lib/types/deepseekBalance.js`) queries `GET https://api.deepseek.com/user/balance` (or `<DEEPSEEK_BASE_URL>/user/balance`) using this API key.
- `deepseek-account` (`@deepseek-ai/dsh-llm-deepseek-account`): OAuth account route stored in `$DSH_HOME/.credentials.yaml` under `records["deepseek-account-platform/default"]`, authenticates via the `x-dsh-auth-token` header. `dsh-tui`'s `/balance` command does not call an OAuth balance endpoint (`api.deepseek.com/user/balance` rejects the sign-in token with HTTP 401).
- Platform account summary (`@deepseek-ai/dsh-deepseek-account` `lib/index.js` `queries.balance`, engine `0.2.2-rc.5`): `GET https://platform.deepseek.com/api/v0/users/get_user_summary` with `x-dsh-auth-token: <token>` returns `{ code, msg, data: { biz_code, biz_msg, biz_data: { normal_wallets, bonus_wallets, total_costs } } }`, where each wallet entry carries `currency` (`"CNY"` or `"USD"`) and a decimal-string `balance` (matching `/^-?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i`, including scientific zero such as `"0E-16"`). `@deepseek-ai/dsh-client-ui-settings-account` (`AccountSection.tsx`, `formatBalance.ts`) displays `normal_wallets` (topped-up balance) and `bonus_wallets` (granted balance, rendered only when positive) separately.
- `llm-pi-ai` (`@deepseek-ai/dsh-llm-pi-ai`): mounted dormant until user settings supply third-party provider profiles.

### Models, context windows, and reasoning effort

`@deepseek-ai/dsh-llm-deepseek/lib/index.js:67-81` ships two default official catalog entries, both with a `1048576`-token context window (`defaultMaxTokens: 256000`, fallback context window `1000000`):

- `deepseek-flash` ("DeepSeek-V4.1-Flash", `inputModalities: ["text", "image"]`, `systemPromptUpdate: "in-history"`, `toolUpdate: "addition-only"`).
- `deepseek-v4-pro` ("DeepSeek-V4-Pro").

Valid `reasoningEffort` values are `off`, `low`, `high`, and `max` (`@deepseek-ai/dsh-llm-deepseek` defaults to `high`, `dsh-tui` defaults to `max`, and `thinking: "disabled"` restricts effort to `off`).

### Token usage, pricing estimates, and context occupancy

- Durable wire `TokenUsage` contract (`@deepseek-ai/dsh-llm/lib/types/types.d.ts:160-181`): every persisted usage object uses `{ inputTokens, outputTokens, totalTokens?, cacheReadTokens?, cacheWriteTokens?, reasoningTokens? }`. The three input buckets (`inputTokens`, `cacheReadTokens`, `cacheWriteTokens`) are mutually exclusive, with cached input already subtracted out of `inputTokens` by the DeepSeek adapter (`billed input = inputTokens + cacheReadTokens + cacheWriteTokens`).
- Billed usage events: total spend spans `assistant/message` (`data.usage`), retried `assistant/attempt` (raw `{ type: "chunk", time, chunk: { type: "usage", usage } }` inside `data.stream`, routed via the preceding `request/header`), and `compaction/summary` (`data.usage`), plus child subagent sessions.
- `dsh-tui` pricing estimates (`lib/types/deepseekPricing.js:107-116,154-174`): internally maps `TokenUsage` into four mutually exclusive bucket counters (`input`, `output`, `cacheRead`, `cacheWrite`) and computes cost as `input * inputMiss + cacheRead * inputHit + cacheWrite * inputMiss + output * output`. Rates are in CNY per 1M tokens for official API-key providers (`deepseek`, `deepseek-official`, `deepseek-vision`, skipping `deepseek-account`) on prefixes `deepseek-flash`, `deepseek-v4-flash`, and `deepseek-v4-flash-vision-exp`: off-peak `¥1.0` inputMiss / `¥0.02` inputHit / `¥4.0` output, and Beijing weekday peak (UTC+8 Mon-Fri 09:00-12:00 and 14:00-18:00) `¥2.0` / `¥0.04` / `¥8.0`.
- Context occupancy (`dsh-adapter/context-occupancy.js`): `dsh-tui` injects the `sessionProjections` Cordis service to read `contextPressure` (`projectedTokens ?? pressureTokens` divided by `contextWindow`), falling back to `lastUsage` (`input + cacheRead + cacheWrite`) divided by `request/context.contextWindow`.

### Telemetry and session log uploads

Two independent outbound reporting mechanisms ship in `dsh-base`:

- `@deepseek-ai/dsh-session-telemetry-otel` defaults to `mode: "FEEDBACK_ONLY"` (exports only after explicit user feedback to `https://dsh-otel-collector.deepseeksvc.com/v1/logs`, tagged with `$DSH_HOME/.anonymous-user-id`). Any non-empty `DSH_TELEMETRY_DISABLED` disables the row.
- `@deepseek-ai/dsh-session-log-deepseek` is enabled by default (`enabled: true`, `maxBytes: 8388608`). It attaches incremental `dsh_session_log` envelopes to official DeepSeek LLM requests and appends `session-log-deepseek/delivery-accepted` events to the local session log (observed live on `2026-12-02` on `deepseek-account` even with `DSH_TELEMETRY_DISABLED=1`).

## TUI runtime files and slash commands

Files stored under `~/.dsh-tui/` (`lib/types/utils/paths.js` and sibling preference modules):

| File | Purpose |
| --- | --- |
| `model.json` | Persisted `{ provider, model }` route selection (`modelPrefs.js`). |
| `effort.json` | Persisted `{ effort }` reasoning-effort choice (`effortPrefs.js`). |
| `permission.json` | Persisted `{ permission }` preset (yields to `DSH_PERMISSION_MODE` on launch). |
| `resume.txt` | Last active `dsh` session id used by bare `--resume`, `-c`, or `--continue`. |
| `onboarding.json` | First-run wizard completion (`{ completed: true, version: 1 }`). |
| `home.json` | One-shot workspace home seen marker (`{ seen: true }`). |
| `session-mounts.json` | Cross-process ledger of mounted non-subagent sessions (`[{ pid, startedAt, sessionIds }]`). Liveness is checked by PID (`process.kill(pid, 0)` plus Linux `/proc/<pid>/status` TGID) with no heartbeat timestamps. `session-mount-heartbeat.js` republishes the active set every 15s and clears it on clean exit. |
| `last-run.json` | Launch metadata used by the crash-retry safe-mode prompt. |
| `inject/` | Per-session Unix sockets (`<sessionId>.sock`) and `servers.json` (`[{ pid, sessionId, cwd, socketPath, startedAt }]`). |
| `agent-preset.json`, `theme.json`, `lang.json`, `settings.json` | Saved UI and agent-preset preferences. |

Interactive slash commands merge TUI-local commands (`lib/types/commands.js`) with DSH plugin-registered commands (such as `/permission` from `dsh-permission-presets` and `/plan` from `dsh-plan-mode`): `/new`, `/clear`, `/compact`, `/resume`, `/rename`, `/rewind`, `/tree`, `/fork`, `/export`, `/btw`, `/trace`, `/context`, `/status`, `/cost`, `/tokens`, `/balance`, `/model`, `/effort`, `/thinking`, `/permission`, `/plan`, `/preset`, `/add-dir`, `/hooks`, `/mcp`, `/skills`, `/plugin`, `/agents`, `/team`, `/jobs`, `/login`, `/logout`, `/provider`, `/settings`, `/doctor`, `/reload`, `/update`, `/kernel`.

## Undocumented behaviour and upstream doc drift

The following discrepancies were verified directly against installed source (`dsh` `0.2.2-rc.5`, `dsh-tui` `0.20.2`) and live probes (`2026-12-02`):

- `@deepseek-ai/dsh/docs/tool-catalog.md` states that `dsh-base` and the Web `standard` preset enable `apply_patch`. Both `dsh-base/cordis.patch.yml:300` and `dsh-web-app/presets/standard.patch.yml:31` actually set `applyPatch: false`.
- `dsh-command-compact` rejects arguments with `Usage: /compact (no arguments)`, but `dsh-tui` intercepts `/compact` locally (`Chat.js:3064-3065`) and calls `channel.compact()` with no arguments, so `/compact keep foo` triggers compaction without error or focus instructions.
- `docs/config-catalog.md` documents `@deepseek-ai/dsh-hooks-claude-code` and `@deepseek-ai/dsh-hooks-codex`, but neither package is shipped in `@deepseek-ai/dsh` `0.2.2-rc.5` or `dsh-tui` `0.20.2`.
- `dsh-tui run` (`cli/adapters/dsh/index.mjs`) hardcodes a `dsh` version allowlist ending at `0.2.1-rc.5` and fails with `ADAPTER_UNAVAILABLE` (exit `3`) against `0.2.2-rc.5`, even though interactive `dsh-tui` and `dsh --profile headless` both work on `0.2.2-rc.5`.
- Setting `DSH_TELEMETRY_DISABLED=1` disables `session-telemetry-otel` only. `dsh-session-log-deepseek` continues attaching `dsh_session_log` fields and writing `session-log-deepseek/delivery-accepted` events unless its own row is disabled or configured with `enabled: false`.
- Symlinking `$DSH_HOME/profiles/dsh-tui/node_modules` causes `dsh-app-boot`'s ESM hook to miss `@deepseek-ai/*` redirection because realpaths fall outside the profile directory.

## Negative evidence and unverified surfaces

Verified absent in `@deepseek-ai/dsh` `0.2.2-rc.5` and `@deepseek-harness-tui/dsh-tui` `0.20.2`:

- No built-in shell hook runner or settings-based hook script dispatch in the default `dsh-tui` profile.
- No CLI flags on interactive `dsh-tui` to set model, reasoning effort, or permission preset, and no environment variable override for `~/.dsh-tui` other than `HOME` (`USERPROFILE`).
- No `DSH_TRANSCRIPT_PATH` (or equivalent transcript path variable) injected into shell tool subprocesses by `dsh-shell-env`.
- No `OSC 7501` `state=blocked:kind=auth` path on the `dsh` backend (`purpose: "auth"` is emitted only by the experimental `codex` backend), and no `state=clear` emission on clean TUI exit.
- No tmux or screen DCS passthrough wrapping around OSC 7501 sequences.

Surfaces read in source only and not executed live on `2026-12-02`:

- `dsh --profile headless` live API execution and `--json` stream output (read directly from `dsh-headless/lib/`).
- `dsh-tui -- <prompt...>` and positional initial prompt submission, `/new`, `/clear`, `/fork`, and `/balance` live HTTP responses.
- `dsh-tui --backend claude` and `--backend codex` kernel adapters.
- `dsh` Web UI (`@deepseek-ai/dsh-web-app`) and Desktop compositions.
- `subagent_fork`, `timed` mode of `ask_user_question`, `exit_plan_mode`, `dsh-mcp-client` live servers, macOS `sandbox-exec`, and Windows `pwsh` / ACL sandbox runners.
