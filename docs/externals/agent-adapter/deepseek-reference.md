# DeepSeek Harness (`dsh-tui` and `dsh`) reference

Upstream protocol reference for DeepSeek Harness (`@deepseek-ai/dsh`) and its interactive terminal front end (`@deepseek-harness-tui/dsh-tui`). This page records what upstream ships and makes no claims about what RimZ supports.

| Field | Value |
| --- | --- |
| Upstream repositories | [deepseek-ai/deepseek-harness](https://github.com/deepseek-ai/deepseek-harness) (`@deepseek-ai/dsh`, MIT, `apps/cli`) and [ccch1mneyyy/dsh-TUI](https://github.com/ccch1mneyyy/dsh-TUI) (`@deepseek-harness-tui/dsh-tui`, MIT) |
| Refreshed against | `@deepseek-ai/dsh` `0.2.2-rc.5` and `@deepseek-harness-tui/dsh-tui` `0.20.2` (captured `2026-12-12`, Linux, Node.js `v26.12.1`; initial probes `2026-12-02`) |
| Installed source read | Compiled ESM modules, `.d.ts` declarations, and YAML bundle patches under `~/.local/lib/node_modules/@deepseek-ai/dsh/` and `~/.dsh/profiles/dsh-tui/node_modules/@deepseek-harness-tui/dsh-tui/` |
| Live isolated captures (`2026-12-12`) | 36 isolated scenario captures plus live negative probes (`/btw`, `web_fetch` under `read-only`, declined escalation, and delegated child question and permission refusals) on interactive `dsh-tui` `0.20.2` and `dsh` `0.2.2-rc.5` using `deepseek-account/deepseek-flash` (plus `deepseek-v4-pro` switches and child runs) and a grant-free/placeholder-grant sign-out expiry capture in a bootstrapped home |
| Live isolated probes (`2026-12-02`) | Interactive `dsh-tui` `0.20.2` on `dsh` `0.2.2-rc.5` under a throwaway `HOME` and `DSH_HOME` in a private tmux server with `pipe-pane` capture and a `cordis.patch.yml` observer plugin, covering `approval/request` waterfall pass-through, `ask_user_question` (`user-questions/request` and OSC 7501 `blocked:kind=question`), in-process subagent spawning, `/compact` (with and without arguments), `dsh-tui --resume <id>`, and Linux `pane_current_command` vs `/proc/<pid>/comm` |
| Bundled upstream docs | `@deepseek-ai/dsh/docs/` (`agent-lifecycle.md`, `tool-execution-pipeline.md`, `tool-catalog.md`, `config-catalog.md`, `persistence-catalog.md`). Where upstream docs and installed code or live probes disagree, this page follows the code and wire output and records the drift. |

## Architecture and binaries

DeepSeek Harness splits into two npm packages built on [Cordis](https://github.com/shigma/cordis) (`@deepseek-ai/cordis`), an inversion-of-control plugin and event framework. A DSH profile is a directory under `$DSH_HOME/profiles/<name>/` whose plugins are assembled at startup from YAML patch layers (profile composition). Most profiles build on `@deepseek-ai/dsh-base`, the shared core bundle that mounts sessions, persistence, LLM providers, sandboxing, permissions, compaction, instructions, skills, MCP, and baseline tools.

- `@deepseek-ai/dsh` (`0.2.2-rc.5`, Node `>=24.9.0`, binary `dsh`): the Cordis runtime, `dsh-base` bundle, session persistence store, LLM provider adapters, tool runtime, sandbox layer, approval and question services, subagent manager, and one-shot `headless` profile.
- `@deepseek-harness-tui/dsh-tui` (`0.20.2`, Node `^22.19 || >=24`, binaries `dsh-tui` and `dst`): the interactive React/Ink terminal front end installed into `$DSH_HOME/profiles/dsh-tui/` alongside a global delegating launcher.

### Launch delegation and process identity

Launching `dsh-tui` (or its alias `dst`) runs a launcher chain (`bin/dsh-tui.js`, `lib/types/dsh-adapter/host-entry.js`):

1. The global `dsh-tui` launcher on `PATH` checks whether `$DSH_HOME/profiles/dsh-tui/node_modules/@deepseek-harness-tui/dsh-tui/package.json` is readable (`profileReady` in `ccch1mneyyy/dsh-TUI@v0.20.2:bin/dsh-tui.js`, lines 600-603 and 1379-1386). If not, `bootstrapProfile()` runs `dsh plugin --profile dsh-tui add` to install it in place before spawning the profile copy; `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/boot/plugin-manager/src/operations.ts::runPluginCommand` calls `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/boot/app-boot/src/profile.ts::initProfile` only when `<profile>/package.json` is absent, and `initProfile` writes `package.json` (with `dsh.profile.bundles`), `cordis.patch.yml`, and `pnpm-workspace.yaml` only when each file is absent, leaving any pre-existing `cordis.patch.yml` untouched. Setting `DSH_TUI_NO_DELEGATE=1` skips delegation and runs the launcher copy directly.
2. By default, the profile launcher spawns `lib/types/dsh-adapter/host-entry.js`. That process loads the DSH profile composition in-process without invoking the `dsh` CLI binary.
3. If `DSH_TUI_HOST_ENTRY=0` is set, if a leading DSH host flag is passed, or if `host-entry.js` fails to boot, the profile launcher spawns `dsh --profile dsh-tui` instead.

Process naming differs by launch path:

- Both launcher processes (`bin/dsh-tui.js:43-49`, inline `writeFileSync('/proc/self/comm', 'dsh-tui')`) and `host-entry.js` (`lib/types/utils/processName.js`) set Linux `/proc/self/comm` to `dsh-tui`.
- The `dsh --profile dsh-tui` fallback process never calls `processName.js` or writes `/proc/self/comm`.
- Even when `/proc/<pid>/comm` is `dsh-tui`, Linux tmux `pane_current_command` still reports `node` because Node.js hosts the process (verified live on `2026-12-02` by writing `dsh-tui` to `/proc/self/comm` inside a tmux pane and reading both `/proc/<pid>/comm` and `#{pane_current_command}`).
- Sessions execute in-process inside the `dsh-tui` or `dsh` host process; neither package ships a background session daemon.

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
2. Leading DSH host flags, meaning those placed before a `--`, an unknown flag, a prompt word, or a path not taken as the workspace target, are forwarded verbatim and disable `host-entry.js` in favor of `dsh --profile` (`ccch1mneyyy/dsh-TUI@v0.20.2:bin/dsh-tui.js`, lines 1656-1721 and 1784-1798):
   - Value flags: `--profile <name>`, `--from-default-profile <name>`, `--patch <file>` (repeatable). Written without `=`, a leading host value flag takes the next token as its value even when that token is `--`.
   - Switches: `--dump-config`, `--dump-default-config`, `--dump-config-schema`, `-V` (and `--version` only when placed after another leading DSH host flag, because `argv[2] === '--version'` is intercepted in stage 1).
   - `--backend`, the resume flags, and the first workspace path (when `DSH_TUI_WORKSPACE_TARGET` is unset) do not end the leading host-flag prefix; a `--`, an unknown flag, a prompt word, or any other path does.
3. TUI options and positionals (`ccch1mneyyy/dsh-TUI@v0.20.2:bin/dsh-tui.js`, lines 1656-1758):
   - `--resume [id]`, `--resume=<id>`, `-c`, or `--continue`: resumes a session by id (`DSH_TUI_RESUME_SESSION`). With no id, it resumes the last session of the backend named by `--backend` or `DSH_TUI_BACKEND` (default `dsh`, read from `~/.dsh-tui/resume.txt`) and sets `DSH_TUI_RESUME_BACKEND` to that backend, exiting `1` if none is recorded. The last resume flag wins, so a later bare flag replaces an earlier id.
   - `--backend <id>`: sets `DSH_TUI_BACKEND` (exits `2` on invalid syntax); the last `--backend` wins.
   - `-- <prompt...>`: ends option and workspace-target parsing, except when it is taken as the value of a leading host value flag or of `--backend` (which then exits `2`). Placing `--` at `argv[2]` (for example, `dsh-tui -- run`) also bypasses stage 1 subcommand dispatch, and all trailing tokens pass through as prompt arguments.
   - Positional arguments: when `DSH_TUI_WORKSPACE_TARGET` is unset, `bin/dsh-tui.js` scans all non-flag positionals and consumes the first token that is an absolute path, a URL, or an existing path as `DSH_TUI_WORKSPACE_TARGET`. Remaining positionals form the initial prompt.

Interactive `dsh-tui` has no CLI flags for selecting a model, reasoning effort, or permission preset. Permission presets are controlled through `DSH_PERMISSION_MODE`, `~/.dsh-tui/permission.json`, or `/permission`. Model and reasoning effort have no dedicated environment variables and are controlled through `~/.dsh-tui/model.json`, `~/.dsh-tui/effort.json`, user settings, or `/model` and `/effort`.

### First-run overlays and unattended launch

On a fresh `dsh` boot without `--resume` (`dsh-adapter/plugin.js:3085-3117`), `dsh-tui` can open three full-screen overlays before chat input is ready:

- Workspace home (`openHomeOnBoot`): shown when `~/.dsh-tui/home.json` does not contain `{ "seen": true }` and no workspace target was given.
- Launchpad (`launchpadOnBoot`): shown unless `DSH_TUI_NO_LAUNCHPAD=1` is set.
- First-run onboarding wizard (`onboardingOnBoot`): shown when `~/.dsh-tui/onboarding.json` does not contain `{ "completed": true, "version": 1 }`.

Seeding both JSON files and setting `DSH_TUI_NO_LAUNCHPAD=1` opens directly into the interactive chat composer (verified live on `2026-12-02`).

Composer key bindings differ between Chat and Launchpad: on Chat (`ccch1mneyyy/dsh-TUI@v0.20.2:src/components/PromptInput.tsx`, lines 1868-1882, 2568-2590, 3001-3005, and 3643-3660), `Tab` queues a non-blank draft only while the channel is working (clearing the input), typing `Space` appends outside any pasted fold block so `Backspace` removes only that space rather than the fold block when the cursor sits at its end, and `Enter` submits when resting. On Launchpad (`ccch1mneyyy/dsh-TUI@v0.20.2:src/screens/Launchpad.tsx`, lines 1020-1125), `Tab` moves focus to the first fitted parameter chip or action button, typing `Space` inserts a space and returns focus to the input box (`onFocusChange(-1)`), `Backspace` deletes that space, and `Enter` submits instead of opening a parameter picker.

### One-shot `dsh headless`

`dsh --profile headless [options] [task...]` runs `@deepseek-ai/dsh-headless` (`lib/startup.js`, `lib/index.js`, `lib/json-stream-Dc3g2Bl1.js`) over `dsh-base` without the TUI or web server.

| Flag | Effect |
| --- | --- |
| `[task...]` | Task words joined by spaces. Pass `-` (as the only positional) or pipe non-TTY stdin to read the task from stdin. |
| `--json` | Emit newline-delimited JSON commit events on stdout instead of plain final text. |
| `--session-id <id>` | Adopt an existing persisted session. Refuses unknown ids, sessions with an `agentPreset`, subagent sessions (`origin === "subagent"`), or sessions whose header `cwd` is missing or differs from the current directory. When omitted, a fresh headless run mints `session-${randomUUID()}` (`deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/bundle/headless/src/index.ts`). |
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

`dsh` composes a profile from four ordered patch layers (`deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:apps/cli/src/profile-boot.ts::composeProfile`, `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/boot/app-boot/src/profile-context.ts::readProfilePatches`):

1. Bundle patches listed in the profile's `package.json` under `dsh.profile.bundles`.
2. Profile-level user patch at `$DSH_HOME/profiles/<name>/cordis.patch.yml` (for `dsh-tui`: `$DSH_HOME/profiles/dsh-tui/cordis.patch.yml`).
3. Home-level user patch at `$DSH_HOME/cordis.patch.yml` (machine-local overrides applied to every profile, outranking the per-profile patch).
4. CLI `--patch <file>` overlays in `argv` order, followed by a synthetic patch disabling `session-telemetry-otel` when `DSH_TELEMETRY_DISABLED` is non-empty.

`<profile>/cordis.yml` is not an input layer. `prepareProfile` overwrites it with an empty YAML list (`[]`) on every boot so the loader has a stable file anchor.

Each patch file is a YAML list whose items either update an existing row by `id` (replacing its whole `config`) or append rows with `- insert: [{ id, name, config?, disabled? }]`. `name` accepts an npm package specifier or a relative/absolute `.mjs` or `.js` module path resolved from the profile directory. `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:vendor/include/src/patch.ts::applyPatches` applies the combined patch list in order. A non-insert override reaches only a row already present or inserted earlier, nested group rows included. One with no `id`, an unknown `id`, or a `name` that differs from the target row's `name` is skipped with a warning.

An in-process ESM plugin exports `name` (string), `inject` (optional array of required Cordis service names, such as `[]` for pure event observers or `["agents", "sessionProjections"]` when reading live services), and `apply(ctx)`. It activates cleanly inside both `host-entry.js` and `dsh --profile dsh-tui` (verified live on `2026-12-02`). Plugins listed in `cordis.patch.yml` load unconditionally at profile boot with no hook-consent prompt or trust gate. `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:vendor/cordis/src/fiber.ts::FiberState` defines `DISPOSED = 4` and `UNLOADING = 5`. While a plugin's cleanup runs, `ctx.root.fiber.state` is `UNLOADING` if the whole root is being torn down and keeps its current state (normally `ACTIVE`, `2`) if only the plugin is disabled or reloaded; the root fiber never reaches `DISPOSED`. During process shutdown, `dsh-tui` bounds root disposal with `PROCESS_SHUTDOWN_TIMEOUT_MS = 5000` (`ccch1mneyyy/dsh-TUI@v0.20.2:src/dsh-adapter/process-exit.ts`).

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
| `agent/created` | Serial `(payload)` | `{ agent, source: "startup" \| "resume" \| "clear" \| "compact", signal? }`. Emitted once a newly created or resumed agent finishes per-agent setup. |
| `agent/disposed` | Broadcast `(payload)` | `{ agent }`. Emitted when an agent leaves the registry (on clean exit, `/new`, `/rewind`, or same-pane `/tree` `Ctrl+F` fork). |
| `agent/status` | Broadcast `(payload)` | `{ status: "idle" \| "running", agent }`. Emitted on turn start and turn completion. |
| `agent/inbox/claimed` | Broadcast `(payload)` | `{ agent, message: UserMessage, turn }`. Emitted when the loop claims a queued or mid-turn steered message inside an open turn. |
| `approval/request` | Waterfall `(req, next)` | `req`: `{ agent, toolName, callId?, reason?, displayReason?, signal? }`. Return a `Promise<ApprovalOutcome>` (`"allowed-once" \| "rejected" \| "cancelled" \| "unavailable"`) to claim the decision, or `return next()` with `{ prepend: true }` to observe without swallowing. |
| `user-questions/request` | Waterfall `(req, next)` | `req`: `{ questions: [{ id, question, detail?, header?, options?, multiSelect?, intent? }], agent?, signal?, wait? }`. Return `Promise<{ answers: [{ id, selected: string[], custom?: string }] }>` to claim the answer, or `return next()` with `{ prepend: true }` to observe without swallowing. |
| `subagent/start` | Broadcast `(info)` | `{ runId, provider, parentSessionId, id, local }`. `info.id` is the child `SessionId` (matching `childId` in parent `subagent/catalog`). |
| `subagent/end` | Broadcast `(info)` | `{ runId, provider, parentSessionId, id, local, stopReason, lastAssistantMessage? }`, paired with `subagent/start` by `runId`. `stopReason` is one of `completed`, `aborted`, `error`, `max-tokens`, or `refusal`. |
| `tools/pre-execute` | Waterfall `(exec, next)` | Tool call metadata (`token`, `callId`, `rootCallId`, `name`, `arguments`, `agent`, `signal`, `toolSet`, `deferContext`, `concludeTurn`). |
| `tools/post-execute` | Waterfall `(exec, result, next)` | Three parameters: `exec` (`ToolExecution`), `result` (`Readonly<ToolExecutionResult>`), and `next` (`() => Promise<PostToolDecision>`). Treating the second parameter as `next` throws a tool execution error because it is `result`. |

Tool execution ordering and error settlement verified from `@deepseek-ai/dsh-tools/lib/types/contracts.d.ts:163-213`, `@deepseek-ai/dsh-tools/lib/pipeline.js:46-57,158,546`, and `@deepseek-ai/dsh-agent-loop/lib/index.js:752-839,974`:

- `ToolExecution` carries no `turn_id`, and `dsh-agent-loop` together with `dsh-tools` awaits `Promise.allSettled(inFlight.values())` before appending `turn/end`, so no `tools/pre-execute` or `tools/post-execute` event fires for a prior turn after `turn/end`.
- `dsh-tools/lib/pipeline.js:46-57` batches concurrent calls only when `isConcurrencySafe === true`. Blocking ask and approval tools (`bash`, `edit`, `write`, `ask_user_question`, `exit_plan_mode`) run as exclusive barriers, so no sibling tool executes or finishes while a turn is waiting on an ask.
- Tool errors and approval rejections settle as `tool/result` (`isError: true`) rather than `turn/end` `error` (verified live on `2026-12-12`: declining an approval prompt writes `approval/decided` `rejected`, returns an error `tool/result`, and lets the turn continue to `turn/end` `completed`). LLM request errors occur outside tool waits, and aborting a waiting tool yields `turn/end` `aborted`, never `error`.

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
- Session logs are materialized lazily on fresh sessions (verified live on `2026-12-12` in `session_startup` and `turn_starts`): at `session_start`, `$DSH_HOME/sessions` does not exist yet on disk; by the first `turn_start`, `$DSH_HOME/sessions` exists with zero `session.v4.jsonl.zstd` files on disk until the first flush commits buffered rows. `findLog` (`deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/session/session-persistence-jsonl/src/index.ts`, lines 1575-1587) throws if the same session id appears in more than one project directory.

### File format: multi-frame concatenated Zstandard JSONL

Default compression is `zstd` (`session.v4.jsonl.zstd`), configurable to `none` (`session.v4.jsonl`). Each durable flush compresses its batch of newline-terminated JSON records as an independent Zstandard frame with a checksum and appends those bytes directly to the file. A live session log is therefore a multi-frame concatenated Zstandard stream (in the `2026-12-02` probe, one 95-line session spanned 44 concatenated Zstandard frames). Readers must use a streaming or multi-frame Zstandard decoder (Node's `zlib.zstdDecompressSync` decodes concatenated frames transparently).

Live session events buffer on a 200 ms timer (`LIVE_WRITE_BATCH_MAX_DELAY_MS` in `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/session/session-persistence-jsonl/src/storage.ts`, lines 36 and 274-281) with no flush at `turn/end`. `@deepseek-ai/dsh-session-checkpoint-policy` (`deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/session/session-checkpoint-policy/src/index.ts`, lines 64-82) awaits `sessions.flush` before `llm/stream`, before each top-level `tools/execute` body (so `ask_user_question` and `exit_plan_mode` `tool/call` records reach disk before waiting on user input), and on `agent/pre-step`.

#### Line 1: session header

```json
{"type":"session","version":4,"id":"3226eb74-5e12-4a5c-bd6d-c8f4c26cd51b","createdAt":1796234364900,"cwd":"/tmp/dsh-probe-live/ws","isSeeded":false,"delegationDepth":0,"agentPreset":"standard"}
```

Header fields (`dsh-session-persistence-jsonl/lib/index.js:844-846`): `type` (`"session"`), `version` (`4`), `id` (a UUID, or `session-<uuid>` from a fresh [headless run](#one-shot-dsh-headless)), `createdAt` (epoch ms), and `isSeeded` (boolean), plus `delegationDepth` (integer, `0` for root). Optional fields are `cwd`, `parentSession` (parent UUID for subagents and forks), `origin` (`"subagent"` on delegated children), and `agentPreset` (creation preset id, updated later by `agent-preset/selected` events; omitted on headless runs and on bare TUI compositions without a preset, `ccch1mneyyy/dsh-TUI@v0.20.2:src/dsh-adapter/channel/session-resume.ts`, line 504).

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
| `user/message` | `data` is a `UserMessage` (`id`, `role: "user"`, `content`, `source: { kind }`, where `kind` includes `user`, `compact-checkpoint`, `user-question-reply`, `model-selection`, `runtime-context`, `skill-catalog`, `time-context`, `subagent-settled` [carrying `form: "notice"`, `summary`, `stopReason`, `senderSessionId`], `agent-message`, `goal`, `hooks-claude-code`, `hooks-codex`). |
| `assistant/message` | `data`: `{ turn, step, message: { id, role: "assistant", content, source: { kind: "model", provider, model, ... } }, stream: AssistantStreamRecord[], usage?: TokenUsage, interrupted?: true }`. `message.content` holds `reasoning`, `text`, and `tool-call` blocks. `data.stream` mixes single `{ type: "chunk", time, chunk }` frames with packed delta records (`text-chunks`, `reasoning-chunks`, `tool-call-chunks`) carrying `time0` (epoch ms), `dt` (inter-chunk ms deltas), and `texts` or `args` string arrays. |
| `assistant/attempt` | `data`: `{ turn, step, stream: AssistantStreamRecord[] }` for a failed, retried, or cancelled attempt that committed no surface message. Carries no `provider`, `model`, or top-level `usage`. Billed usage (when reported) lives in a raw `{ type: "chunk", time, chunk: { type: "usage", usage: TokenUsage } }` entry inside `data.stream`, attributed to the preceding `request/header` route. |
| `tool/call`, `tool/result` | Tool invocation (`turn`, `step`, `callId`, `name`, `arguments`) and result (`turn`, `step`, `message: { id, role: "tool", toolCallId, content, isError, source }`, optional `error: { name, code, reason? }`, optional `meta`). |
| `request/header`, `request/context` | Model request config (`header.config: { provider, model, reasoningEffort, maxTokens }`, tool schemas, `reason`: `initial`, `resume`, `change`, or `series`) and context window (`provider`, `model`, `contextWindow`, `systemPromptUpdate`). `dsh-agent-loop` (`buildRequest`, `dsh-agent-loop/lib/index.js:1042-1057`) writes `request/header` only on the first step, when header config or tools change, or at a new request series, not before every turn or step. |
| `approval/asked`, `approval/decided` | Approval prompt (`id`, `toolName`, `callId?`, `reason?`) and resolution (`id`, `outcome`: `allowed-once`, `rejected`, `cancelled`, `unavailable`). |
| `permission/preset`, `sandbox/mode`, `approval/policy`, `plan/mode` | Folded policy state (`preset`, `mode`, `policy`, `active`; delegated children stamp `source: "delegation"` on `sandbox/mode` and `approval/policy`). |
| `model/selection`, `agent-preset/selected` | Durable route switch (`provider`, `model`, `reasoningEffort?`) and preset switch (`agentPreset`). In `dsh-tui`, `/model` writes two `model/selection` rows (`model-switch.js:46`, `model-actions.js:181`), first `{ provider, model }` without `reasoningEffort` and then `{ provider, model, reasoningEffort }` after applying the preferred effort (verified live on `2026-12-12`). |
| `compaction/start`, `compaction/summary`, `compaction/end`, `compaction/prune` | Compaction lifecycle (`compaction/end` carries optional `error` string when compaction fails, verified live on `2026-12-12`), summary payload plus billed `usage` (`TokenUsage`), and tool-result pruning markers. |
| `subagent/catalog`, `subagent/descriptor`, `subagent/model-selection-policy` | Parent catalog entry for a child (`childId`, `childCreatedAt`, `mode`, `label`, `name`), child descriptor (`mode`, `provider`, `label`, `agentProvider?`, `agentModel?`, `agentReasoningEffort?`, omitted when unset in `dsh-subagent/lib/index.js:1501-1508`; written at `seq: 0` for `spawn` children and immediately after `session/end-seed { inherited: true }` for `subagent_fork` children, verified live on `2026-12-12`), and model-selection policy. |
| `session/title`, `session/title-llm-request`, `session/end-seed` | Session title updates (`title`, `messageSeqs`, `source.kind`: `"fallback"`, `"provider"` with `provider`/`model` metadata such as `session-title-first-prompt-llm`, or `"user"` from `/rename` with `messageSeqs: []`), LLM title-generation request records (`titleProvider`, `messageSeqs`, `route`), and seed/adoption boundaries (`{}` on plain resume/adoption, `{ inherited: true }` on seeded forks and rewinds, verified live on `2026-12-12`). |
| `job/registered`, `job/settled` | Owned job lifecycle (`@deepseek-ai/dsh-jobs/lib/types/types.d.ts:20-60`), emitted for both foreground and background `bash` runs (verified live on `2026-12-12`): `jobId`, `owner`, `kind` (for example `"bash"`), `label`, `startedAt`, and optional `toolCall: { callId, rootCallId }`; `job/settled` adds `finishedAt`, `status` (`completed`, `killed`, or `failed`), `cause`, `producerReported`, and optional `detail` (such as `"exit code: 0"`). |
| `agent/inbox/spliced` | Queued message mutation (`target`: `"next-turn"` for follow-ups or `"next-step"` for `agent.steer` / `agent.inject`, `start`, `removedCount?`, `inserted`, `outcome?`). |
| `command/run`, `command/done` | Registry slash command execution and completion (`commandId`, `name`, `args`, `kind`). |
| `session-log-deepseek/delivery-accepted` | Incremental upload acknowledgement (`sessionId`, `sessionFormatVersion`, `throughSeq`). |

### Resume, fork, `/new`, and `/clear` behavior

- Resume (`dsh-tui --resume <sessionId>`, verified live on `2026-12-02` and `2026-12-12`): adopts the existing session directory and appends directly to the same `session.v4.jsonl.zstd` file as new Zstandard frames. No new session file is created. `seq` and `turn` numbers continue monotonically (for example, `seq: 77` to `seq: 78` and `turn: 3` to `turn: 4`), and DSH appends a `session/end-seed` (`{}`) boundary event directly through `handle.append` (bypassing the 200 ms live batch timer; `deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/core/agent-loop/src/index.ts`, lines 705-710 and 805-812) before emitting `agent/created` (`source: "resume"`), except when the log already ends in `session/end-seed` (`deepseek-ai/deepseek-harness@dsh-v0.2.2-rc.5:packages/core/session/src/index.ts`, lines 730-731). When resuming a session killed mid-turn at a pending tool call or `ask_user_question` (verified live on `2026-12-12` in `resume_clears_ask`), adoption synthesizes `tool/result` (`id: "interrupted-tool-result-<callId>-<seq>"`, `isError: true`, `error: { name: "ToolOutcomeUnknownError", code: "TOOL_OUTCOME_UNKNOWN" }`), `step/end`, `turn/end { reason: { kind: "interrupted" } }`, and `session/end-seed {}` before emitting `agent/created` (`source: "resume"`). Switching back to a session still mounted live in the same `dsh-tui` process (`/agentview` or `/resume`) instead runs `adoptLive` (`ccch1mneyyy/dsh-TUI@v0.20.2:src/dsh-adapter/channel/session-resume.ts`, lines 431-434, and `src/dsh-adapter/channel/session-live-adoption.ts`, lines 36-132), rebinding the UI in place without restoring from disk, appending `session/end-seed`, or creating an agent. The handle left is parked if running or holding a user message, else disposed. The `tui/session-switch` and `tui/session-switched` events around the switch reach only plugins admitted as verified Components (`src/dsh-adapter/decision-guard.ts`).
- Fork (`/fork` vs `/tree` `Ctrl+F`): `/fork` creates a detached seeded copy (`parentSession` pointing to the source session, `isSeeded: true`, `session/end-seed { inherited: true }`) without switching the foreground pane. In `/tree`, pressing `Ctrl+F` forks in the same pane (`sessionTree.js`, `compat/liveSession.js:178`, verified live on `2026-12-12` in `same_pane_fork`), copying parent history up to the selected node, appending `session/end-seed { inherited: true }` (and, when sliced inside an open turn, a child `turn/end` with `reason: { kind: "aborted", reason: { kind: "user" } }`), disposing the parent (`agent/disposed`), and promoting the seeded child (`agent/created` with `parentSession`).
- `/rewind` (verified live on `2026-12-12` in `conversation_rewind`): disposes the parent session (`agent/disposed`) and promotes a new seeded forked session (`parentSession`, `isSeeded: true`, `session/end-seed { inherited: true }`) back to the selected turn so the edited prompt runs on the new session id.
- `/new` (`Chat.js:3012-3040`, verified live on `2026-12-12` in `fresh_clear`): calls `channel.newSession()`, disposing the previous session (`agent/disposed`) and creating a fresh unseeded session id while keeping the previous session persisted on disk for `/resume`.
- `/clear` (`Chat.js:3042-3054`, `channel/core/compose.js:996-999`): calls `channel.clear()`, clearing the visible TUI transcript rows without switching session id.

## Compaction

Context compaction is provided by three plugins in `dsh-base` and the `standard` preset:

- `@deepseek-ai/dsh-compaction-tool-result-pruner` runs first when mounted. It replaces oversized older `tool/result` records (`thresholdChars: 8192`, `headChars: 4096`, `tailChars: 1024`) with a `compaction/prune` event and a replacement `tool/result` carrying `surfaceOp: { op: "replace", startSeq, endSeq }`.
- `@deepseek-ai/dsh-compaction-basic` performs automatic and manual conversation summarization (`auto: true`, `thresholdRatio: 0.8`, `headroomTokens: 65536`, `retainRatio: 0.16`). Automatic compaction triggers on `agent/pre-step` (context pressure against `thresholdTokens = floor(min(contextWindow * thresholdRatio, contextWindow - reservedCompletionTokens - headroomTokens))`, `dsh-compaction-basic/lib/index.js:128-132`), `agent/request` (model switch), and `agent/request-error` (`CONTEXT_WINDOW_EXCEEDED`). It computes two token counts over shadowed nodes (`dsh-compaction-basic/lib/index.js:576-601`): route-weighted `shadowedRouteTokenCount` (used to refuse any summary that is not strictly smaller than the replaced range) and heuristic `shadowedTokenCount` (persisted on `compaction/summary`). Compaction always appends to the same session id and `session.v4.jsonl.zstd` file and never rotates session files.
- `@deepseek-ai/dsh-compaction-image-offload` replaces oldest images with placeholders (`image/offload`) when an image-capable route rejects a request as over its image budget.

### Manual `/compact` behavior (TUI vs registry command)

Live probing on `2026-12-02` and `2026-12-12` showed two distinct code paths for `/compact`:

- Default `dsh-tui` local path (`screens/Chat.js:3055-3067`, `dsh-adapter/channel/compaction.js:56-59`): when `compaction-basic` is mounted (`capabilities().compact.route === "local"`), `dsh-tui` intercepts `/compact` in the composer and calls `channel.compact()` with zero arguments. Any trailing arguments (such as `/compact keep foo`) are silently ignored, and compaction runs immediately without logging `command/run` or `command/done`. While `state.working` is true, `dsh-tui` refuses `/compact` with a warning toast.
- Registry command fallback (`@deepseek-ai/dsh-command-compact/lib/index.js:10,50`): used only when `compact.route === "registry"` (or outside `dsh-tui`). This path rejects any arguments with `Usage: /compact (no arguments)`.

### Durable compaction event sequence

Captured live on `2026-12-02` and `2026-12-12` in `session.v4.jsonl.zstd`:

1. `compaction/start`: `{ compactionId, sourceCommandId?, turn: number | null }` (`turn` is `null` for manual compaction and the 1-based turn number for automatic compaction).
2. `compaction/summary`: `{ compactionId, sourceCommandId?, summary, rawOutput, llmStreamCall, shadowedRange: { start, end }, shadowedSeqs, shadowedTokenCount, provider, model, maxTokens, usage }`. Its `usage` field uses the standard `TokenUsage` schema (`inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens`, `totalTokens`) for the summarization LLM call.
3. Replacement `user/message`: `data.source` is `{ kind: "compact-checkpoint", compactionId, sourceCommandId? }` and `data.content` wraps the summary in `<compacted-summary>...</compacted-summary>`. Top-level `surfaceOp` is `{ op: "replace", startSeq, endSeq }`, and `sourceEventSeqs` lists `[startSeq, summarySeq, ...shadowedSeqs]`.
4. `compaction/end`: `{ compactionId, sourceCommandId?, turn: number | null, error? }`. When a summary fails to shrink context (for example, `"summary is not smaller than the shadowed content (...)"`, observed live on `2026-12-12` in `child_compaction`), no `compaction/summary` or replacement checkpoint is written and `compaction/end` carries the `error` string.

## Subagents

The `standard` preset mounts two in-process delegation providers and a shared control layer (`@deepseek-ai/dsh-subagent`, `dsh-subagent-spawn-in-process`, `dsh-subagent-fork-in-process`, `dsh-tool-subagent`, `dsh-tool-subagent-control`):

- `subagent` (`provider: "spawn"`): creates a fresh in-process child session (`isSeeded: false`). In the `standard` preset, `modelSelection` and `modelDiscovery` (`list_subagent_models`) are enabled.
- `subagent_fork` (`provider: "fork"`): creates a seeded child session inheriting parent history (`isSeeded: true`) without model-selection fields so KV cache prefixes stay aligned.
- Control tools: `list_agents`, `send_message`, `wait_agent` (`interrupt_agent` is disabled in `standard` via `interrupt: false`).

Verified live on `2026-12-02` and `2026-12-12` for in-process `subagent` (`spawn`) and `subagent_fork` (`fork`) children:

- Child session files land in the same project-key directory as the parent: `$DSH_HOME/sessions/<projectKey(parentCwd)>/<childId>/session.v4.jsonl.zstd` alongside a child `session.lock`.
- The child header stamps `parentSession: "<parentId>"`, `origin: "subagent"`, `delegationDepth: 1` (incremented per level), `isSeeded` (`false` for `spawn`, `true` for `fork`), `cwd: "<parentCwd>"`, and `agentPreset: "standard"`.
- Delegated children inherit `sandbox/mode` (`source: "delegation"`) and `approval/policy: { policy: "never", source: "delegation" }` (`dsh-subagent` `child-agent.js`, verified live on `2026-12-12` in `child_refusals_probe` and `child_permission_probe`). `ask_user_question` fails synchronously with `UserQuestionError` (`code: "DELEGATED_CALLER"`) and emits no `user-questions/request` (verified live on `2026-12-12`). `ApprovalService.decide` (`@deepseek-ai/dsh-user-approval/lib/index.js:200`) returns `"rejected"` synchronously without dispatching `approval/request` whenever `effectivePolicy === "never"`, causing sandbox escalation to throw `SandboxEscalationError` (`code: "SANDBOX_ESCALATION_REJECTED"`, `@deepseek-ai/dsh-sandbox/lib/index.js:184`). Because delegated children cannot raise parent-visible approval or question waits, no child wait exists for child exit to clear.
- For `spawn` children, child `seq: 0` is `subagent/descriptor` `{ version: 3, mode: "continuable", provider: "spawn", label, agentProvider?, agentModel?, agentReasoningEffort? }` (`agentReasoningEffort` is optional in `dsh-subagent/lib/types/descriptor.d.ts:74` and omitted when `agentOptions.reasoningEffort` is undefined in `dsh-subagent/lib/index.js:1501-1508`, as in `child_compaction`, `child_lifecycle_states`, and `child_stop_outcome`). For `subagent_fork` children (verified live on `2026-12-12` in `subagent_turn_dedup`), the child log replays the inherited parent rows first, then writes `session/end-seed { inherited: true }`, `subagent/descriptor { version: 3, mode: "continuable", provider: "fork", label, agentProvider?, agentModel?, agentReasoningEffort? }`, `sandbox/mode`, and `approval/policy`.
- The parent logs `subagent/catalog` `{ version: 3, childId, childCreatedAt, mode: "continuable", label, name }`.
- Cordis emits live `subagent/start` (`{ runId, provider, parentSessionId, id, local: true }`) and `subagent/end` (`{ runId, provider, parentSessionId, id, local: true, stopReason, lastAssistantMessage }`), where `id` equals `childId`. Both `stopReason: "completed"`, `stopReason: "error"` (child route missing credentials), and `stopReason: "aborted"` were captured live on `2026-12-12`.
- `dsh` emits no `parked_on_background` turn end. A parent that spawns a child without calling `wait_agent` finishes its turn with `turn/end` `completed` while the child continues running; when a child settles (`subagent/end`), `dsh` auto-delivers a `user/message` (`source: { kind: "subagent-settled", form: "notice", summary, stopReason, senderSessionId }`) to the parent, starting a new parent turn if the parent is idle (verified live on `2026-12-12` in `parent_parked_child`).
- Pressing `Escape` in the main chat aborts only the parent's `wait_agent` call while the child continues running. Stopping a running child from the Subagent Dashboard (`Ctrl+A`, `Enter`, `x`; `SubagentDetailScene.js:285-289`) writes child `turn/end` (`reason: { kind: "aborted", reason: { kind: "parent" } }`) and emits `subagent/end` (`stopReason: "aborted"`, verified live on `2026-12-12` in `interrupted_subagent`).
- The `standard` preset mounts an isolated `compaction-basic` instance inside each agent scope (`@deepseek-ai/dsh-web-app/presets/standard.patch.yml:72-88`), so delegated children compact their own session logs independently with no compaction events appended to the parent log (verified live on `2026-12-12` in `child_compaction`).
- Neither `dsh-base` nor the `standard` preset ships a yielding background REPL script surface (the optional `ptc` preset's `run_code` executes synchronously per call).

## Permissions, sandboxing, and approval flow

### Permission presets and plan mode

`@deepseek-ai/dsh-permission-presets` bundles two independent policy planes (`sandbox/mode` and `approval/policy`) into named presets (`dsh-base/cordis.patch.yml`, `dsh-permission-presets/lib/index.js:53-62`):

| Preset | `sandbox/mode` | `approval/policy` | Notes |
| --- | --- | --- | --- |
| `read-only` | `read-only` | `ask` | No writable roots. |
| `workspace-write` | `workspace-write` | `ask` | Default in `dsh-base`. Writes restricted to workspace root and `--add-dir` / extra roots. |
| `danger-full-access` | `danger-full-access` | `never` | Unconfined execution, no approval prompts. |
| `auto` (experimental) | `danger-full-access` | `ask` | Registered dynamically by `@deepseek-ai/dsh-experimental-auto-review` (`never` on delegated children). Not mounted in `dsh-base` or `dsh-tui`, session-only, never persisted across launches (`mode-permission-actions.js:384`), and rejected by `DSH_PERMISSION_MODE`. Even when mounted (`dsh-experimental-auto-review/lib/index.js:565-598`), the classifier intercepts `tools/pre-execute` before `approval/request` is dispatched rather than settling a pending approval. |

Initial preset precedence on a fresh session (`mode-permission-actions.js:374-420`, `permissionPrefs.js:14`):

1. `DSH_PERMISSION_MODE` environment variable (`read-only`, `workspace-write`, or `danger-full-access`, outranking persisted preferences).
2. `~/.dsh-tui/permission.json` (`{ "permission": "<preset>" }`), unless the saved preset is `auto` or absent from the mounted roster.
3. Composition default (`workspace-write`).

Resumed sessions retain the policy folded from their own session log (`permission/preset`, `sandbox/mode`, `approval/policy`). Neither `dsh` nor `dsh-tui` has a workspace folder-trust prompt or folder-trust gate.

Plan mode (`@deepseek-ai/dsh-plan-mode/lib/index.js:196-235,304-308,358-390`) is orthogonal to sandbox and approval state. Between turns (no open turn), `/plan` appends `command/run`, `plan/mode { active: true }`, and `command/done` immediately before `turn/start` (verified live on `2026-12-12` in `plan_approval`). During an open turn, `/plan` queues the change and appends `plan/mode` at the next accepted `agent/pre-step`. Active plan mode injects planning guidance into the system prompt and progressively admits `exit_plan_mode`. Calling `exit_plan_mode` (verified live on `2026-12-12`) submits the plan through `ctx.userQuestions.ask` (`id: "plan-review"`, `header: "Plan review"`, `question: "Approve this plan and leave plan mode?"`, `intent.kind: "plan-review"`, options `Approve` and `Keep planning`) and queues `plan/mode { active: false }` for the next accepted `agent/pre-step` on approval.

### Linux sandboxing

`dsh-sandbox`, `dsh-sandbox-local`, and `dsh-bash-sandbox` enforce `read-only` and `workspace-write` for `bash` calls using bubblewrap (`bwrap`) or Landlock on Linux (`sandbox-exec` on macOS, ACL restricted-token runner on Windows). If no sandbox backend can start on the host (for example, inside an outer unprivileged bubblewrap sandbox that blocks nested user namespaces), `bash` fails closed with `SandboxUnavailableError` (`code: "SANDBOX_UNAVAILABLE"`, verified live on `2026-12-02`).

### Approval and user-question pipelines

- Tool approvals (`@deepseek-ai/dsh-user-approval`): tools invoke `ApprovalService.request` only when an operation requires escalation beyond the active sandbox policy (under `danger-full-access`, tools execute unconfined without calling `request`). Under `read-only` (verified live on `2026-12-12` in `permission_waiting` and `edit_permission`), `bash` runs once inside the sandbox and fails with an escalation retry hint, and `edit` fails with `FsError` (`code: "FS_SANDBOX_DENIED"`), before retrying with `sandbox_permissions` escalation. When `request` is called, it requires an open turn, appends `approval/asked`, dispatches the `approval/request` waterfall, and appends `approval/decided` (`allowed-once`, `rejected`, `cancelled`, or `unavailable`). Declining an escalation writes `approval/decided` (`outcome: "rejected"`), returns an error `tool/result` (`SandboxEscalationError`, `SANDBOX_ESCALATION_REJECTED`), and allows the turn to continue and complete (verified live on `2026-12-12` in `denial_probe`). If `approval/policy` is `never` when an escalation is requested (such as in a sandboxed headless run or a delegated subagent), `request` returns `rejected` without dispatching `approval/request`. If no handler answers, it fails closed with `unavailable`. `web_fetch` and `web_search` (`@deepseek-ai/dsh-tool-web/lib/index.js:338,838`) set `isConcurrencySafe: () => true` and run under `read-only` without invoking `ApprovalService.request` (verified live for `web_fetch` on `2026-12-12` in `network_permission_probe`).
- User questions (`@deepseek-ai/dsh-user-questions`, `@deepseek-ai/dsh-tool-ask-user`): `ask_user_question` dispatches the `user-questions/request` waterfall and requires at least one question entry carrying required `id` and `question` string fields (`dsh-tool-ask-user/lib/index.js:226-243`, `dsh-user-questions/lib/index.js:51,677`); no separate detail-free question notification event exists. Default `mode` is `legacy` (blocks until answered or cancelled, returning `{"answers":[...]}` in `tool/result`). `dsh-tui` mounts `toolAskUser` exclusively in `mode: "legacy"` (`dsh-adapter/plugin.js:1049`) and never mounts `registerTimedAskUser` (`dsh-tool-ask-user/lib/index.js:64`), so opt-in `mode: "timed"` (default 120s timeout unless `timeout: -1`, returning `{ pending: true, callId, message }` in `tool/result` on timeout and steering a late reply as a `user/message` with `source: { kind: "user-question-reply", callId, outcome: "answered" }`) and queued/pending timed questions do not occur in `dsh-tui`.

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
- `records:` maps `<scope>/<id>` keys to tagged objects (`dsh-credentials-local/lib/index.js:236-263`: either `{ kind: "api-key", key?, env? }` or `{ kind: "grant", payload }`). `@deepseek-ai/dsh-deepseek-account` stores its OAuth grant under `deepseek-account-platform/default` (`{ kind: "grant", payload: { version: 1, token, issuer } }`) and its device UUID under `deepseek-account-platform/device` (`{ kind: "grant", payload: { id } }`). No email, plan tier, or expiry timestamp is stored in the local grant record. Expiry is detected on HTTP 401 or top-level JSON envelope `code` 40003 (`AccountUnauthorizedError`, `dsh-deepseek-account/lib/index.js:332,374`). Both `/auth logout deepseek-account` (`DeepSeekAccount.signOut`, `dsh-deepseek-account/lib/index.js:1320-1340`) and unauthorized expiry (`DeepSeekAccount.expireCredential`, `dsh-deepseek-account/lib/index.js:1148-1165`) call `LocalCredentialProvider.deleteRecord("deepseek-account-platform/default")` (lines 1330 and 1155), atomically rewriting `.credentials.yaml` in place (mode `0600`) to remove `deepseek-account-platform/default` while retaining `deepseek-account-platform/device`. Right after `deleteRecord`, `expireCredential` emits `deepseek-account/session-expired` (line 1156) and `deepseek-account/signed-out` (line 1158), and `signOut` emits `deepseek-account/signed-out` (line 1334). The installed RimZ DeepSeek plugin (`crates/rimz/src/agents/adapters/deepseek/plugin.mjs`) forwards neither Cordis event, so no hook fires (verified live on `2026-12-12` in `signed_out`). `dsh-tui` boots and emits `agent/created` cleanly with no `.credentials.yaml` present (verified live on `2026-12-12`).

Built-in provider routes in `dsh-base`:

- `deepseek-official` (`@deepseek-ai/dsh-llm-deepseek-api-key`): default route in `dsh-base` (`deepseek-flash`), authenticates with `DEEPSEEK_API_KEY`. `dsh-tui`'s `/balance` command (`lib/types/deepseekBalance.js`) queries `GET https://api.deepseek.com/user/balance` (or `<DEEPSEEK_BASE_URL>/user/balance`) using this API key.
- `deepseek-account` (`@deepseek-ai/dsh-llm-deepseek-account`): OAuth account route stored in `$DSH_HOME/.credentials.yaml` under `records["deepseek-account-platform/default"]`, authenticates via the `x-dsh-auth-token` header. `dsh-tui`'s `/balance` command does not call an OAuth balance endpoint (`api.deepseek.com/user/balance` rejects the sign-in token with HTTP 401).
- Platform profile and account summary (`@deepseek-ai/dsh-deepseek-account/lib/index.js:427-492`, engine `0.2.2-rc.5`): `queries.profile` calls `GET https://platform.deepseek.com/auth-api/v0/users/current` with `x-dsh-auth-token: <token>` and parses the object under `data.biz_data` (the same envelope as the balance answer), `{ id, email, mobile, mobile_number, id_profile: { name, picture } }` with `id` optional and nullable, into `{ id, avatarUrl, name, contact }` (read in source, not probed live). `queries.balance` calls `GET https://platform.deepseek.com/api/v0/users/get_user_summary` with `x-dsh-auth-token: <token>` and returns `{ code, msg, data: { biz_code, biz_msg, biz_data: { normal_wallets, bonus_wallets, total_costs } } }`, where each wallet entry carries `currency` (`"CNY"` or `"USD"`) and a decimal-string `balance` (matching `/^-?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i`, including scientific zero such as `"0E-16"`). `@deepseek-ai/dsh-client-ui-settings-account` (`AccountSection.tsx`, `formatBalance.ts`) displays `normal_wallets` (topped-up balance) and `bonus_wallets` (granted balance, rendered only when positive) separately. DeepSeek platform accounts are prepaid-wallet only: neither endpoint exposes subscription plan tiers, subscription vs metered billing modes, 5-hour/weekly/other/per-model rate-limit windows, weekly allowance capacities, extra-credits add-ons, enterprise gateway spend limits, or lapsed-subscription entitlement states.
- `llm-pi-ai` (`@deepseek-ai/dsh-llm-pi-ai`): mounted dormant until user settings supply third-party provider profiles.

### Models, context windows, and reasoning effort

`@deepseek-ai/dsh-llm-deepseek/lib/index.js:67-81` ships two default official catalog entries, both with a `1048576`-token context window (`defaultMaxTokens: 256000`, fallback context window `1000000`):

- `deepseek-flash` ("DeepSeek-V4.1-Flash", `inputModalities: ["text", "image"]`, `systemPromptUpdate: "in-history"`, `toolUpdate: "addition-only"`).
- `deepseek-v4-pro` ("DeepSeek-V4-Pro").

Valid `reasoningEffort` values are `off`, `low`, `high`, and `max` (`@deepseek-ai/dsh-llm-deepseek` defaults to `high`, `dsh-tui` defaults to `max`, and `thinking: "disabled"` restricts effort to `off`). `@deepseek-ai/dsh-llm-deepseek/lib/index.js:589-595,1770-1784` always maps reasoning onto named `reasoningEffort` values (even `thinking: "enabled"` defaults to `"high"`), so no separate boolean thinking-on-without-named-effort surface exists. No fast-mode toggle or fast-mode pricing tier exists in `dsh` `0.2.2-rc.5` or `dsh-tui` `0.20.2`.

### Token usage, pricing estimates, and context occupancy

- Durable wire `TokenUsage` contract (`@deepseek-ai/dsh-llm/lib/types/types.d.ts:160-181`): every persisted usage object uses `{ inputTokens, outputTokens, totalTokens?, cacheReadTokens?, cacheWriteTokens?, reasoningTokens? }`. The three input buckets (`inputTokens`, `cacheReadTokens`, `cacheWriteTokens`) are mutually exclusive, with cached input already subtracted out of `inputTokens` by the DeepSeek adapter (`billed input = inputTokens + cacheReadTokens + cacheWriteTokens`). On `deepseek-account/deepseek-flash` (verified live on `2026-12-12` in `context_fill`), the API populates `inputTokens` (cache miss) and `cacheReadTokens` (cache hit) while reporting `cacheWriteTokens: 0` even on initial cache creation.
- Billed usage events: total spend spans `assistant/message` (`data.usage`), retried `assistant/attempt` (raw `{ type: "chunk", time, chunk: { type: "usage", usage } }` inside `data.stream`, routed via the preceding `request/header`), and `compaction/summary` (`data.usage`), plus child subagent sessions.
- `dsh-tui` pricing estimates (`lib/types/deepseekPricing.js:107-116,154-174`): internally maps `TokenUsage` into four mutually exclusive bucket counters (`input`, `output`, `cacheRead`, `cacheWrite`) and computes cost as `input * inputMiss + cacheRead * inputHit + cacheWrite * inputMiss + output * output`. Rates are in CNY per 1M tokens for official API-key providers (`deepseek`, `deepseek-official`, `deepseek-vision`, skipping `deepseek-account`) on prefixes `deepseek-flash`, `deepseek-v4-flash`, and `deepseek-v4-flash-vision-exp`: off-peak `¥1.0` inputMiss / `¥0.02` inputHit / `¥4.0` output, and Beijing weekday peak (UTC+8 Mon-Fri 09:00-12:00 and 14:00-18:00) `¥2.0` / `¥0.04` / `¥8.0`.
- Context occupancy (`dsh-adapter/context-occupancy.js`): `dsh-tui` injects the `sessionProjections` Cordis service to read `contextPressure` (`projectedTokens ?? pressureTokens` divided by `contextWindow`, where `projectedTokens` projects post-compaction surface tokens), falling back to `lastUsage` (`input + cacheRead + cacheWrite`) divided by `request/context.contextWindow`. `dsh-agent-loop` logs `request/context` with the active route's `contextWindow` before the first model stream, with no single provider-wide fallback window across official and `llm-pi-ai` routes.
- Absent telemetry counters in `dsh-tui`: neither `dsh-base` nor `dsh-tui` mounts `@deepseek-ai/dsh-workspace-changes` (mounted only in `@deepseek-ai/dsh-web-app/cordis.patch.yml`, verified live on `2026-12-12` in `tool_progress` with zero `workspace/changes` rows) or `@deepseek-ai/dsh-session-stats` (whose `SessionStatsProjection` folds `llmMs`, `toolMs`, `ttftMs`, `decodeMs`, and `decodeTokens` without cumulative session wall duration). No v4 event or Cordis projection in `dsh-tui` exposes prompt-cache TTL/expiry timestamps, cumulative session wall-vs-API duration counters, or cumulative lines-added/lines-removed counters.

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
| `session-mounts.json` | Cross-process ledger of mounted non-subagent sessions (`{ version, owners: [{ pid, startedAt, sessionIds }] }`), where `pid` is the innermost Node host's `process.pid` (`ccch1mneyyy/dsh-TUI@v0.20.2:src/sessionMounts.ts`, line 546). Liveness is checked by PID (`process.kill(pid, 0)` plus Linux `/proc/<pid>/status` TGID) with no heartbeat timestamps. `session-mount-heartbeat.js` republishes the active set every 15s and clears it on clean exit. |
| `last-run.json` | Launch metadata used by the crash-retry safe-mode prompt. |
| `inject/` | Per-session Unix sockets (`<sessionId>.sock`) and `servers.json` (`[{ pid, sessionId, cwd, socketPath, startedAt }]`), recording the innermost Node host's `process.pid` (`ccch1mneyyy/dsh-TUI@v0.20.2:src/dsh-adapter/inject-channel.ts`, line 275). |
| `agent-preset.json`, `theme.json`, `lang.json`, `settings.json` | Saved UI and agent-preset preferences. |

Interactive slash commands merge TUI-local commands (`lib/types/commands.js`) with DSH plugin-registered commands (such as `/permission` from `dsh-permission-presets` and `/plan` from `dsh-plan-mode`): `/new`, `/clear`, `/compact`, `/resume`, `/rename`, `/rewind`, `/tree`, `/fork`, `/export`, `/btw`, `/trace`, `/context`, `/status`, `/cost`, `/tokens`, `/balance`, `/model`, `/effort`, `/thinking`, `/permission`, `/plan`, `/preset`, `/add-dir`, `/hooks`, `/mcp`, `/skills`, `/plugin`, `/agents`, `/team`, `/jobs`, `/login`, `/logout`, `/provider`, `/settings`, `/doctor`, `/reload`, `/update`, `/kernel`, `/exit` (aliases `/quit`, `/q`; `commands.js:105-107`, `Chat.js:3365-3368`, verified live on `2026-12-12` in `clean_exit`). Pressing `Ctrl+C` twice on an empty idle input also exits cleanly (`Chat.js:2009-2206`).

Notable TUI-local command behaviors verified in source and live captures (`2026-12-12`):

- `/thinking` (`commands.js:76`, `Chat.js:3200-3206`): opens a local overlay toggling thinking-block display visibility (`thinkingVisible`) with no Cordis event or v4 session-log row.
- `/btw <question>` (`Chat.js:4145-4178`, `dsh-adapter/sideQuestion.js:162-198`, verified live on `2026-12-12` in `side_question`): answers a tool-free side question in memory in the `btw` side panel or overlay over a transient read-through proxy (`sideBranchOf`), emitting zero Cordis lifecycle or subagent events, zero v4 session-log rows, and zero extra session files.
- There is no `/fast` mode command and no hookless `/review` rollout command.

## Undocumented behaviour and upstream doc drift

The following discrepancies were verified directly against installed source (`dsh` `0.2.2-rc.5`, `dsh-tui` `0.20.2`), live probes (`2026-12-02`), and isolated captures (`2026-12-12`):

- `@deepseek-ai/dsh/docs/tool-catalog.md` states that `dsh-base` and the Web `standard` preset enable `apply_patch`. Both `dsh-base/cordis.patch.yml:300` and `dsh-web-app/presets/standard.patch.yml:31` actually set `applyPatch: false`.
- `dsh-command-compact` rejects arguments with `Usage: /compact (no arguments)`, but `dsh-tui` intercepts `/compact` locally (`Chat.js:3064-3065`) and calls `channel.compact()` with no arguments, so `/compact keep foo` triggers compaction without error or focus instructions.
- `docs/config-catalog.md` documents `@deepseek-ai/dsh-hooks-claude-code` and `@deepseek-ai/dsh-hooks-codex`, but neither package is shipped in `@deepseek-ai/dsh` `0.2.2-rc.5` or `dsh-tui` `0.20.2`.
- `dsh-tui run` (`cli/adapters/dsh/index.mjs`) hardcodes a `dsh` version allowlist ending at `0.2.1-rc.5` and fails with `ADAPTER_UNAVAILABLE` (exit `3`) against `0.2.2-rc.5`, even though interactive `dsh-tui` and `dsh --profile headless` both work on `0.2.2-rc.5`.
- Setting `DSH_TELEMETRY_DISABLED=1` disables `session-telemetry-otel` only. `dsh-session-log-deepseek` continues attaching `dsh_session_log` fields and writing `session-log-deepseek/delivery-accepted` events unless its own row is disabled or configured with `enabled: false`.
- Symlinking `$DSH_HOME/profiles/dsh-tui/node_modules` causes `dsh-app-boot`'s ESM hook to miss `@deepseek-ai/*` redirection because realpaths fall outside the profile directory.

## Negative evidence and unverified surfaces

Verified absent in `@deepseek-ai/dsh` `0.2.2-rc.5` and `@deepseek-harness-tui/dsh-tui` `0.20.2`:

- No built-in shell hook runner or settings-based hook script dispatch in the default `dsh-tui` profile, and no hook-consent gate (Cordis plugins from `cordis.patch.yml` load unconditionally).
- No background session daemon or daemon-owned session lifecycle.
- No workspace folder-trust prompt or folder-trust gate.
- No CLI flags on interactive `dsh-tui` to set model, reasoning effort, or permission preset, and no environment variable override for `~/.dsh-tui` other than `HOME` (`USERPROFILE`).
- No `DSH_TRANSCRIPT_PATH` (or equivalent transcript path variable) injected into shell tool subprocesses by `dsh-shell-env`.
- No `OSC 7501` `state=blocked:kind=auth` path on the `dsh` backend (`purpose: "auth"` is emitted only by the experimental `codex` backend), no `state=clear` emission on clean TUI exit, and no tmux or screen DCS passthrough wrapping around OSC 7501 sequences.
- No per-request start record before every turn or step (`request/header` appends only on initial/resume, change, or series boundaries), no safety-classifier outage surface, no hookless `/review` rollout record, no fast-mode toggle or pricing tier, no boolean thinking-on-without-named-effort state, and no Cordis event or v4 record for `/btw` side questions.
- No `tools/pre-execute` or `tools/post-execute` events after `turn/end`, no sibling tool execution concurrently with an exclusive ask or approval barrier, no `turn/end` `error` retiring an open ask, and no `parked_on_background` turn end.
- No approval prompt for `web_fetch` or `web_search` under `read-only`, no mounted auto-review settlement of a pending approval in `dsh-tui`, no mounted timed or queued `ask_user_question` in `dsh-tui`, no separate detail-free question notification event, and no delegated-child questions or approval prompts.
- No session-file rotation on compaction, no yielding background REPL script surface in `dsh-tui`, no prompt-cache TTL or expiry countdown, no cumulative session wall-vs-API elapsed counters, and no `workspace/changes` or cumulative lines-changed counters in `dsh-tui`.
- No subscription plans, billing-mode toggles, 5-hour/weekly/other/per-model rate-limit windows, weekly allowance capacities, extra-credits add-ons, enterprise gateway spend limits, or lapsed-subscription entitlement states in `@deepseek-ai/dsh-deepseek-account`.

Surfaces read in source only and not executed live on `2026-12-02` or `2026-12-12`:

- `dsh --profile headless` live API execution and `--json` stream output (read directly from `dsh-headless/lib/`).
- `dsh-tui -- <prompt...>` and positional initial prompt submission, `/clear`, `/fork`, `/balance` live HTTP responses, and `GET https://platform.deepseek.com/auth-api/v0/users/current`.
- `dsh-tui --backend claude` and `--backend codex` kernel adapters.
- `dsh` Web UI (`@deepseek-ai/dsh-web-app`) and Desktop compositions.
- `dsh-mcp-client` live servers, macOS `sandbox-exec`, and Windows `pwsh` / ACL sandbox runners.

## Element sources

Mapping from each catalog observation element applicable to DeepSeek to the upstream surface section in this page (or `no upstream surface` with a cited source where `@deepseek-ai/dsh` `0.2.2-rc.5` and `@deepseek-harness-tui/dsh-tui` `0.20.2` expose no such surface) and its check scenario when observed in the support report, `untested: <category>` when anchored and checked but unobserved, or empty for `no upstream surface` rows and elements without a catalog check ([Element sources](../../contributing/agent-adapters.md#element-sources)).

| Element | Upstream surface | Scenario |
| --- | --- | --- |
| `state.card_before_first_prompt` | `agent/created` on profile boot ([In-process Cordis plugin seam](#in-process-cordis-plugin-seam), [Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics)) | `session_startup` |
| `state.hand_started_session` | `agent/created`, `session/event`, and `session.v4.jsonl.zstd` headers on interactive `dsh-tui` launch ([In-process Cordis plugin seam](#in-process-cordis-plugin-seam), [Directory layout and path encoding](#directory-layout-and-path-encoding), [Line 1: session header](#line-1-session-header)) | |
| `state.resumed_session_attaches` | `dsh-tui --resume <id>`, `agent/created` (`source: "resume"`), and `session/end-seed` (`{}`) ([Interactive `dsh-tui` and `dst`](#interactive-dsh-tui-and-dst), [Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Resume, fork, `/new`, and `/clear` behavior](#resume-fork-new-and-clear-behavior)) | `resume_session` |
| `state.daemon_session_tracked` | no upstream surface: sessions run in-process with no background session daemon ([Launch delegation and process identity](#launch-delegation-and-process-identity), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.turn_starts` | `session/event` `turn/start` and `user/message` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `turn_starts` |
| `state.prompt_shown` | `user/message` (`source.kind: "user"`) text at `turn/start` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `turn_starts` |
| `state.mid_turn_description_updates` | `agent/inbox/claimed` and `agent/inbox/spliced` (`target: "next-step"` or `"next-turn"`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `mid_turn_steer` |
| `state.turn_ends` | `session/event` `turn/end` (`reason.kind: "completed"`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `turn_ends` |
| `state.turn_error_label` | `session/event` `turn/end` (`reason.kind: "error"`, `reason.error.message` / `reason.error.code`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `turn_error` |
| `state.turn_limit_outcome` | `session/event` `turn/end` (`reason.kind: "max-tokens"`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `turn_limit` |
| `state.denial_vs_interrupt` | `turn/end` (`reason.kind: "aborted"` vs `"error"` / `"blocked"`; no provider denial or refusal was triggered on `0.20.2`, as declining an approval ends the turn `completed`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | untested: no trigger (declining an approval ends completed) |
| `state.pre_tool_activity` | `tools/pre-execute` (`name`, `callId`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics)) | `pre_tool_progress` |
| `state.current_tool` | `tools/pre-execute` (`name`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics)) | `pre_tool_progress` |
| `state.tool_call_counted` | `tools/post-execute` and `tool/call` / `tool/result` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `tool_progress` |
| `state.tool_loop_warning` | `tools/pre-execute`, `tools/post-execute`, and `tool/call` carrying `name` and `arguments` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: reader gap |
| `state.tool_effect_phase` | `tools/pre-execute` and `tools/post-execute` tool `name` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Built-in tools in the `standard` preset](#built-in-tools-in-the-standard-preset)) | `tool_progress` |
| `state.manual_compact_starts` | `session/event` `compaction/start` (`turn: null`) ([Manual `/compact` behavior (TUI vs registry command)](#manual-compact-behavior-tui-vs-registry-command), [Durable compaction event sequence](#durable-compaction-event-sequence)) | `manual_compact` |
| `state.compaction_finishes` | `session/event` `compaction/summary` and `compaction/end` ([Durable compaction event sequence](#durable-compaction-event-sequence)) | `manual_compact` |
| `state.clean_session_exit` | `agent/disposed` on `/exit`, `/quit`, `/q`, or double `Ctrl+C` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [TUI runtime files and slash commands](#tui-runtime-files-and-slash-commands)) | `clean_exit` |
| `state.closed_daemon_reaped` | no upstream surface: sessions run in-process with no background session daemon ([Launch delegation and process identity](#launch-delegation-and-process-identity), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.hookless_turn_error` | durable `turn/end` (`reason.kind: "error"`) in `session.v4.jsonl.zstd` ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured (plugin always installed) |
| `state.no_request_alert` | no upstream surface: `request/header` appends only on initial, resume, change, or series boundaries rather than before every turn or step ([Core durable event vocabulary](#core-durable-event-vocabulary), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.follows_fresh_clear` | `/new` emitting `agent/disposed` and `agent/created` for a fresh unseeded session id ([Resume, fork, `/new`, and `/clear` behavior](#resume-fork-new-and-clear-behavior)) | `fresh_clear` |
| `state.follows_same_pane_fork` | `/tree` `Ctrl+F` emitting `agent/disposed` and `agent/created` (`parentSession`, `isSeeded: true`, `session/end-seed { inherited: true }`) ([Resume, fork, `/new`, and `/clear` behavior](#resume-fork-new-and-clear-behavior)) | `same_pane_fork` |
| `state.follows_compact_rotation` | no upstream surface: compaction appends to the same session id and `session.v4.jsonl.zstd` file without rotating session files ([Compaction](#compaction), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.rewind_updates_card` | `/rewind` disposing the parent (`agent/disposed`) and promoting a seeded forked session under a new session id (`agent/created`, `session/end-seed { inherited: true }`) ([Resume, fork, `/new`, and `/clear` behavior](#resume-fork-new-and-clear-behavior)) | untested: not captured |
| `state.model_live_switches` | `model/selection`, `request/header`, `request/context`, and `assistant/message` (`message.source.model`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Models, context windows, and reasoning effort](#models-context-windows-and-reasoning-effort)) | `model_switch` |
| `state.reasoning_effort` | `request/header` (`header.config.reasoningEffort`) and `model/selection` (`reasoningEffort`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Models, context windows, and reasoning effort](#models-context-windows-and-reasoning-effort)) | `turn_ends` |
| `state.thinking_label` | no upstream surface: `/thinking` only toggles local display visibility and reasoning always maps onto named `reasoningEffort` values ([Models, context windows, and reasoning effort](#models-context-windows-and-reasoning-effort), [TUI runtime files and slash commands](#tui-runtime-files-and-slash-commands), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.fast_mode_live` | no upstream surface: no fast-mode toggle exists in `dsh` or `dsh-tui` ([Models, context windows, and reasoning effort](#models-context-windows-and-reasoning-effort), [TUI runtime files and slash commands](#tui-runtime-files-and-slash-commands), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.session_title_description` | `session/title` (`title`, `source.kind`: `"fallback"`, `"provider"`, or `"user"` from `/rename`) ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `state.usage_limit_pauses` | `session/event` `turn/end` (`reason.kind: "error"`) on an upstream rate or usage limit error ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: no trigger (needs empty-wallet API key or provider rate limit) |
| `state.overload_pauses` | `session/event` `turn/end` (`reason.kind: "error"`) on an upstream server or overload error ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: no trigger (needs empty-wallet API key or provider rate limit) |
| `state.late_tool_ignored` | no upstream surface: `ToolExecution` carries no `turn_id` and `dsh-agent-loop` awaits all in-flight tools before emitting `turn/end` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.editing_phase` | `tools/pre-execute` and `tools/post-execute` for `write` and `edit` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Built-in tools in the `standard` preset](#built-in-tools-in-the-standard-preset)) | `tool_progress` |
| `state.non_edit_progress` | `tools/pre-execute` and `tools/post-execute` for non-edit tools (`read`, `bash`, `grep`, `glob`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Built-in tools in the `standard` preset](#built-in-tools-in-the-standard-preset)) | `tool_progress` |
| `state.hookless_review_settles` | no upstream surface: `dsh` and `dsh-tui` emit no hookless `/review` rollout record ([TUI runtime files and slash commands](#tui-runtime-files-and-slash-commands), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.manual_compact_releases` | `session/event` `compaction/end` (`turn: null`) after manual `/compact` ([Durable compaction event sequence](#durable-compaction-event-sequence)) | untested: not captured |
| `state.safety_outage_pauses` | no upstream surface: `dsh` exposes no safety-classifier outage surface ([Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.side_question_isolated` | no upstream surface: `/btw` answers in memory over a transient read-through proxy with zero Cordis events, zero v4 log rows, and zero session files ([TUI runtime files and slash commands](#tui-runtime-files-and-slash-commands), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.live_permission_mode` | no upstream surface ([Core durable event vocabulary](#core-durable-event-vocabulary), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.session_end_reason` | no upstream surface: `agent/disposed` carries no end reason ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `state.request_retry` | no upstream surface ([Core durable event vocabulary](#core-durable-event-vocabulary), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `live_figures.context_fill` | `assistant/message` `usage` (`inputTokens`, `cacheReadTokens`, `cacheWriteTokens`) against `request/context.contextWindow` ([Core durable event vocabulary](#core-durable-event-vocabulary), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.context_window_size` | `request/context` (`contextWindow`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.compaction_point_scale` | `dsh-compaction-basic` `thresholdTokens` (`thresholdRatio: 0.8`, `headroomTokens: 65536`) against `request/context.contextWindow` ([Compaction](#compaction), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `live_figures.post_compaction_estimate` | `sessionProjections` `contextPressure.projectedTokens`, `compaction/summary`, and replacement `user/message` (`compact-checkpoint`) ([Durable compaction event sequence](#durable-compaction-event-sequence), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `live_figures.latest_fresh_input` | `assistant/message` `usage.inputTokens` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.latest_output_tokens` | `assistant/message` `usage.outputTokens` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.latest_cache_read` | `assistant/message` `usage.cacheReadTokens` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.latest_cache_write` | `TokenUsage.cacheWriteTokens` on `assistant/message` `usage` (`0` on `deepseek-flash`; populated on cache-write routes) ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `live_figures.session_token_totals` | summed `TokenUsage` across `assistant/message`, `assistant/attempt` stream usage chunks, and `compaction/summary` ([Core durable event vocabulary](#core-durable-event-vocabulary), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.session_cache_hit` | `cacheReadTokens` vs `inputTokens + cacheReadTokens + cacheWriteTokens` across `TokenUsage` records ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.prompt_cache_countdown` | no upstream surface: no v4 record or Cordis projection exposes a prompt-cache TTL or expiry ceiling ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `live_figures.session_elapsed_times` | no upstream surface: `dsh-session-stats` is not mounted in `dsh-tui` and tracks no cumulative session wall-vs-API elapsed counters ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `live_figures.session_lines_changed` | no upstream surface: `dsh-workspace-changes` is not mounted in `dsh-base` or `dsh-tui` and no lines-added/lines-removed counter is recorded ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `live_figures.live_session_cost` | `assistant/message`, `assistant/attempt`, and `compaction/summary` `TokenUsage` plus active `(provider, model)` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `live_figures.default_window_fill` | no upstream surface: `request/context` logs per-route `contextWindow` before the first model stream, with no single provider-wide fallback window ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | |
| `history.details_effort_tokens` | `session.v4.jsonl.zstd` `TokenUsage` records and `request/header` (`reasoningEffort`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `history.replay_finds_transcript` | `$DSH_HOME/sessions/<projectKey>/<sessionId>/session.v4.jsonl.zstd` and `header.id` ([Directory layout and path encoding](#directory-layout-and-path-encoding), [Line 1: session header](#line-1-session-header)) | `context_fill` |
| `history.replay_readable_messages` | `user/message`, `assistant/message`, `tool/call`, and `tool/result` rows with `surfaceOp` ([Lines 2+: session event envelope](#lines-2-session-event-envelope), [Core durable event vocabulary](#core-durable-event-vocabulary)) | `tool_progress` |
| `history.stats_outside_rimz` | `$DSH_HOME/sessions/*/*/session.v4.jsonl.zstd` persisted for every session ([Directory layout and path encoding](#directory-layout-and-path-encoding), [File format: multi-frame concatenated Zstandard JSONL](#file-format-multi-frame-concatenated-zstandard-jsonl)) | `outside_rimz_spend` |
| `history.spend_project_origin` | line-1 session `header.cwd` ([Directory layout and path encoding](#directory-layout-and-path-encoding), [Line 1: session header](#line-1-session-header)) | `spend_project_origin` |
| `history.historical_input_output` | `assistant/message`, `assistant/attempt`, and `compaction/summary` `inputTokens` and `outputTokens` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `history.historical_cache_reads` | `assistant/message`, `assistant/attempt`, and `compaction/summary` `cacheReadTokens` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `history.historical_cache_writes` | `TokenUsage.cacheWriteTokens` across `session.v4.jsonl.zstd` billed records (`0` on `deepseek-flash`; populated on cache-write routes) ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `history.model_spend_dollars` | per-record `(provider, model)` and `TokenUsage` across `session.v4.jsonl.zstd` ([Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | `context_fill` |
| `history.fast_mode_pricing` | no upstream surface: no fast-mode pricing tier exists in `dsh` or `dsh-tui` ([Models, context windows, and reasoning effort](#models-context-windows-and-reasoning-effort), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `history.spend_dedup` | `message.id`, `compactionId`, and `session/end-seed { inherited: true }` on seeded forks and rewinds ([Core durable event vocabulary](#core-durable-event-vocabulary), [Resume, fork, `/new`, and `/clear` behavior](#resume-fork-new-and-clear-behavior)) | untested: not captured |
| `history.subagent_historical_spend` | child `session.v4.jsonl.zstd` logs (`origin: "subagent"`, `parentSession`) in the parent's project bucket ([Subagents](#subagents), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `history.stats_tool_counts` | `tool/call` and `tool/result` rows in `session.v4.jsonl.zstd` ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `history.model_tokens_per_sec` | `assistant/message` `usage.outputTokens` with `data.stream` `time0`/`dt` timestamps and `step/start` to `assistant/message` `time` ([Lines 2+: session event envelope](#lines-2-session-event-envelope), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `account.provider_login_id` | `GET https://platform.deepseek.com/auth-api/v0/users/current` returning `{ id, email, mobile, id_profile }` (`dsh-deepseek-account` `queries.profile`) ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks)) | untested: reader gap (RimZ does not make the profile read) |
| `account.subscription_plan` | no upstream surface: DeepSeek platform accounts are prepaid-wallet only with no subscription plan tiers ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.billing_mode` | no upstream surface: both built-in DeepSeek routes (`deepseek-official` and `deepseek-account`) are prepaid/pay-as-you-go with no subscription billing mode ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.signed_out_status` | `$DSH_HOME/.credentials.yaml` `records["deepseek-account-platform/default"]` removal via `deleteRecord` and `deepseek-account/signed-out` / `deepseek-account/session-expired` Cordis events on sign-out or HTTP 401 / code 40003 expiry ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks)) | `signed_out` |
| `account.five_hour_window` | no upstream surface: platform account endpoints expose no 5-hour rate-limit window ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.weekly_window` | no upstream surface: platform account endpoints expose no weekly rate-limit window ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.other_duration_windows` | no upstream surface: platform account endpoints expose no rolling quota windows ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.model_sub_limit` | no upstream surface: platform account endpoints expose no per-model rate-limit sub-windows ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.extra_credits` | no upstream surface: platform accounts carry prepaid `normal_wallets` and `bonus_wallets` only, with no subscription extra-credits add-on ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.gateway_spend_limit` | no upstream surface: platform account endpoints expose no enterprise gateway spend cap ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.weekly_allowance_size` | no upstream surface: platform accounts have no subscription plans or weekly allowance capacities ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.lapsed_subscription` | no upstream surface: platform accounts have no subscription entitlement or lapsed-subscription state ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `account.credential_change_isolation` | no upstream surface: platform accounts expose no subscription quota windows to isolate across credential switches ([Providers, credentials, and balance checks](#providers-credentials-and-balance-checks), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.waiting_clears` | `approval/decided` and `user-questions/request` waterfall settlement ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `ask_answered` |
| `asks.permission_waiting` | `approval/request` waterfall and `approval/asked` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `permission_waiting` |
| `asks.shell_permission_listed` | `approval/request` for `bash` escalation (`toolName`, `reason`) ([Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `permission_waiting` |
| `asks.edit_permission_listed` | `approval/request` for `edit` or `write` escalation (`toolName`, `reason`) ([Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `edit_permission` |
| `asks.network_permission_listed` | no upstream surface: `web_fetch` and `web_search` run under `read-only` without invoking `ApprovalService.request` ([Approval and user-question pipelines](#approval-and-user-question-pipelines), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.auto_review_settles` | no upstream surface: `dsh-experimental-auto-review` is unmounted in `dsh-tui` and intercepts `tools/pre-execute` before `approval/request` rather than settling a pending approval ([Permission presets and plan mode](#permission-presets-and-plan-mode), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.plan_approval_waiting` | `exit_plan_mode` calling `user-questions/request` (`id: "plan-review"`, `intent.kind: "plan-review"`) ([Permission presets and plan mode](#permission-presets-and-plan-mode)) | `plan_approval` |
| `asks.question_waiting` | `user-questions/request` (`questions[]`) and OSC 7501 `blocked:kind=question` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `question_waiting` |
| `asks.question_context_shown` | `user-questions/request` (`questions[].question`, `header`) and preceding `assistant/message` text ([Approval and user-question pipelines](#approval-and-user-question-pipelines), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `asks.question_options_shown` | `user-questions/request` `questions[].options[]` (`label`, `description`) ([Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `question_waiting` |
| `asks.multi_select_marked` | `user-questions/request` `questions[].multiSelect` ([Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `multi_question` |
| `asks.extra_questions_count` | `user-questions/request` `questions[]` length ([Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `multi_question` |
| `asks.queued_questions_listed` | no upstream surface: `dsh-tui` mounts `ask_user_question` only in blocking `legacy` mode and never mounts `registerTimedAskUser` ([Approval and user-question pipelines](#approval-and-user-question-pipelines), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.plain_reply_not_ask` | `turn/end` (`reason.kind: "completed"`) without `approval/request` or `user-questions/request` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics)) | `turn_ends` |
| `asks.unrelated_tool_keeps_ask` | no upstream surface: blocking ask and approval tools execute as exclusive pipeline barriers with no concurrent sibling tool calls ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.pane_answers_recorded` | `user-questions/request` waterfall response (`answers[]`), `approval/decided` (`outcome`), and `tool/result` (`{"answers":[...]}`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | untested: not captured |
| `asks.error_retires_ask` | no upstream surface: tool and approval rejections return an error `tool/result`, LLM errors occur outside tool waits, and aborting a wait ends `aborted` rather than `error` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.parked_keeps_ask` | no upstream surface: `dsh` emits no `parked_on_background` turn end and holds no open ask across a completed turn ([Subagents](#subagents), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.resume_clears_stale_ask` | `dsh-tui --resume <id>` synthesizing `TOOL_OUTCOME_UNKNOWN`, `turn/end` (`interrupted`), and `agent/created` (`source: "resume"`) ([Resume, fork, `/new`, and `/clear` behavior](#resume-fork-new-and-clear-behavior)) | `resume_clears_ask` |
| `asks.child_permission_attributed` | no upstream surface: delegated children pin `approval/policy: "never"` and reject escalations synchronously without dispatching `approval/request` ([Subagents](#subagents), [Approval and user-question pipelines](#approval-and-user-question-pipelines), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.child_question_ask_id` | no upstream surface: `ask_user_question` rejects delegated children synchronously with `DELEGATED_CALLER` and emits no `user-questions/request` ([Subagents](#subagents), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.untrusted_folder_guidance` | no upstream surface: `dsh` and `dsh-tui` have no workspace folder-trust prompt or gate ([Permission presets and plan mode](#permission-presets-and-plan-mode), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.hook_trust_consent` | no upstream surface: plugins in `cordis.patch.yml` load unconditionally at profile boot with no hook-consent gate ([In-process Cordis plugin seam](#in-process-cordis-plugin-seam), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.detail_free_question_waits` | no upstream surface: `ask_user_question` requires `questions` with `id` and `question` fields, `exit_plan_mode` supplies a fixed review question, and no separate detail-free question notification exists ([Approval and user-question pipelines](#approval-and-user-question-pipelines), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `asks.permission_tool` | `approval/request` waterfall (`toolName`, no typed target) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | `permission_waiting` |
| `asks.plan_body` | no upstream surface (`exit_plan_mode` submits a fixed `user-questions/request` review prompt without a plan-body payload: [Permission presets and plan mode](#permission-presets-and-plan-mode), [Approval and user-question pipelines](#approval-and-user-question-pipelines)) | |
| `subagents.child_appears_at_start` | `subagent/start` (`{ runId, provider, parentSessionId, id, local }`) and parent `subagent/catalog` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Subagents](#subagents)) | `native_subagent` |
| `subagents.child_settles_on_stop` | `subagent/end` (`{ runId, provider, parentSessionId, id, stopReason, lastAssistantMessage }`) ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Subagents](#subagents)) | `native_subagent` |
| `subagents.interrupted_child_stops` | `subagent/end` (`stopReason: "aborted"`) and child `turn/end` (`reason.kind: "aborted"`, `reason.reason.kind: "parent"`) on Subagent Dashboard abort ([Subagents](#subagents)) | `interrupted_subagent` |
| `subagents.child_name_or_type` | `subagent/catalog` (`name`, `label`) and child `subagent/descriptor` (`label`, `provider`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Subagents](#subagents)) | untested: not captured |
| `subagents.child_task_description` | parent `tool/call` arguments for `subagent` / `subagent_fork`, `subagent/catalog.label`, and child initial `user/message` ([Core durable event vocabulary](#core-durable-event-vocabulary), [Subagents](#subagents)) | untested: not captured |
| `subagents.child_model` | child `subagent/descriptor` (`agentProvider`, `agentModel`), `request/header`, and `assistant/message` ([Core durable event vocabulary](#core-durable-event-vocabulary), [Subagents](#subagents)) | untested: not captured |
| `subagents.child_effort` | child `subagent/descriptor` (`agentReasoningEffort`) and `request/header` (`reasoningEffort`) ([Core durable event vocabulary](#core-durable-event-vocabulary), [Subagents](#subagents)) | untested: not captured |
| `subagents.child_own_tokens` | child `session.v4.jsonl.zstd` `assistant/message` `usage` and `compaction/summary` `usage` ([Subagents](#subagents), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `subagents.child_lifecycle_states` | child `session/event` (`turn/start`, `turn/end`, `tool/call`, `tool/result`), `tools/pre-execute`, `tools/post-execute`, and `subagent/end` ([Key Cordis events and waterfall semantics](#key-cordis-events-and-waterfall-semantics), [Subagents](#subagents)) | untested: not captured |
| `subagents.child_stop_outcome` | `subagent/end` (`stopReason`: `"completed"`, `"error"`, `"aborted"`, `"max-tokens"`, etc.) ([Subagents](#subagents)) | `child_stop_outcome` |
| `subagents.child_tool_credit` | child `tools/pre-execute` / `tools/post-execute` (with child `agent.id` / `agent.session.id`) and child `tool/call` / `tool/result` ([Session and agent handles on Cordis events](#session-and-agent-handles-on-cordis-events), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `subagents.child_compacting_isolated` | child-scoped `compaction/start` and `compaction/end` in the child's own session log ([Subagents](#subagents), [Durable compaction event sequence](#durable-compaction-event-sequence)) | untested: not captured |
| `subagents.replayed_turn_deduped` | `subagent_fork` child log replaying parent rows before `session/end-seed { inherited: true }` and `subagent/descriptor` ([Subagents](#subagents), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `subagents.child_dollar_cost` | child `session.v4.jsonl.zstd` `TokenUsage` and route metadata ([Subagents](#subagents), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `subagents.parent_parked_on_child` | `subagent/start` with parent `turn/end` (`completed`) while the delegated child continues running ([Subagents](#subagents), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `subagents.parked_parent_settles` | `subagent/end` and auto-delivered parent `user/message` (`source.kind: "subagent-settled"`) starting the follow-up parent turn ([Subagents](#subagents), [Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `subagents.background_shells_listed` | `job/registered` (`jobId`, `kind`, `label`, `startedAt`, `toolCall`) in `session.v4.jsonl.zstd` ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `subagents.background_shell_removed` | `job/settled` (`jobId`, `finishedAt`, `status`, `cause`, `detail`) in `session.v4.jsonl.zstd` ([Core durable event vocabulary](#core-durable-event-vocabulary)) | untested: not captured |
| `subagents.background_script_shown` | no upstream surface: `dsh-base` and `standard` ship no yielding background REPL script tool ([Subagents](#subagents), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `subagents.heading_count_and_cost` | `subagent/start`, `subagent/catalog`, and child `session.v4.jsonl.zstd` `TokenUsage` ([Subagents](#subagents), [Token usage, pricing estimates, and context occupancy](#token-usage-pricing-estimates-and-context-occupancy)) | untested: not captured |
| `subagents.child_compaction_count` | child-scoped `compaction/summary` and `compaction/end` in the child's own session log ([Subagents](#subagents), [Durable compaction event sequence](#durable-compaction-event-sequence)) | untested: not captured |
| `subagents.child_clears_parent_wait` | no upstream surface: delegated children cannot raise parent-visible approval or question waits, so no child wait exists for child exit to clear ([Subagents](#subagents), [Negative evidence and unverified surfaces](#negative-evidence-and-unverified-surfaces)) | |
| `subagents.child_reported_outcome` | `subagent/end` (`stopReason`: `"completed"`, `"error"`, `"aborted"`, `"max-tokens"`, etc.) ([Subagents](#subagents)) | `interrupted_subagent` |
| `control.interrupt_confirmed` | `Escape` producing `turn/end` (`reason.kind: "aborted"`, `reason.reason.kind: "user"`) ([Core durable event vocabulary](#core-durable-event-vocabulary)) | `denial_vs_interrupt` |
