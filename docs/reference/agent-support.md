# Agent support

RimZ has a built-in adapter for eighteen coding agents. Each adapter reads the agent's verified hooks, transcripts, or local files, and turns the available signals into the sidebar card, `rimz asks`, spend figures, and launch argv. The agent CLI runs stock, you answer it in its own UI, and the provider's web, desktop, and mobile apps keep working. This page answers, per agent: what the card shows, which files and flags RimZ touches, and where the gaps are. How the adapter boundary works is [the agent model](../internals/agents/model.md).

Each agent sits in a support tier. The tier is how much the author runs it day to day. Every agent in every tier is wired against its documented surface and covered by tests, and an experimental agent can still carry a wide surface, as the [compatibility matrix](#the-compatibility-matrix) shows.

| Tier | Agents | What to expect |
| --- | --- | --- |
| Supported | Claude Code, Codex | Wired end to end and run constantly. |
| Alpha | Pi, OpenCode | Close behind the supported pair. |
| Experimental | Antigravity, Copilot, Droid, Amp, Kiro CLI, Qwen Code, Qoder, Kimi Code, Grok Build, Hermes Agent, OMP, Muse Code, MiniMax Code, DeepSeek | Mostly works. Expect the occasional bug and [report it](https://github.com/rimio-ai/rimz/issues). |

RimZ tracks each agent's latest release. Where a feature needs a minimum agent version, this page names it next to the feature.

## Check coverage on your machine

`rimz coverage` prints each built-in adapter's tested support level (`Full`, `Usable`, or `not yet Usable`), per-area progress, and any missing Usable elements, followed by the feature grid and the detail behind every `◐`, `✗`, and `–`. `rimz coverage --wiring` adds the [wiring matrix](#the-wiring-matrix) and the [lifecycle hook surface](#the-lifecycle-hook-surface). All levels, progress counts, and grids come from the embedded support report, and the tables on this page are generated from the same report. The command's output, flags, and JSON shape are in [check adapter coverage](./cli/maintenance.md#check-adapter-coverage).

The terminal grids use the same five marks (`●`, `◐`, `✗`, `?`, `–`) as this page, with agents in adapter registry order (`claude`, `codex`, `amp`, `copilot`, `kimi`, `pi`, `opencode`, `antigravity`, `droid`, `kiro`, `qwen`, `grok`, `hermes`, `qoder`, `omp`, `muse`, `minimax`, `deepseek`) instead of tier order. Loaded [process plugins](#third-party-plugins) follow the built-ins with `?` in every cell.

## What the marks mean

Each feature, wiring concern, and lifecycle signal has a fixed set of essentials. A mark reports how those essentials stand for that agent.

| Mark | Meaning |
| :--: | --- |
| `●` proven | Every essential is proven by a sample, or implemented in the action report or adapter facts where noted. |
| `◐` partial | Some essentials are proven or implemented, and at least one other is unsupported or untested. `rimz coverage` names the gap. |
| `✗` unsupported | Every essential is unsupported by the adapter or provider. `rimz coverage` names the reason. |
| `?` untested | No essential is proven by a sample yet, and at least one is not ruled unsupported. |
| `–` n/a | The provider has no upstream surface for any essential in this cell (for example, DeepSeek's prepaid wallet under Plan and quota, or Pi's extension-only permissions under `perm`). |

An agent whose `rimz coverage` version reads `none` has no samples in the corpus yet. For those agents, a `?` means nobody has proven the cell from a sample yet, which says nothing about whether the feature works in that agent.

Steering and Launch configuration in the [compatibility matrix](#the-compatibility-matrix), and `answer`, `remind`, `install`, `spend`, and `remote` in the [wiring matrix](#the-wiring-matrix), rest on RimZ's action report or adapter capability facts rather than a live agent response. For those rows, `●` or `◐` means RimZ implements the action or capability.

## The features

Thirteen features, grouped by what you notice in the sidebar and CLI. Live status is the base that attention routing, card ranking, and message delivery depend on.

| Group | Feature | What it gives you |
| --- | --- | --- |
| Observability | Live status | The card follows every turn from start to finish so attention routing, card ranking, and message delivery match the pane. |
| Observability | Human-in-the-loop | Permission prompts and native questions raise Waiting on the card and clear once answered. |
| Observability | Tool activity | Tool calls count on the card and show the active tool or editing phase while a turn runs. |
| Observability | Errors and rate limits | Failed turns surface an error or turn-limit outcome, and usage limits and provider overloads pause the card so automated runs can back off or wait for refill. |
| Observability | Subagents | Child agents nest under the parent card as they start, carry their name or task, and settle when they stop. |
| Sessions and usage | Session continuity | The card stays attached when you resume a session, start fresh with clear, or fork or rewind in the same pane. |
| Sessions and usage | Transcripts | Past sessions can be found and replayed as readable messages in `rimz agents history`. |
| Sessions and usage | Context window | The card tracks context-window fill and clears compaction once a compaction finishes. |
| Sessions and usage | Tokens and cost | Live session cost moves on the card, and historical per-model tokens and dollars feed [`rimz stats`](./cli/stats.md) and the provider dashboard. |
| Sessions and usage | Plan and quota | Your subscription plan or billing mode and active usage windows (5-hour, weekly, or monthly) surface in the sidebar and [`rimz accounts`](./cli/accounts.md). |
| Control | Steering | [`rimz message`](./cli/message.md) sends into an idle pane, queues behind a busy turn, and interrupts a running turn. |
| Control | Model and reasoning effort | Live model switches and active reasoning effort update on the card as they change. |
| Control | Launch configuration | RimZ passes your model, effort, permission mode, and resume settings at launch. |

A few details sit outside the thirteen feature cells:

- Clean session exit is tracked under `end` in the [wiring matrix](#the-wiring-matrix). Agents without a session-end event clear their card on the next sidebar refresh after the pane exits.
- Answering is separate from Human-in-the-loop. Every agent takes its answer in its own UI, and `rimz answer` adds an out-of-band path for Claude, Codex, Pi, and Antigravity ([what each agent accepts](./cli/asks.md#what-each-agent-accepts)).
- Claude Code children also carry a running token count and an elapsed clock. The child row shows both for any agent that reports them.

Claude Code, Codex, Antigravity, and Pi history also times responses for the Models `tok/s` figure in [`rimz stats`](./cli/stats.md) and [`rimz agents attribution`](./cli/agents.md#attribution). Stats scopes timing to its selected window, and attribution scopes it to the report's agents. Antigravity times only responses that call a tool, so a response that ends a turn with plain text is left out of the rate, and a tool call that waits on the user for approval or a question may count that wait, since that case was not measured. Other adapters supply no response timing.

## The compatibility matrix

One row per agent, in tier order, generated from the embedded support report. Run `rimz coverage` for the detail behind every `◐`, `✗`, and `–`.

<!-- BEGIN GENERATED: support-grid features -->
### Observability

| Agent | Live status | Human-in-the-loop | Tool activity | Errors and rate limits | Subagents |
| --- | :--: | :--: | :--: | :--: | :--: |
| Claude Code | ● | ● | ● | ● | ● |
| Codex | ● | ● | ● | ● | ● |
| Pi | ● | ● | ● | ● | ● |
| OpenCode | ● | ● | ● | ? | ● |
| Antigravity | ● | ● | ● | ◐ | ● |
| Copilot | ? | ? | ? | ? | ? |
| Droid | ? | ? | ? | ? | ✗ |
| Amp | ? | ? | ? | ? | ✗ |
| Kiro | ? | ? | ? | ? | ✗ |
| Qwen | ? | ? | ? | ? | ? |
| Qoder | ? | ? | ? | ? | ? |
| Kimi | ? | ? | ? | ? | ? |
| Grok | ● | ◐ | ● | ◐ | ● |
| Hermes | ? | ? | ? | ? | ? |
| OMP | ? | ? | ? | ? | ✗ |
| Muse | ? | ? | ? | ? | ✗ |
| MiniMax Code | ? | ? | ? | ? | ✗ |
| DeepSeek | ● | ● | ● | ◐ | ◐ |

### Sessions and usage

| Agent | Session continuity | Transcripts | Context window | Tokens and cost | Plan and quota |
| --- | :--: | :--: | :--: | :--: | :--: |
| Claude Code | ● | ● | ● | ● | ● |
| Codex | ● | ● | ● | ● | ● |
| Pi | ● | ◐ | ● | ● | ● |
| OpenCode | ◐ | ● | ● | ◐ | ● |
| Antigravity | ◐ | ● | ● | ● | ● |
| Copilot | ? | ? | ? | ? | ? |
| Droid | ? | ? | ? | ? | ? |
| Amp | ? | ? | ✗ | ? | ? |
| Kiro | ? | ? | ? | ? | ? |
| Qwen | ? | ? | ? | ? | ? |
| Qoder | ? | ? | ? | ? | ? |
| Kimi | ? | ? | ? | ? | ? |
| Grok | ● | ● | ● | ● | ◐ |
| Hermes | ? | ? | ? | ? | ? |
| OMP | ? | ? | ? | ? | ? |
| Muse | ? | ? | ✗ | ? | ? |
| MiniMax Code | ? | ? | ? | ? | ? |
| DeepSeek | ● | ● | ● | ● | – |

### Control

| Agent | Steering | Model and reasoning effort | Launch configuration |
| --- | :--: | :--: | :--: |
| Claude Code | ● | ● | ● |
| Codex | ● | ● | ● |
| Pi | ● | ● | ◐ |
| OpenCode | ? | ● | ● |
| Antigravity | ● | ● | ● |
| Copilot | ? | ? | ● |
| Droid | ? | ? | ◐ |
| Amp | ? | ? | ◐ |
| Kiro | ? | ? | ● |
| Qwen | ? | ? | ◐ |
| Qoder | ? | ? | ● |
| Kimi | ? | ? | ◐ |
| Grok | ● | ● | ● |
| Hermes | ? | ? | ● |
| OMP | ? | ? | ● |
| Muse | ? | ? | ● |
| MiniMax Code | ? | ? | ◐ |
| DeepSeek | ● | ● | ◐ |

<sub>● all essentials proven · ◐ some proven · ✗ unsupported · ? untested · – does not apply. Steering and Launch configuration rest on the action report, where ● or ◐ means RimZ implements the action and not that a live agent answered.</sub>
<!-- END GENERATED: support-grid features -->

A `✗` marks an unsupported feature with a stated reason in `rimz coverage`, and a `–` marks a feature the provider has no surface for.

## Notes on the alpha and experimental set

These are the gaps you will notice, per agent in matrix order, beyond what the matrix and `rimz coverage` state. The files `rimz hooks install` writes for each agent, and what uninstall restores, are in [what install writes](./cli/hooks-trust.md#what-install-writes). Each agent's [mapping doc](#per-agent-mappings) has the native hook mapping and implementation notes.

### OpenCode

- OpenCode 2.1.4 plain full-TUI shared-service clients show one card for the conversation on screen, including its title and usage. A background tab's permission or form ask takes the card until answered. The home route keeps the last conversation's card unless it is deleted. Explicit `--server` clients stay silent.
- Messaging and advanced controls require a RimZ-launched agent. See [OpenCode's mapping and limits](../internals/agents/adapter_opencode.md#known-gaps).
- Plain `opencode mini` on the shared service is untracked and shows a process row instead of an idle agent card. For mini started by hand, use `opencode mini --standalone`, or disable OpenCode's service machine-wide with `opencode service set disabled true` (undo with `opencode service unset disabled`). RimZ never changes that setting.
- Mini's native footer keys differ from the full TUI, so answer in its pane. `rimz answer` is unsupported for every OpenCode frontend.

### Antigravity

- Named accounts need Linux and `bwrap`; `shared` (the default) runs on `~/.gemini/antigravity-cli` with only the account's login files bound over it, and `standalone` mounts the account's own directory ([accounts](./cli/accounts.md)).
- `agy` is an alias of `antigravity`: `harness: agy` and the harness base `agents/agy.md` work as their `antigravity` spellings do.
- Root permission prompts open durable asks in `rimz asks` (without tool detail), accept `rimz answer <agent-or-ask-id> allow` (bare `1`, no Enter), and qualify for local delayed `auto-approve` when the opening statusline reports `cycle_mode = "auto"`. Deny, persistent grants, native questions, relayed subagent confirmations, and root prompts raised while a native subagent is active stay in Antigravity's UI, open no durable ask, and are never pressed ([Antigravity permission asks](../internals/agents/adapter_antigravity.md#permission-asks-and-delayed-auto-approve)).
- `--add-dir` opens each directory as an agy workspace: agy loads its `AGENTS.md`, `.agents/rules`, and `.agents/skills` and runs its `.agents/hooks.json`, without a trust prompt for it. The launch warns.
- A [folder-trust grant](./cli/hooks-trust.md#agent-folder-trust) on the main repository covers its subdirectories and worktrees, pull-request worktrees included: a launch there passes the folder to agy as trust for that session, so agy does not ask again.
- Context, tokens, plan, and the Gemini 5h and weekly quota windows are live from the wrapped statusline. The card's dollar figure is the session's total at list price, priced from its transcript as the file grows, so it shows from the first priced response and moves mid-turn. It counts toward room spend and per-agent and room [budget caps](./cli/budget.md), never account caps.
- History replays every past session and prices its tokens at list price in `rimz stats`. A model the price book has no exact entry for shows tokens without dollars.
- Tool activity comes from the `PostToolUse` hook on file-edit tools only.
- A bare `/compact` compacts and is confirmed by its own hooks. It takes no instruction, and `rimz agents history` leaves the command out.
- Children come from the parent's `invoke_subagent` transcript records (both 1.1.2 `INVOKE_SUBAGENT` results and 1.5.x `GENERIC` spawn acknowledgements), which give a child its name and task at its parent's next tool hook or stop after the record reaches disk. A child joins its parent at its own first hook, before those records exist, when its parent is the only live Antigravity conversation on that pane and runs in the child's workspace; otherwise it stays unlinked until then. A worktree, `branch`, or `share` child stays a root card while its validated siblings nest.
- Background commands appear in `background_shells` and the card's waits list from the first `Stop` after Antigravity backgrounds them until they finish or are killed.
- A `Stop` with a non-empty string error surfaces the provider's message on the card; wording naming a rate or spend limit pauses the card, arms [auto-continue](../guide/loops.md#auto-continue) at the refill the stop names (or a spent Gemini quota window's later reset), and holds a supervised subagent run open until that refill when it falls within the [hold limit](./cli/subagents.md#a-child-paused-on-a-provider-limit), failing the run at once with the refill on record when it lies further out, as a weekly quota's does. A 429 code in agy's status form pauses the card as a rate limit whatever the wording. A 5xx code in that form, a generic 404 (`NotFound` / `NOT_FOUND` with `Requested entity was not found.`), a status of `Unavailable`, `Internal`, or `DeadlineExceeded` with no code, or agy's `unknown model key <KEY>: model not found` wording (bare or inside a 404 status form) pauses the card as an overload instead, and either pause keeps any supervised run open, a loop attempt's included. Any other HTTP or gRPC code in that form stays `failed`; an error with neither reads by the same wording rules every provider shares, so overload wording pauses it too.
- Yolo does not approve implementation plans (since 1.3.2). Only the user's `artifactReviewPolicy` setting lifts plan review, and RimZ does not change it.

### Copilot

- With RimZ's hooks installed, launches refuse when effective `disableAllHooks` is true. Explicit ask launches also refuse a local non-manual `defaultPermissionMode`, and the error names the settings file and fix. RimZ takes each key from the first file that sets it: `.github/copilot/settings.local.json`, then `.github/copilot/settings.json`, then your user `settings.json`.
- The wrapped statusline supplies the resolved model, effort, context tokens, and cumulative session tokens. The live dollar figure comes from the session's AI credits at $0.01 per credit, or is an estimate at that model when credits are absent. When the statusline is missing or replaced, RimZ falls back to OpenTelemetry metadata.
- That fallback needs a local telemetry file. An OTLP exporter configured in the environment sends the telemetry elsewhere, so RimZ warns `Copilot direct-launch enrichment is unavailable because an OTLP exporter is configured; set COPILOT_OTEL_FILE_EXPORTER_PATH to retain a file source` and the card keeps lifecycle alone. Point `COPILOT_OTEL_FILE_EXPORTER_PATH` at a file to keep both.
- History adds per-model tokens and credit-metered dollars (local estimates where credits are absent) to `rimz stats` and the provider dashboard. These are not an account billing ledger.
- Tool questions and elicitation dialogs raise Waiting. Tool questions clear when the tool completes. Elicitation waits clear on later lifecycle activity.
- Plan mode has no approval hook, so plan approval stays in Copilot's pane and does not reach `rimz asks`. Copilot's `agent_idle` notification fires for background agents finishing a turn, not the main session.
- Children appear with their model when they start, show their tool activity, and report their exact token total when they finish. A child's permission prompt arrives on the parent session, so the parent card waits. An approved shell command clears the wait when the child's command finishes. A denied or non-shell request clears at the parent's next hook.
- The account shows the plan and the monthly `cr`, `cht`, and `prm` windows. There are no 5-hour or weekly windows, and IDE completions, extra credits, account dollars, and remote control are unsupported.
- Background-task parking and named tool-call counts (live and historical) are not mapped.

### Droid

- Permission and question prompts arrive as typed `Notification` hooks and reach `rimz asks`. The hook carries no request id or options, so you answer in the pane.
- A spec-mode exit shares the tool confirmation and reads as a permission. Releases without a notification type fall back to the transcript's active `AskUser` call.
- The locally priced session total reaches the card and live budgets. Provider dollars, historical spend, named tool-call counts (live and historical), and quota are unavailable.
- After a compaction the card can read compacting, and messages queued for it wait, for up to 90 seconds, because Droid sends no compaction-finished hook.

### Amp

- Amp runs tools without asking for approval by default. A permission prompt raises Waiting only when a plugin `tool.call` handler or an `amp.permissions` rule triggers one, and the hook carries no tool detail.
- `ask_user_choice` has no dedicated question event and does not raise Waiting.
- Live context, tokens, dollars, compaction, subagents, background-task parking, and session history are unavailable.
- Account probing checks only for `AMP_API_KEY` or `~/.local/share/amp/secrets.json` and reports no plan, identity, or quota windows.

### Kiro

- Turns, tool calls, and session exits arrive through the global hook file `rimz hooks install kiro` manages, which needs Kiro CLI 2.31.0 or later.
- Kiro's local session store still supplies the card before the first prompt, pending approvals, context, and history.
- Cancelled and errored turns release `agents wait` while a sidebar runs. Supervised `-p` runs still wait out the deadline on both cancel and error.
- A pending tool approval or native question raises Waiting. Answer it in Kiro's pane, since `rimz asks` and `rimz answer` do not carry it.
- Live details show the model, effort, and session title. Context usage is a percentage only, and named tool-call counts (live and historical) are not integrated.

### Qwen

- Qwen's quota is scoped to the exact provider account (region and API key), not to the CLI. A fresh supervised or loop launch reads only that account's cached Coding Plan windows: a spent window stops the launch before any pane or run record exists, and another account's window cannot stop it.
- Interactive launches, resume, fork, wait, and auto-continue ignore the quota. See [budgets: one model, four scopes](../guide/budget.md#one-model-four-scopes).
- A `Stop` hook parks the turn while background tasks or crons remain pending, while background shells in `Stop.background_tasks` are not mapped into the card's waits list. Named tool-call counts (live and historical) are not integrated.

### Qoder

- Launches `qodercli` 1.1.72 or newer, with an initial task passed through `-i`. Upgrade with `qodercli update` if RimZ refuses an older release.
- Permission prompts, plan approvals, and questions reach `rimz asks`. Answer them in Qoder's pane. Children nest by agent type, without child tokens or transcript replay. Background task parking, background shells, and named tool-call counts (live and historical) are not mapped.
- Live context, tokens, dollars, history, and account quota are unavailable. Qoder's local token figures are normally hidden, and Credits have no established dollar conversion.
- A fresh worktree needs folder trust before hooks can report, and launch warns until it has it. Run `rimz trust grant --harness qoder` there before launching: answering Qoder's trust prompt in the pane saves the decision, but that launch has already lost its session-start hook, so the card stays a launch placeholder.
- Disabled hooks refuse launch, naming the settings file and fix. Use `QODER_CONFIG_DIR` for a custom home. `--config-dir`, `QODER_CLI_HOME`, and `QODER_CONFIG_DIR_NAME` refuse, because the installed hooks would be in a different home.

### Kimi

- Kimi Code 2.1.1 or later is required. Installation refuses a detected older version with `kimi upgrade -y`. An unknown version does not block installation.
- Invalid hook entries block installation and preview without changing the config. Fix or remove the named entry: Kimi Code ignores every hook while one entry is invalid.
- `TurnStarted` opens main-agent background turns. User turns still open through `UserPromptSubmit` alone.
- Children appear at the next recorded root hook after their durable spawn record lands. Failed children settle as failed, and cancelled and timed-out children show as finished. Finished children stay closed on resume.
- The main wire distinguishes child-fired turn ends from parent boundaries. A child's compaction still shows on the parent card, and cancellation can leave it compacting until the next root signal.
- Parent live dollars, lifetime spend, and fleet spend include child wires. Parent context tokens remain main-only. Named tool-call counts (live and historical) are not integrated.

### Grok

- Grok Build 2.0.0 or later (unified channel) is required. Launch and hook installation refuse a detected older version and ask you to run `grok update`; an unreadable or missing version abstains.
- RimZ installs passive global hooks, a reversible `[ui.status_line]`, and a reversible `[mcp_servers.rimz]` table in `config.toml`. Every permission decision stays in Grok's TUI.
- A running Grok session reads its hook registry as a snapshot taken at start, so `rimz hooks install` leaves that session calling whatever was registered before. Press `r` in Grok's Hooks tab, or start a new session, to pick up the installed hooks.
- Permission and question prompts reach `rimz asks` through Grok's `Notification` hook. On Grok 2.0.15, a file-edit prompt arrives as a permission prompt, and a plan waiting for approval sends no notification, so it does not appear in `rimz asks`.
- Errored and cancelled turns end through Grok's `StopFailure` and `StopCancelled` hooks, and child agents resolve from their own session hooks.
- Fresh prompts launch the interactive TUI with `-- <prompt>`, launch reminders arrive through `--rules`, and system prompts replace through `--system-prompt-file`. `--max-turns` is refused because Grok's TUI ignores it silently.
- Idle notifications rest the card only when their timestamp is newer than its last activity.
- Live tool counts arrive through `PostToolUse` and `PostToolUseFailure`, while historical per-tool counts are absent from `usage.json`.
- RimZ's statusline feed supplies live context fill, model, effort, and version. Context fill can lag a running turn because Grok reports a new token count only a few times within it. Session tokens and completed-turn dollars (native ticks or locally priced) come from `usage.json` after each turn.
- Session logins show the plan tier and `lim` quota window from `grok usage --json`.
- Folder trust reads `$GROK_HOME/trusted_folders.toml`, `GROK_FOLDER_TRUST` (tri-state: `0`/`false`/`off`/`no` disables the gate, `1`/`true`/`yes`/`on` re-enables it even over a config disable, and empty or unrecognized values defer to config), and `[folder_trust].enabled` in `config.toml` and `managed_config.toml` (`config.toml` overrides `managed_config.toml`). Inside Git and linked worktrees, grants key on the canonical main repository root; outside Git they key on the exact canonical directory, so `empty-dir` falls back to the caller's directory unless folder trust is off for that account (granting `~/.rimz/empty` does not cover per-agent folders). `rimz trust grant --harness grok` writes new trust files at mode `0600` and flips an existing `trusted = false` entry in place.
- A root `Stop` with pending `backgroundTasks` or non-empty `sessionCrons` parks the turn, and pending `shell` tasks list in the card's waits section until a later `Stop` clears them.

### Hermes

- Hermes Agent 0.22.2 or later is required. RimZ merges its shell hooks into the top-level `hooks` key of `$HERMES_HOME/config.yaml` and launches the classic UI (`hermes chat --cli`). A `hermes --tui` session is not covered.
- Hermes asks once per hook at the first interactive launch (`Allow this hook to run? [y/N]`). Answer `y` to each RimZ hook. Until you do, `rimz doctor` lists the unconsented events, and supervised runs, loops, and message replies refuse.
- `hermes hooks doctor` reports `script missing or not executable` for `rimz hooks feed --source hermes`, as for any hook named by a bare command. Hermes still finds `rimz` on `PATH` when the hook runs.
- Approvals, `sudo` prompts, and clarify questions raise Waiting. Answer them in Hermes's pane. Memory-write approvals and the secret, vault, and confirmation panels raise nothing.
- Hermes has no enforced plan-approval gate (`/plan` is a prompt convention with no approval hook, and `hermes-plan` launches plain Hermes).
- The card shows the model and the context fill of the latest model request. Cost, history, account, background-task parking, and launch reminders are unsupported.
- Named logins are refused: a separate `HERMES_HOME` does not isolate Hermes credentials.

### OMP

- OMP (Oh My Pi) is experimental, verified against the 18.11.1 prebuilt. Pi's adapter is independent.
- Tool approvals and native `ask` questions raise Waiting, and their text and options reach `rimz asks`. Answer in the OMP pane, since `rimz answer` does not support OMP. Plan reviews are not tracked.
- The card follows turn ends, but background work can continue afterwards. Failed manual compaction has no closing event, so the card can remain compacting until later activity.
- Context, token split, model, and thinking level update live. Dollars reconcile at turn end from main-session assistant and standalone model-usage records. Task-child files and rows are excluded.
- Provider rate-limit windows appear when reported. Login identity and plan are not read, and named RimZ accounts are unsupported.
- Only the default `~/.omp/agent` home is wired. Launch preflight refuses non-default `OMP_PROFILE` (or `PI_PROFILE` when `OMP_PROFILE` is unset), nonempty `PI_CONFIG_DIR`, and nonempty `PI_CODING_AGENT_DIR`, with an unset fix. Empty, whitespace, and `default` profiles select default, and an empty `OMP_PROFILE` still overrides `PI_PROFILE`.
- Raw `--no-extensions`, `--trusted-extension`, and `--profile` arguments can bypass reporting. Bun-run package installs are not detected, and the prebuilt `omp` is.

### Muse

- Muse Code 1.4.9 or later is required. Install refuses an older or unreadable version and asks you to update Muse. It writes a separate managed hook file and two settings and keeps your own hooks. [What install writes](./cli/hooks-trust.md#what-install-writes) names the paths and uninstall behavior.
- Turns, model tool activity, and session exits update the card. Cancellation rests the card at Idle, and explicit user `!` shell actions do not start model activity.
- Tool approvals raise Waiting and route you to Muse's pane. Questions and options stay there, and `rimz answer` is unsupported. Clarifying questions do not raise Waiting.
- Native approval timing, and the empty reply's preservation of the approval UI, are not live-verified. An automatically approved call may briefly raise Waiting. The failure-stop mapping is documented-only, not captured against a real provider.
- Live context, tokens, dollars, history, account details, background-task parking, and child cards are unsupported; only internal reminder children have been observed, and RimZ ignores their hooks. RimZ can send `/compact` to Muse's pane (without instructions, interrupting a running turn first); the card never shows compaction in progress because no compaction-start hook is installed, and a `SessionStart` with source `compact` would count as a finished compaction, though none has been observed.
- Plan selects Muse's read-only profile, but real tool-call enforcement is unverified.
- Initial prompts submit after `--`, but a prompt exactly equal to a Muse subcommand, such as `resume`, can open that command instead. Resume binds the card at the first prompt. Enterprise policy can override user managed-hook settings without the installer detecting it.

### MiniMax Code

- Launch with `minimax` or its alias `mcode`. RimZ runs the stock `mcode` CLI. Normal turns, root tool activity, and the selected model reach the card. Failed or cancelled turns leave it working until another prompt or session end.
- Root tool approvals raise Waiting and route you to MiniMax's pane. Answer there. Child approvals, native questions, and plan approvals are not reported, and `rimz answer` is unsupported.
- Context gauges, token counts, dollars, conversation history, account usage, and separate native child cards are unavailable.
- RimZ adds no permission-mode flags. MiniMax keeps the mode in its `config.yaml` (default `auto`). Change it with `/permission` or Alt+M. Plan Mode has no verified launch switch.
- If the plugin was disabled in MiniMax, run `mcode plugin enable rimz@local` in the same data-directory environment. RimZ checks installed files, not MiniMax's private disabled-plugin setting.
- Launch prompts starting with `-` use a separator. Prompts equal to MiniMax subcommands, such as `exec`, still dispatch those commands instead of submitting text.

### DeepSeek

- Runs stock `dsh-tui` (and recognizes `dst` and `node <path>/dsh-tui`) on its native `dsh` backend. Non-interactive subcommands and `--backend` values other than `dsh` (`claude`, `codex`) stay plain process rows, and RimZ refuses non-`dsh` `--backend` flags in `--` launch arguments.
- `rimz hooks install deepseek` writes RimZ's observation-only Cordis plugin to `$DSH_HOME/profiles/dsh-tui/rimz.mjs` and adds one `insert` entry to `$DSH_HOME/profiles/dsh-tui/cordis.patch.yml`, requiring `@deepseek-ai/dsh` 0.2.2-rc.5 or later when `dsh` is on `PATH`. With the plugin active, turns, tool activity, compaction, subagent child cards, approvals, plan reviews, native questions, and session end arrive live through hooks, and `rimz agents history` reads both live and exited sessions from `$DSH_HOME/sessions/` v4 logs (`session.v4.jsonl.zstd` or `session.v4.jsonl`). Sessions stored under `DSH_TUI_SESSION_ROOT` are not read.
- With the plugin installed, `/new` and `/rewind` rebind the pane's card immediately, while detached `/fork` copies created and disposed without a turn are skipped so the source pane's card and launch identity stay untouched (resuming a fork via `--resume <id>` emits `session_start` with `forked: true`). Switching back to an earlier session still mounted in the same TUI (`/agentview` or `/resume`) keeps the card on the prior session while idle and rebinds on the returned-to session's next prompt. Concurrent background sessions in the same TUI process (`/bg` or background dispatch) share the pane's process identity, so an active or later-finishing background session can take over the card until the foreground starts its next turn. Background-task parking on a turn is not mapped.
- Without the plugin installed, RimZ falls back to reading `$DSH_HOME/sessions/` v4 logs (`FullScan`), which trails dsh's 200 ms flush window (and leaves a crashed turn open on disk until resumed), shows an idle row until the first prompt hits disk, omits compaction and subagent child cards, keeps pending waits pane-only (outside `rimz asks`; opt-in `timed` mode clears Waiting once its pending `tool/result` lands), and resolves `rimz agents history` only while the pane is live. In fallback mode, `/new`, rewind, and session-tree branches rebind a fresh pane only on the new session's first prompt (`--resume <id>` panes stay pinned to that resumed id, and detached `/fork` stays on the source session until worked in or resumed); re-resuming an idle session whose trailing record is already `session/end-seed` or switching back to a still-mounted session leaves the card on the prior session; and a background session or two fresh panes sharing one working directory can move or swap bindings.
- Tool approvals, `exit_plan_mode` plan reviews, and `ask_user_question` calls enter `rimz asks` and route you to DeepSeek's pane. Answer in DeepSeek's own UI, since `rimz answer` is unsupported.
- [`rimz message`](./cli/message.md#when-a-message-lands) delivers through DeepSeek's composer keys (`Enter` for steer and command, `Tab`, `Space` 100 ms later, `Backspace` 100 ms later, then `Enter` 100 ms later for queue and boundary, `Esc` for interrupt). RimZ launches `dsh-tui` with `DSH_TUI_NO_LAUNCHPAD=1` and `DSH_TUI_WORKSPACE_TARGET=.` so fresh panes open directly in the chat composer (avoiding Launchpad's single-line paste flattening and the one-shot workspace home browser on fresh homes); hand-started panes left on Launchpad still submit single-line prompts through the same queue chord without opening the model picker, though `dsh-tui`'s Launchpad flattens newlines in multi-line pastes.
- Live details show model, effort, engine version (from plugin hooks), context fill, cumulative tokens, and session dollars (including spawned subagent children); fill clears after compaction until the next assistant reply. Both `deepseek-official` (API key) and `deepseek-account` (sign-in) routes price as metered API spend through RimZ's shared price book at DeepSeek's standard (peak) USD list rates. The dollar figure is list-rate (peak) API spend rather than the actual wallet charge: off-peak usage bills at half price, and a CNY wallet bills at separate CNY rates (not the USD rates converted), so RimZ's dollars do not track a CNY balance's drawdown. For `deepseek-account` platform sign-ins (`$DSH_HOME/.credentials.yaml`), RimZ checks login status and reads prepaid normal and positive bonus wallet balances from `platform.deepseek.com` in their native currency (display-only `bal`/`bns` rows beside `api` in the sidebar and `BALANCE` in `rimz accounts`); API-key balances (`api.deepseek.com/user/balance`) are not queried, and platform grants expose no email, plan tier, or subscription quota windows.
- Requested permission modes ride `DSH_PERMISSION_MODE` on fresh launches (`read-only`, `workspace-write`, `danger-full-access`), with no default so bare launches keep `~/.dsh-tui/permission.json`; Auto resolves to Ask (`workspace-write`) with a warning on stderr because `dsh` reserves and refuses `auto`, and resumed sessions keep their already recorded permission planes. Manual compaction types bare `/compact` (arguments ignored; refused mid-turn while busy, so `--hard` interrupts with `Esc` first), and RimZ does not enforce an `auto-compact` ceiling because `dsh-compaction-basic` auto-compacts natively. Model is refused and effort is skipped with a warning because `dsh-tui` reads `~/.dsh-tui/model.json` and `~/.dsh-tui/effort.json` globally with no per-launch override. Prompts launch through `dsh-tui -- <prompt>`, and recorded or store-only sessions resume through `dsh-tui --resume <id>`.

## Config homes and skills

Each built-in agent resolves a config home. RimZ reads provider settings from it, installs hooks into it, and binds it into the [scoped view](../guide/configuration.md#agent-isolation). Session stores can live elsewhere, as Muse's does.

| Agent | Config home | Override | Skill root | Scoped `skills` list | Host switch |
| --- | --- | --- | --- | --- | --- |
| Claude Code | `~/.claude` | first `CLAUDE_CONFIG_DIR` entry | `<home>/skills` | accepted | `--settings skillOverrides` |
| Codex | `~/.codex` | `CODEX_HOME` | `~/.agents/skills` | accepted | `-c skills.config` |
| Pi | `~/.pi/agent` | `PI_CODING_AGENT_DIR` | `~/.agents/skills` | accepted | none |
| OpenCode | `~/.config/opencode` | `XDG_CONFIG_HOME` + `/opencode` | `~/.agents/skills` | refused | none |
| Antigravity | `~/.gemini/antigravity-cli` | none | `~/.gemini/config/skills` | accepted | none |
| Copilot | `~/.copilot` | `COPILOT_HOME` | `~/.agents/skills` | accepted | none |
| Droid | `~/.factory` | none | `~/.agents/skills` | accepted | none |
| Amp | `~/.config/amp` | `XDG_CONFIG_HOME` + `/amp` | `~/.agents/skills` | refused | none |
| Kiro | `~/.kiro` | absolute `KIRO_HOME`, excluding root and ancestors of `HOME` (including itself) | `<home>/skills` | refused | none |
| Hermes | `~/.hermes` | absolute `HERMES_HOME`, excluding root and ancestors of `HOME` (including itself) | `<home>/skills` | refused | none |
| Qwen | `~/.qwen` | `QWEN_HOME` | `<home>/skills` | accepted | none |
| Qoder | `~/.qoder` | `QODER_CONFIG_DIR` | `<home>/skills` | accepted | none |
| Kimi | `~/.kimi-code` | `KIMI_CODE_HOME` | `~/.agents/skills` | accepted | none |
| Grok | `~/.grok` | `GROK_HOME` | `~/.agents/skills` | refused | none |
| OMP | `~/.omp/agent` | none, and relocated homes are refused | `<home>/skills` | accepted | none |
| Muse | `~/.config/muse` | `XDG_CONFIG_HOME` + `/muse` | `<home>/skills` | refused | none |
| MiniMax Code | `~/.minimax` | nonempty `MINIMAX_DATA_DIR`, then `MAVIS_DATA_DIR` | none | refused | none |
| DeepSeek | `~/.dsh` | absolute `DSH_HOME`, excluding root and ancestors of `HOME` (including itself) | none | refused | none |
| Process plugin | none | none | none | refused | none |

Host launches link [RimZ library and pack skills](../guide/configuration.md#skills) into the resolved skill root, including each named Claude account home, without replacing user-owned entries. Discovery prefers the provider root (RimZ-owned links skipped), then the project folder the provider reads under the launch checkout, then the library, then packs. Project skills under the launch checkout are never linked. Because the links land in the provider's own root, Claude, Amp, OMP, and Qoder load a linked library skill over a project skill of the same name, and Codex lists both. Pack conflicts have no winner unless a higher tier supplies the name or an exclusion removes a claimant.

A named provider account sets the adapter's home override to a separate directory when a room launches it. MiniMax uses `MINIMAX_DATA_DIR`, which relocates configuration, credentials, sessions, and plugins together. An explicit data-directory variable also disables MiniMax's Git auto-configuration. See [provider accounts](../guide/accounts.md).

Under `agents.isolation = "scoped"` (Linux), RimZ binds each agent's config home from the launch environment and merges the same library and pack skill chain into the agent's skill root. The scoped view does not hide the rest of the host or move credentials. Codex's `$CODEX_HOME/skills` stays outside the merged view. Antigravity also reads `~/.gemini/antigravity-cli/skills`, `~/.gemini/skills`, and its plugins' `skills/`, which stay outside it too; on a duplicate name the `~/.gemini/antigravity-cli/skills` copy wins and the `~/.gemini/skills` copy loses to both other user roots, and a skill kept only in `~/.agents/skills` never reaches Antigravity.

Project skills live in `<checkout>/.agents/skills`, where the checkout is the Git checkout enclosing the launch directory (a linked worktree's own), else that directory. Every built-in reads that folder itself except Claude (`<checkout>/.claude/skills` only, or the main checkout's in a linked worktree without one), Kiro (`.kiro/skills`), Qoder (`.qoder/skills`), and Hermes (only under a root listed in its `skills.trusted_project_dirs`); plugins read none. The scoped view merges the folder above the library for those four and leaves it native for the rest that have a skill root; MiniMax, DeepSeek, and plugins have no skill root, so they get no view. On the host, a profile list naming a skill found only there refuses those four and plugins, with the fix. No project folder supplies a `rimz-*` skill: RimZ resolves those from the provider root, the library, and packs only. Per-provider sources are in each [adapter reference](../externals/README.md), and the rules in [sandbox internals](../internals/sandbox.md#skill-roots-and-user-only-markers).

A profile `skills` list keeps the listed skills model-callable and makes the rest user-only. A `rimz-*` skill whose [MCP tools](./cli/mcp.md) the launch serves is withheld the same way, listed or not, except on host Antigravity and host Pi (which have no host switch) and on OpenCode and Grok (which cannot mark skills user-only on the host or in scoped mode), where it stays callable. Under scoped isolation, an agent marked refused in the table fails the launch when a list is set. On host isolation, Claude makes unlisted skills user-only, Codex hides them (explicit invocation included), and other providers warn and run unrestricted, except that a listed skill found only in a project folder the provider does not read refuses the launch. Invalid names are parse errors, and Markdown lists deduplicate names. The profile rules are in [configuration: skills](../guide/configuration.md#skills), and mount order and markers in [sandbox internals](../internals/sandbox.md#profile-skill-views).

## Launch flags

RimZ launches each agent with the provider's own flags. An unsupported typed `model` or system-prompt field fails the launch before any pane opens, naming the field. Unsupported `effort`, `auto-compact`, `fast`, and `code-mode` warn and launch without that setting. Three refusals remain: Hermes and Antigravity refuse effort outside their level lists, naming the levels (Antigravity launches `max` at the model's highest level instead, and a profile-inherited effort outside a `--model` or `--tier` target's catalog range clamps to that range with a warning while an explicit `--effort` is never clamped), OpenCode refuses effort outside the chosen model's live variants, and an invalid auto-compact count refuses. CLI arguments after `--` pass any other provider flag through as given.

Codex rejects `--remote X` or `--remote=X` in launch arguments, because managed panes run embedded with `--no-daemon`. Remove `--remote` to launch. DeepSeek rejects `--backend` values other than `dsh` (and empty `--backend`) in launch arguments, because RimZ tracks only its native `dsh` backend; remove `--backend` or pass `--backend dsh`. Codex requires 0.163.0 or newer for embedded sessions (`--no-daemon`) and Guardian review on every launch, resume, and fork. RimZ checks the resolved launch binary before opening a pane where possible, otherwise in the exec wrapper. An unreadable version passes without a verdict.

OpenCode requires 2.0.0 or newer and runs with `--standalone` on every launch and resume. Launch, setup and install, and doctor refuse an older readable version with `opencode upgrade --major`. An unreadable version passes without a verdict. From 2.0.13, RimZ-launched sessions start with the native session tab strip off: RimZ sets `tabs.mode = "off"` over whatever `cli.json` or an exported `OPENCODE_CLI_CONFIG_CONTENT` sets and keeps every other setting. Older releases keep their tabs, and OpenCode started by hand keeps its own setting. Fork is unsupported. Model and effort selection uses a checked [session step](../internals/agents/adapter_opencode.md#model-selection), verified on OpenCode 2.2.0. Plan adds no arguments, so select the plan agent interactively with Shift+Tab. The plan-approval gate in the wiring matrix still works for those interactive turns.

Select OpenCode 2.2.5's mini interface with `harness: opencode-mini`, `rimz agents opencode-mini`, `rimz subagents opencode-mini`, or `--harness opencode-mini` paired with `--model` or `--tier` on a fresh launch (or alone on resume; [example](../guide/configuration.md#profiles)). It stays kind `opencode`, shares `agents/opencode.md`, and survives restart and resume. RimZ launches `opencode mini --standalone [args…] [--prompt <text>]` and resumes `opencode mini --session <id> --standalone [args…]`. A model-selected fresh launch uses the resume shape with a newly created session and keeps its prompt. Mini's Yolo and Auto-approve modes replace the native `--auto` argument with once-only permission replies from the installed RimZ plugin (Auto-approve keeps recorded mode `auto-approve`). Exact raw `--auto`, `--yolo`, and `--dangerously-skip-permissions` tokens get the same conversion. Full-TUI launches keep their native flags.

Qwen requires 0.25.1 or newer. Launch refuses an older readable version with `npm install -g @qwen-code/qwen-code@latest`. An unreadable version passes without a verdict. Launch also refuses disabled hooks, naming the source and fix: `disableAllHooks`, `tools.executionSandbox`, `--safe-mode`, `--bare`, or truthy `QWEN_CODE_SAFE_MODE` or `QWEN_CODE_SIMPLE`. Execution-sandbox policy must be removed by its operator, or Qwen must run outside RimZ. Refresh existing Qwen hooks with `rimz hooks install` to adopt the seconds-based timeout before launching.

### Provider-session resume

`rimz agents <kind-or-profile> --resume` opens a native picker. `--resume=<id>` first checks exact ids recorded in this room. Importing an unrecorded id requires a locator, which reads only the room account's home. See [provider-session resume](./cli/agents.md#resume-a-provider-session) for conflicts and refusals.

| Agent | Bare `--resume` picker | Resume by id (adopt unrecorded) |
| --- | --- | --- |
| Claude Code | `claude --resume` | Yes |
| Codex | Partial: `codex resume --no-daemon -c tui.question_esc_back=false`, and the card binds at the first prompt | Yes, active and archived sessions |
| Pi | `pi --resume` | Unsupported |
| OpenCode | Unsupported | Unsupported |
| Antigravity | Unsupported | Unsupported |
| Copilot | `copilot --resume` | Unsupported |
| Droid | `droid --resume` | Unsupported |
| Amp | Unsupported | Unsupported |
| Kiro | Partial: `kiro-cli chat --v3 --resume-picker`, and the card binds at the first prompt | Unsupported |
| Qwen | `qwen --resume` | Unsupported |
| Qoder | `qodercli --resume` | Unsupported |
| Kimi | `kimi --session` | Unsupported |
| Grok | Unsupported (bare native resume selects the newest session) | Unsupported |
| Hermes | Unsupported | Unsupported |
| OMP | `omp --resume` | Unsupported |
| Muse | Partial: `muse resume`, and the card binds at the first prompt | Unsupported |
| MiniMax Code | `mcode --session` | Unsupported |
| DeepSeek | Unsupported | Yes |
| Process plugin | Unsupported | Unsupported |

### Permission modes

A permission mode comes from the `mode` profile field, the `--ask`, `--auto-approve`, and `--yolo` flags, or a `<kind>-<mode>` cell such as `claude-plan`. With no mode set, Claude Code, Codex, OpenCode, and Pi default to Auto, mapped to the provider's available mode. OpenCode maps Ask, Auto, and Plan to Auto (its own permission rules), Pi maps Ask, Auto, Plan, and Yolo to Yolo (it has no permission system), and DeepSeek maps Auto to Ask (its `auto` preset is reserved and refused). Other kinds have no default. `auto-approve` splits into three groups: Claude Code and Antigravity declare delayed once-allow eligibility, record `auto-approve`, and launch with Auto's arguments; the Yolo group (Pi, OMP, OpenCode, DeepSeek, Copilot, Qwen, Qoder, Kimi, Hermes, Muse, Kiro, and any process plugin that declares a non-empty `yolo` argument vector) records `auto-approve`, launches with the kind's Yolo arguments or environment variable, runs no delayed press, and warns on stderr (`auto-approve runs as yolo on <agent>`); every other adapter (Codex, Grok, Droid, Amp, MiniMax Code, and plugins without `yolo` arguments) maps `auto-approve` to Auto's resolution and warns on stderr that it stays manual. Droid, Amp, and MiniMax Code have no interactive Yolo launch flag and no delayed press, so an unattended `auto-approve` seat on those three stays on Auto and can stall on a permission prompt (`rimz agents validate` warns per profile). On an eligible `auto-approve` agent, RimZ keeps hooks neutral so the prompt stays on screen and approves only native permission prompts the provider raised in granted Auto mode (`permission_mode = "auto"` on Claude Code, statusline `cycle_mode = "auto"` on Antigravity): if the provider falls back to Manual/Default or reports any other or missing mode, every prompt stays manual. Delayed presses are dispatched by the room's sidebar host, so no press is dispatched while a room has no sidebar host, and an open prompt's delay clock starts at observation when a host starts or returns. Once the configured delay (`agents.auto-approve-delay`; [delayed auto-approve](../guide/configuration.md#delayed-auto-approve)) has elapsed since the latest of an eligible Auto-mode permission prompt's open time, the room host's observation start, a client arriving at or leaving the agent's own pane at or after the prompt opened, and the last multiplexer input from a client viewing that pane (or an unplaced viewer), RimZ presses once-allow at most once through the shared pane-answer path unless a fresh focus jump is in flight (recent viewer input restarts the delay from that input instant, a fresh focus jump or an arrival or leave the host has not yet seen restarts from the sample time, the latest of these instants wins, unreadable client views fail closed and retry, and a client staying on the pane without input does not hold), recording an `auto_approve` assist and, when confirmed, a RimZ-origin transcript answer. An untouched Claude safety-check prompt is denied by Claude 2 minutes after it opens, before RimZ acts (pressing a key into that dialog without answering removes Claude's countdown, so RimZ sends its once-allow key once the delay elapses after that input or any later arrival, leave, or input on the pane, wherever the dialog was left), while a `permissions.ask` rule prompt has no countdown and is confirmed once the delay elapses. Questions, diff reviews, plan approvals, and raised asks always stay manual. Whenever a requested mode (explicit or a supervised run's Auto default, not a bare kind's own default) settles to a different mode, or when a requested `auto-approve` runs as Yolo on a Yolo-group kind, launch warns on stderr. RimZ appends the arguments or sets the environment pair below. `none` means no arguments or env variable, and a mode name before a cell is the mapped mode RimZ records. Empty Auto or Yolo vectors with no env transport have no corresponding cell except for OpenCode's and Pi's mapped modes ([permission-mode cells](./cli/agents.md#permission-mode-cells)). Trusted repository Markdown definitions under `.rimz/{agents,subagents,teams}/` and `.rimz/workflows/<name>/{agents,subagents}/` accept `mode: auto-approve` (and `<kind>-auto-approve` in team layouts), and granted project loop tasks in `.rimz/config.toml` accept `--auto-approve` and `<kind>-auto-approve`.

The recorded mode is what RimZ requested, not what the provider granted. Claude Code and Antigravity can fall back to Manual/Default when Auto is unavailable; delayed `auto-approve` checks the provider's granted mode on each ask (Claude's `PermissionRequest` `permission_mode` or Antigravity's statusline `cycle_mode`) so a fallback stays manual. Raw permission flags in `--` provider passthrough make the recorded mode unknown: defaults yield to those flags, while an explicitly requested mode still renders its arguments. Restart, resume, and rebirth settle an unknown mode again, including the kind default unless raw flags still make it unknown. RimZ does not read provider configuration to choose or infer a permission mode.

| Agent | Ask | Auto | Auto-approve | Plan | Yolo |
| --- | --- | --- | --- | --- | --- |
| Claude Code | `--permission-mode default` | `--permission-mode auto` | `--permission-mode auto` | `--permission-mode plan` | `--dangerously-skip-permissions` |
| Codex | `--ask-for-approval on-request -c approvals_reviewer="user"` | `--ask-for-approval on-request -c approvals_reviewer="auto_review"` | auto: `--ask-for-approval on-request -c approvals_reviewer="auto_review"` | none | `--dangerously-bypass-approvals-and-sandbox` |
| Pi | yolo: none | yolo: none | none | yolo: none | none |
| OpenCode | auto: none | none | `--auto` | auto: none | `--auto` |
| Antigravity | `--settings {"agentMode":""}` | `--mode auto` | `--mode auto` | `--mode plan` | `--dangerously-skip-permissions` |
| Copilot | `--mode interactive` | `--autopilot` | `--allow-all` | `--plan` | `--allow-all` |
| Droid | none | `--auto medium` | auto: `--auto medium` | `--use-spec` | none |
| Amp | none | none | auto: none | none | none |
| Kiro | none | none | `--trust-all-tools` | none | `--trust-all-tools` |
| Qwen | `--approval-mode default` | `--approval-mode auto-edit` | `--approval-mode yolo` | `--approval-mode plan` | `--approval-mode yolo` |
| Qoder | `--permission-mode default` | `--permission-mode auto` | `--dangerously-skip-permissions` | `--permission-mode plan` | `--dangerously-skip-permissions` |
| Kimi | none | `--auto` | `--yolo` | `--plan` | `--yolo` |
| Grok | `--permission-mode default` | `--permission-mode auto` | auto: `--permission-mode auto` | `--permission-mode plan` | `--yolo` |
| Hermes | none | none | `--yolo` | none | `--yolo` |
| OMP | `--approval-mode always-ask` | `--approval-mode write` | `--approval-mode yolo` | `--approval-mode always-ask` | `--approval-mode yolo` |
| Muse | `--permission-profile :ask-me` | `--permission-profile :auto-review` | `--yolo` | `--permission-profile :read-only` | `--yolo` |
| MiniMax Code | none | none | auto: none | none | none |
| DeepSeek | `DSH_PERMISSION_MODE=workspace-write` | ask: `DSH_PERMISSION_MODE=workspace-write` | `DSH_PERMISSION_MODE=danger-full-access` | `DSH_PERMISSION_MODE=read-only` | `DSH_PERMISSION_MODE=danger-full-access` |
| Process plugin | declared by bundle | declared by bundle | declared by bundle (yolo argv when declared, else auto) | declared by bundle | declared by bundle |

Antigravity Ask pins agy's Default mode, which asks before a write or a command: with no mode argument agy 1.5.7 and later start in Auto. RimZ merges the pin into the launch's one `--settings` document, over any `agentMode` a `--settings` in `--` passthrough arguments sets. Auto lets agy's reviewer model clear a command to run outside agy's terminal sandbox without asking, also at sandbox isolation, which adds no RimZ view, so there nothing bounds a command the reviewer cleared. Under scoped isolation RimZ's view still confines it. Where agy offers no Auto mode, `--mode auto` falls back to agy's Default. A saved `toolPermission: strict` in agy's settings still prompts for commands and workspace edits while `cycle_mode` stays `"auto"`. See [Antigravity permission asks](../internals/agents/adapter_antigravity.md#permission-asks-and-delayed-auto-approve) for local `auto-approve` eligibility.

OMP Plan uses the same conservative approval flags as Ask, not native plan mode. OMP's `--plan` selects a model role. Launching OMP without a permission mode keeps its native yolo default.

DeepSeek selects permissions through `DSH_PERMISSION_MODE` (`read-only` for Plan, `workspace-write` for Ask, `danger-full-access` for Yolo and Auto-approve) rather than CLI flags. DeepSeek has no automatic-approval mode under RimZ (`dsh` reserves and refuses `auto`), so requesting Auto (including `deepseek-auto`, `mode: auto`, or a supervised run's default Auto) warns on stderr, records Ask, and sets `DSH_PERMISSION_MODE=workspace-write`. Requesting Auto-approve records `auto-approve`, sets `DSH_PERMISSION_MODE=danger-full-access`, and warns on stderr that auto-approve runs as yolo on `deepseek`. With no mode requested, RimZ sets nothing so `dsh-tui` keeps its remembered `~/.dsh-tui/permission.json` preset and leaves your own exported, trusted `[[agents]]` `env`, or home definition `env` `DSH_PERMISSION_MODE` alone (recording the mode as unknown), without inheriting a mode an outer RimZ launch set. A requested mode overrides any inherited export, trusted `[[agents]]` `env`, or home definition `env` `DSH_PERMISSION_MODE`. `dsh` honors `DSH_PERMISSION_MODE` on fresh interactive launches and keeps a resumed session's recorded preset; RimZ still replays the recorded mode on restart, resume, rebirth, and molt.

On host and scoped isolation, Codex keeps your sandbox and network choices. For every mode, RimZ adds only write access to the room's state, runtime, and shared runtime roots where the selected permissions support it:

- With legacy `workspace-write` or no explicit selection, it appends the roots to `sandbox_workspace_write.writable_roots` and keeps the array from the last argument override or the config layers.
- With `default_permissions = ":workspace"`, it passes `--add-dir` for each root.
- With a user-defined permission profile, it adds the roots through `permissions.<name>.workspace_roots` and leaves the profile's own rules in force.
- Read-only, full access, other built-in profiles, and profile names that are not bare TOML keys (letters, digits, `_`, `-`) receive no grant.

An explicit sandbox or session config selector takes precedence over `--profile`. Otherwise RimZ reads trusted project `.codex/config.toml` layers over `$CODEX_HOME/<name>.config.toml` over base config. It does not read system config layers or managed requirements. A launch that needs full access can pass `--sandbox danger-full-access` after `--`.

Under `agents.isolation = "sandbox"`, Codex receives `--sandbox workspace-write` only when the selection above finds no sandbox mode in its arguments or config. Any selected mode, including full access, a permission profile, or Yolo, stays as selected, and the room-root grant follows the resulting selection. Claude's merged settings add `sandbox.enabled: true`. Antigravity receives `--sandbox`; its Yolo `--dangerously-skip-permissions` overrides that sandbox, so a Yolo launch keeps the flag and warns that sandbox isolation is not in effect. Every other provider warns and launches without a sandbox flag ([security guide](../guide/security.md#provider-sandbox-isolation)).

Codex Ask uses the human reviewer, and Auto uses Guardian. Yolo still bypasses both sandbox and approval checks. Codex validates the user's permissions at startup.

Under `agents.isolation = "scoped"`, Codex keeps the same sandbox, network, and approval choices as under host isolation, including room-root grants. Claude's merged settings grant its sandbox room-root writes at either level and exclude the routine prefixes below when they are enabled. Scoped isolation also permits nesting. Muse alone receives `--disable-sandbox` under scoped isolation ([sandbox internals](../internals/sandbox.md#provider-command-sandboxes)).

#### Routine RimZ commands

Claude, Codex, Antigravity, and Grok also receive routine-command permissions by default, independent of permission mode. Claude gets one `Bash(<prefix> *)` rule per prefix through a merged `--settings`, matching the bare command and its arguments. Antigravity gets one `command(<prefix>)` rule per prefix through its merged `--settings`, matching the prefix word by word with any trailing arguments (removing the permission prompt and letting a call that bypasses agy's terminal sandbox run outside it without asking, without excluding default calls from the sandbox). Grok gets one `--allow Bash(<prefix>:*)` argument per prefix, matching both the bare verb and trailing arguments on word boundaries (without peeling leading `VAR=val`, `env`, `cd ... &&`, pipes to non-matching commands, or absolute binary paths). Codex gets one `prefix_rule` per prefix in the installed `$CODEX_HOME/rules/rimz.rules`:

- `rimz message`, `rimz agents`, `rimz subagents`, `rimz teams`
- `rimz asks`, `rimz answer`, `rimz submit`, `rimz shell`, `rimz watch`
- `rimz pane list`, `rimz pane capture`, `rimz loop show`, `rimz loop logs`
- `rimz workflow run`, `rimz workflow list`, `rimz workflow catalog`, `rimz workflow show`, `rimz workflow wait`, `rimz workflow cancel`, `rimz workflow resume`, `rimz workflow validate`, `rimz workflow types`, `rimz workflow try`
- `rimz packs list`, `rimz packs show`, `rimz packs diff`
- `rimz lsp def`, `rimz lsp refs`, `rimz lsp hover`, `rimz lsp impl`, `rimz lsp callers`, `rimz lsp callees`, `rimz lsp symbols`, `rimz lsp find`, `rimz lsp show`, `rimz lsp check`, `rimz lsp list`, `rimz lsp status`
- `rimz notes add`, `rimz notes list`

There is no blanket RimZ grant. `pane send`, `loop add`, `events emit`, pack mutations, the bare `rimz packs` spelling, and `lsp shim`, `attach`, or `stop` are not added. The `rimz agents` and `rimz subagents` rules also allow launches with `--yolo` or a passthrough bypass flag. The `rimz teams` rule covers the whole scene: launching, stopping, and restarting cohorts, and resuming one with `--yolo`. The `rimz workflow` rules cover every public verb (`run`, `list`, `catalog`, `show`, `wait`, `cancel`, `resume`, `validate`, `types`, and `try`): any agent may start, resume, and cancel runs of granted workflows in `.rimz/workflows/`, `~/.rimz/workflows/`, or an installed pack without asking, and a run it starts executes outside the agent's sandbox. A workflow directory anywhere else refuses an agent's start, and an edit to `.rimz/workflows/<name>/` moves its `workflow:<name>` trust item to `changed` so the modified copy stays held until granted again ([workflow](./cli/workflow.md#run-a-workflow)). They cannot edit home or pack definitions, and the hidden `rimz workflow advance` and `rimz workflow host` verbs, which advance a run and host its command, are not granted. `rimz answer` allows answering another agent's prompt ([security](../guide/security.md#what-can-run-a-command)). Opt out with machine-only [`[agents] allow-routine-rimz = false`](../guide/configuration.md#routine-rimz-commands).

The same switch approves the tools of [RimZ's MCP server](./cli/mcp.md#launch-registration), each of which but `guide` (which the server answers itself) and `schedule` does the job of a command on this list (`schedule` does the job of `loop add`, which is not on it, so an agent served it books a launch with no prompt): Claude's `--settings` gains `mcp__rimz__*` in `permissions.allow`, Codex's server entry carries `default_tools_approval_mode="approve"` (`"prompt"` with the switch off), Antigravity's `--settings` gains `mcp(rimz_tools/*)` in `permissions.allow` whenever the launch serves RimZ's MCP server (`rimz hooks install antigravity` saves no permission rule and strips any leftover saved `mcp(rimz_tools/*)` rule from `settings.json`), OpenCode's inline config gains one `{"action":"rimz_<tool>","resource":"*","effect":"allow"}` per served tool in `permissions`, and Grok receives `--allow MCPTool(rimz__*)`.

Claude's settings also union the agent-visible scratch and shared directories into `permissions.additionalDirectories` and add an `autoMode.environment` entry that keeps `$defaults`. Profile entries remain. These are Claude permission settings, not permission hooks, so Claude's managed policy and explicit ask and deny rules still apply. Independently of the routine switch, Claude also gets the home-wide note store that [`rimz notes`](cli/notes.md) writes, by its canonical path, once the store exists. This grant also lets the agent edit any saved note without a prompt. Antigravity launches likewise receive `write_file(<resolved path>)` rules in `permissions.allow` of their one `--settings` for the three room roots, the active team notes run, and the home-wide note store once it exists, beside the login's saved `permissions.allow` rules whenever the saved file can be read. A launch at a Git checkout's root also receives one `read_file(<resolved path>)` rule for that checkout's common Git directory, which lets commands in agy's sandbox run Git reads in a linked worktree, a submodule, or a checkout with a separate Git directory, and shows them that directory's `config`, refs, objects, and other worktrees' admin directories. RimZ adds no `write_file` rule for it. Every real Antigravity launch also receives `read_file` rules (never `write_file`) for each distinct canonical parent folder and any distinct lexical symlink-hop parent folder (written without canonicalizing) of the skills resolved from `~/.gemini/config/skills` and the RimZ skill chain, so scripts and shared sibling folders such as `_shared` under symlinked skill targets and installed packs run inside agy's terminal sandbox; project skills, agy's other native skill roots, any candidate whose written or canonical form is or contains login `$HOME`, `$HOME/.agents`, the login-env or process RimZ home, or the agents home, and any candidate whose written or canonical form is, contains, or lies inside either RimZ home's `accounts/` tree or the Antigravity credential home (the active login's credential home and default `~/.gemini/antigravity-cli`) receive no rule, and a skill-enumeration failure skips these rules instead of refusing launch. Claude further gets the canonical team archive directory from the nearest working `.rimz/team` link between its cwd and checkout root (or any ancestor outside Git), including subagents launched from checkout subdirectories. A team-tagged launch gets it only when the manifest names that team, and an untagged child accepts any working run. A mismatched nearest run grants nothing, and RimZ does not fall back to the root's run.
- Neither run grant covers a room's whole notes archive or a foreign folder.

Claude's same `--settings` adds exact `Skill(<name>)` rules for every profile-listed skill, independent of the routine switch, and for installed `rimz-*` skills when the switch is on. Names are directory names, not frontmatter names. Names containing `*` receive no rule. Routine names come from the provider, library, and pack chain with owned links skipped. Profile-listed names receive rules independently of discovery and stay first, and additions are deduplicated.

Markdown definitions can also supply [`allowed-tools`](definitions.md#tools-to-provider-arguments) permission rules. Claude merges them into the same `permissions.allow`, in all isolation levels and independently of the routine switch. Antigravity merges their [translation](definitions.md#tools-to-provider-arguments) into `permissions.allow` of its one `--settings` and warns for each rule it cannot translate. Grok appends each accepted rule as `--allow <rule>` and warns for each rule it leaves out (`Skill(...)` and other unsupported specifiers or lowercase tool names). Other kinds warn in `agents validate` and at launch and do not apply the list. Claude auto mode drops some broad rules, and the definition reference describes that limit.

Codex's managed `rules/rimz.rules` carries a first-line marker, and `rimz hooks install` rewrites it. Existing installs get a rules-file preview at the next `rimz start` consent. Matching commands run unsandboxed, without Guardian or a permission hook. The rules have these limits:

- Shell redirects, `$?` expansions, and `VAR=` prefixes do not match the inner prefix. Pipes and `;` or `&&` chains stay sandboxed unless every segment has an explicit allow rule. Run routine commands bare to use their rule.
- Explicit prompt or forbidden rules and managed policy still apply ([upstream rule contract](../externals/agent-adapter/codex-reference.md#execution-policy-rules)).
- The `rules` directory is shared across named accounts, including standalone accounts and Codex's own `default.rules` amendments.

Set `allow-routine-rimz = false` to remove the managed file at the next hook install or start consent. An unmarked user file is left alone, even during an explicit install, and your own rules still apply. With the switch off, commands outside the three granted room roots need escalation, including `rimz packs install crew`, `rimz shell`, and `rimz watch`. A sandboxed shell or watch arm or cancel can refuse before any write when it cannot see the calling agent's live session, or on the home-wide loops lock when the RimZ home is read-only. Either refusal leaves the instance row unchanged. `shell list` and `watch list` also refuse an unresolved caller instead of showing the whole room, and refuse a read-only home when they probe a watcher's lock. These refusals give the [shell sandbox remedy](./cli/shell.md#inside-a-providers-command-sandbox). `workflow run`, `resume`, and `cancel` likewise [refuse before any write](./cli/workflow.md#run-a-workflow) when they cannot open the home-wide start lock their background engine needs, and a read-only home gives the same remedy for `rimz workflow`.

### Model and effort

`--model` and `--effort` on `rimz agents`, and the `model` and `effort` profile fields, render as below. OpenCode [picks a model and checks its effort variant](../internals/agents/adapter_opencode.md#model-selection) against the configured catalog before launching, and a missing model warns and launches without effort. Other model values pass through to the agent. Effort handling splits into three groups across built-in agents: checked at launch, passed through to the CLI, or unsupported.

| Agent | Model | Effort |
| --- | --- | --- |
| Claude Code | `--model <model>` | `--effort <level>` |
| Codex | `--model <model>` | `-c model_reasoning_effort=<level>`; unpinned alias resolution reads per-model effort lists from the account catalog to pick a supporting release |
| Pi | `--model <model>` | `--thinking <level>` |
| OpenCode | session step, checked | session-step variant, checked against the chosen model |
| Antigravity | `--model <model>`, a short name such as `hydrogen` as its Gemini ID | `--effort <level>`, and levels other than `low`, `medium`, `high`, and `xhigh` are refused, except that `max` launches at the model's highest level with a warning; an Orchestrator ID (`gemini-pro-orchestrator` and its `-neon` and `-argon` variants) launches without effort, with a warning when one was set |
| Copilot | `--model <model>` | `--reasoning-effort <level>` |
| Droid | refused | skipped with a warning |
| Amp | `--mode <model>` | skipped with a warning |
| Kiro | `--model <model>` | `--effort <level>` |
| Qwen | `--model <model>` | skipped with a warning |
| Qoder | `--model <model>` | `--reasoning-effort <level>` |
| Kimi | `--model <model>` | skipped with a warning |
| Grok | `--model <model>` | `--reasoning-effort <level>` |
| Hermes | `--model <model>` | `--reasoning <level>`, and levels other than `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, and `ultra` are refused |
| OMP | `--model <model>` | `--thinking <level>` |
| Muse | `--model <model>` | `--reasoning-effort <level>` |
| MiniMax Code | `--model <provider/model[#variant]>` | skipped with a warning |
| DeepSeek | refused | skipped with a warning |
| Process plugin | declared by bundle | declared by bundle |

Effort handling across built-in agents and plugins:

- **Checked at launch.** Hermes refuses levels outside `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, and `ultra`. Antigravity refuses levels outside `low`, `medium`, `high`, and `xhigh`, and lowers `max` with a warning to the model's ceiling (`xhigh` for `neon`, `helium`, `hydrogen`, and uncataloged `gemini-` IDs; `high` for `carbon`, `argon`, `flash`, and `claude-` IDs). OpenCode validates the requested level against the chosen model's live variants in its launch session step.
- **Passed through to the CLI.** Claude Code, Codex, Pi, Copilot, Kiro, Qoder, Grok, OMP, Muse, and process plugins declaring `[launch].effort-flag` pass the effort level directly to their CLI without refusing unlisted values. On Codex, resolving an unpinned alias consults the account's model catalog to prefer a family release that supports the requested effort, warning if it falls back to an older release or if no release lists it, and still passes `-c model_reasoning_effort=<level>` through.
- **None.** Droid, Amp, Qwen, Kimi, MiniMax Code, DeepSeek, Antigravity's Orchestrator IDs (`gemini-pro-orchestrator`, `gemini-pro-orchestrator-neon`, `gemini-pro-orchestrator-argon`), and process plugins without `[launch].effort-flag` take no effort setting and skip any configured effort with a warning.

Amp has no model flag. Its `--mode` selects the agent mode, and RimZ passes the `model` value there. DeepSeek (`dsh-tui` 0.20.2) has no per-launch model or effort flag or env var: `~/.dsh-tui/model.json` and `~/.dsh-tui/effort.json` win over any config patch, follow `HOME` with no override, and `/model` and `/effort` persist globally there. Writing those files would change your hand-started sessions, so RimZ refuses `model` / `--model` and skips `effort` / `--effort` with a warning naming those files. The `--max-turns` cap for supervised runs is in [supervised runs](./cli/agents.md#supervised-runs--p).

### Fast mode

The `fast` profile, harness-base, and role field asks the provider for its fast mode (priority serving, at a higher price). Fast is on, off, or `auto`. On renders the switch below. Off renders the off switch below, so a fast mode the provider saved (a Claude `/fast`, a Codex `service_tier` in `config.toml`) stays off for that launch. `auto`, and a profile chain and harness base that set nothing, render nothing, so the provider's own default stands. `--fast` and `--no-fast` force on and off for one launch. The launch record keeps the effective value, so restart, fork, and resume replay it like the recorded model; a record that predates off replays as `auto`.

| Agent | On | Off |
| --- | --- | --- |
| Claude Code | `"fastMode": true` inside the launch's one `--settings` | `"fastMode": false` inside the same `--settings` |
| Codex | `-c service_tier=fast -c features.fast_mode=true` | `-c service_tier=default` |
| Amp | `--fast` | nothing: a thread without `--fast` is standard |
| Pi | `RIMZ_LAUNCH_FAST=1`, and the RimZ extension requests `service_tier: "priority"` through `openai` / `openai-responses` or `openai-codex` / `openai-codex-responses`, on the models each route lists ([limits](../internals/agents/adapter_pi.md#fast-mode)) | nothing: the extension requests priority only on `RIMZ_LAUNCH_FAST=1` |
| Kimi | skipped with a warning: use `--model kimi-for-coding-highspeed` | nothing, silently |
| Droid | skipped with a warning: toggle `/fast` inside the session | skipped with ``warning: `<profile>` fast off cannot be forced on droid; toggle /fast off inside the session`` |
| Every other built-in and process plugin | skipped with a warning | nothing, silently |

A definition that sets `fast: on` on a kind without a switch loads normally. Each launch warns with the alternative and records fast as `auto`. The same rule applies to role fields, `--fast`, fast cells, and loop tasks. Claude merges `fastMode` into the same settings value as RimZ's other settings, since only the last `--settings` takes effect, and a flip between on and off leaves exactly one switch on the argv. Codex also turns on its `fast_mode` feature, since a user-level `fast_mode = false` otherwise drops the tier silently. A managed feature pin still wins without an error. Amp fixes fast when a thread is created. Current Amp builds leave RimZ no local token record, so no Amp turn is priced.

The fast-mode badge follows the provider's live reading: Claude's statusline `fast_mode`, and between statusline runs the newest request's `usage.speed` in its transcript, Codex's latest `thread_settings_applied` service tier, or Pi's extension envelope `fast` (whether it would request priority for the current model, not the delivered tier). An explicit live off reading clears the badge even after a fast launch. Without a live reading, including Amp and older Pi extensions, RimZ falls back to the launch record, and a launch with fast off cannot rule out the provider's saved default. Droid has no live reading or launch switch.

### Code mode

The `code-mode` profile and harness-base field launches the provider in its own code mode. It is a profile and harness-base setting only: team roles, workflow steps, and launch flags have no override, and it follows the profile chain like `fast`. It is on, off, or `auto`. On renders the switch below, before `--` passthrough arguments, and off renders the off switch below. `auto`, and a chain and harness base that set nothing, render nothing, except the `codemode` a Pi tools list names for RimZ's MCP tools (below).

| Agent | On | Off |
| --- | --- | --- |
| Claude Code | `REPL` and `Poll` appended to the rendered `--tools`, each once, and `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` in the launch env. A profile with no tools list emits no `--tools` and sets the env variable alone. | `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=0` in the launch env, over a value you exported or set in trusted `[[agents]]` `env` or home definition `env` |
| Pi | `codemode` appended to the mapped `--tools` list, each once; a list that maps to no Pi tool renders `--tools codemode` instead of `--no-tools`. A profile with no tools list renders `--tools +codemode`. `--no-skills` follows the list as it does without code mode. `rimz.ts` also registers Pi's codemode tool in its `only` mode in place of the built-in one, whether or not the launch serves RimZ's MCP server ([launch registration](./cli/mcp.md#launch-registration)). | `codemode` added to the last exclusion list on the final argv, spelled `--exclude-tools` or `-xt` and including `--` passthrough, or `--exclude-tools codemode` when the argv has none |
| Codex | `-c features.code_mode_only=true` after the rendered tools settings, with or without a tools list. This is Code Mode Only: shell, `apply_patch`, `update_plan`, and MCP tools move inside Codex's JavaScript `exec` cell, while `exec`, `wait`, and `request_user_input` stay top-level. The model's catalog entry overrides the flag: a model whose entry sets a tool mode runs in it whatever RimZ renders, so a model the catalog runs code-mode-only (`gpt-6.2-sol`) runs that way with code mode off, and one the catalog runs direct (Vertex models) ignores on. RimZ ships no replacement catalog. | `-c features.code_mode=false` and `-c features.code_mode_only=false` at the same position, over either feature saved in `config.toml`; a model the catalog runs code-mode-only still runs that way |
| OpenCode | `experimental.full_codemode: true` in the composed `OPENCODE_CONFIG_CONTENT`, keeping every other inherited key. This is Full Code Mode: the built-in tools (shell, read, edit, and the rest) move behind OpenCode's `execute` code tool, where basic code mode, on by default, puts only MCP tools there. OpenCode marks Full Code Mode experimental and a work in progress. Each tool call inside `execute` still reports to RimZ under its own name, and a permission it asks reaches the ask path as a direct call's does. An inherited `experimental` that is not an object is ignored with a warning, and an inherited `full_codemode` other than `true` is replaced with a warning. | `experimental.full_codemode: false` in the composed `OPENCODE_CONFIG_CONTENT`, over an inherited value, which is replaced with a warning when it is not `false`, and `codemode: false` on the `mcp.servers.rimz` record when the launch serves RimZ's MCP server, so its tools load as native tools |
| Every other built-in and process plugin | skipped with a warning | nothing, silently |

On a kind without a switch, each launch warns ``warning: `<profile>` code-mode is unsupported on <agent>; launching without it`` and renders as if code mode were off. Under code mode `auto`, a Pi launch whose tools list RimZ renders names `codemode` in it whenever a RimZ tool it serves loads through codemode, as an unmarked one does ([launch registration](./cli/mcp.md#launch-registration)). Pi starts a tool the list names, so codemode is on even where Pi's `autoEnableCodemode` setting is `false`: set code mode `off` to keep it off. A Claude launch with code mode on sets `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` and records the pair in `RIMZ_CODE_MODE_ENV`. A later launch, of any kind, that does not set the variable itself removes it only while that record names it and its value is unchanged, so a nested launch from a code-mode agent does not inherit code mode. An OpenCode launch with code mode on or off records `OPENCODE_CONFIG_CONTENT:experimental.full_codemode` in `RIMZ_CODE_MODE_CONFIG` instead, which launches of other kinds pass through, and a later OpenCode launch with code mode `auto`, however many launches of other kinds sit between, takes `full_codemode` out of the `OPENCODE_CONFIG_CONTENT` it inherits only while that record is set and the member is still `true` or `false`. Your own value wins on such a launch: one exported in the environment RimZ starts from, or set in trusted `[[agents]]` `env` or home definition `env`, passes through. A Claude launch with code mode off sets the variable to `0` over any of them, an OpenCode launch with code mode off sets the member to `false` over any of them, and each records it the same way. The launch record keeps the code-mode value a conversation started with (on or forced off; omitted for auto or unsupported kinds), so resume, rebirth, restart, fork, and subagent resume replay it over the current profile (including Codex and Pi switch flags, Claude tool-list members, and `--harness` resume overrides). On paths that fall back to bare resume (resume, rebirth, restart, and fork; subagent resume refuses a degraded posture), a recorded value survives bare fallback, including bare Codex and Pi switch flags and repeated resumes. A record without a code-mode value (launched with code mode unset, or written before it was recorded) follows the current profile on each relaunch without writing a value onto its record. Molt starts a fresh conversation, reads code mode from the current profile, and records that value on the new session.

### Launch-prompt replacement

A definition's harness base, Markdown body, and `traits:` (and the `rimz agents` flags `--system-prompt-file` and `--append-system-prompt-file`) supply the agent's system prompt. RimZ joins the base and the appended fragments in order into one prompt, then hands it to the agent. Claude Code, Codex, Pi, OMP, Qwen, OpenCode, Antigravity, Grok, and process plugins that declare a flag replace their system prompt with it, and MiniMax appends it to its native prompt. Every other agent takes no RimZ prompt, and a launch that carries one for it refuses.

| Agent | Replacement | How the agent receives it |
| --- | :--: | --- |
| Claude Code | ✓ | `--system-prompt-file <path>` |
| Codex | ✓ | `-c model_instructions_file=<path>` |
| Pi | ✓ | the prompt text in `--system-prompt`, at most 120 KiB |
| OMP | ✓ | the prompt text in `--system-prompt`, at most 120 KiB |
| Qwen | ✓ | the composed file's path in `QWEN_SYSTEM_MD` |
| OpenCode | ✓ | the composed file as `{file:<path>}` in `OPENCODE_CONFIG_CONTENT` `agents.build.system` |
| Droid | ✗ | Droid only appends. Pass its flag through `--` passthrough arguments |
| MiniMax Code | ✗ | appends instead: the prompt text and then the launch reminders in one `--append-system-prompt`, the prompt at most 120 KiB, so MiniMax's native prompt stays. Its replacing `--system-prompt` and `--system-prompt-file` flags require CLI passthrough arguments after `--` ([mapping](../internals/agents/adapter_minimax.md#launch-and-resume)) |
| Antigravity | ✓ | on a fresh launch, an agent file in RimZ's agy plugin selected by `--agent`, holding the prompt and the launch reminders; a resume keeps the prompt its conversation started with ([mapping](../internals/agents/adapter_antigravity.md#the-agent-file)) |
| Grok | ✓ | `--system-prompt-file <path>` |
| Copilot, Amp, Kiro, Kimi, Qoder, Muse, DeepSeek | ✗ | no verified replacement flag |
| Hermes | ✗ | its only system-text input, `HERMES_EPHEMERAL_SYSTEM_PROMPT`, discards the user's personality and `agent.system_prompt` |
| Process plugin | declared by bundle | the composed file's path in `[launch].system-prompt-file-flag` |

Pi's replacement is not complete: Pi still appends its own `APPEND_SYSTEM.md`, context files, skills (unless the definition's `tools` list [turns them off](./definitions.md#tools-to-provider-arguments)), and working-directory material after RimZ's text. The full prompt is visible in Pi's process arguments.

OMP likewise keeps its discovered append and context material after replacement, and the full replacement text is visible in process arguments. RimZ's launch reminders append through the extension without displacing `APPEND_SYSTEM.md`.

OpenCode's project instructions and RimZ's launch reminder still follow the replaced prompt. The replacement targets its `build` agent only. Other selected agents and managed settings have [limits](../internals/agents/adapter_opencode.md#launch-and-resume).

### Message keys

Every message RimZ delivers presses keys from the receiving agent's verified delivery recipe, or the default Enter and Escape fallback: [`rimz message --steer`](./cli/message.md#when-a-message-lands) presses send-now after the text, a boundary send presses queue, a typed command such as `/compact` presses command (send-now when [`rimz agents compact --hard`](./cli/agents.md#compact) steers it into a running turn), and [`rimz message --interrupt`](./cli/message.md#when-a-message-lands) presses interrupt, waits up to 5 seconds for the agent's row to show the stop, then types the text and presses send-now. An agent at rest gets no interrupt keys.

| Agent | Send now | Queue | Interrupt | Command |
| --- | --- | --- | --- | --- |
| Claude Code | Enter, Ctrl+X 1 s later, then Ctrl+S 100 ms later | Enter | Esc | Enter |
| Codex | Enter | Tab | Esc | Enter |
| Pi | Enter | Alt+Enter | Esc | Enter |
| Antigravity | Enter, then Alt+M 1 s later | Enter | Esc | Enter |
| Grok | Enter, then Enter 1 s later | Enter | Ctrl+C | Enter |
| DeepSeek | Enter | Tab, Space 100 ms later, Backspace 100 ms later, then Enter 100 ms later | Esc | Enter |
| Every other agent and process plugins | Enter | Enter | Esc | Enter |

Claude Code, Antigravity, and Grok press Enter before their send-now chord, so a chord that does nothing leaves the text submitted behind the running turn rather than unsent in the composer. A `--steer --force` to an agent RimZ shows with an open prompt presses the chord without that leading Enter, which on Claude Code and Antigravity avoids pressing Enter on the prompt; on Grok the remaining chord is itself the delayed Enter, which an open permission card takes as its focused option (just as a forced steer on Codex or Pi presses Enter). The last row is the unverified default fallback: delivery presses those keys, and they have not been checked against each agent. Antigravity's two keys hold because RimZ launches it with `queuedMessages` set to `"queue"` ([permission modes](../internals/agents/adapter_antigravity.md#permission-rules-sandbox-and-added-dirs)); an agy started by hand with `send-immediately` saved swaps them.

### Auto-compaction window

The `auto-compact` field on a profile, harness base, or team role sets the agent's auto-compaction ceiling, as a token count from 100k through 1M inclusive: `"200k"`, `"200000"`, or `"1m"`. RimZ rejects anything outside that range before launch, so `"200"` fails instead of meaning something different to each CLI. This is separate from [RimZ smart compaction](../guide/configuration.md#smart-compaction), which uses a seat line for a mid-turn reminder to compact and for compact-first delivery without changing the ceiling. Reminder participation derives from compact-command, context, and compaction coverage, a native turn-start hook, and a hook reply that carries added context. The configuration guide lists skipped kinds, and `rimz doctor` reports detected skips. Which agents accept a trailing instruction when you compact by hand is in [`rimz agents compact`](./cli/agents.md#compact).

| Agent | Auto-compaction window | How the agent receives it |
| --- | :--: | --- |
| Claude Code | ✓ | `--autocompact <tokens>`. Needs Claude Code 2.1.221 or later, and Claude caps it at the model's context window |
| Codex | ✓ | `-c model_auto_compact_token_limit=<tokens>`. Codex clamps it to 90% of the raw model window, not the session's usable window (normally 95% of raw). The compaction-scaled card pairs the effective point with the model's maximum capacity. A raw 272k window gives a 244,800-token point and a 258,400-token usable window. |
| Antigravity | ✓ | RimZ-enforced (no CLI flag): recorded on the launch record, shown on the compaction-scaled card when under the model window, and enforced mid-turn by steering `/compact <continue>` with a 10-minute cool-down. |
| Pi | ✓ | RimZ-enforced (no CLI flag): recorded and shown as on Antigravity, and enforced mid-turn by pressing Pi's interrupt key, typing its compact command, and sending the continue once the compaction ends, with the same cool-down. |
| Grok | ✓ | RimZ-enforced (no CLI flag): recorded and shown as on Antigravity, and enforced mid-turn by pressing Grok's interrupt key (`Ctrl+C`), typing `/compact`, and sending the continue once the compaction ends, with the same cool-down. |
| DeepSeek | ✗ | skipped with a warning at launch: `dsh-compaction-basic` runs its own built-in auto-compaction (`auto: true`, `thresholdRatio: 0.8`, `headroomTokens: 65536`) with no launch window flag, so RimZ does not layer a second ceiling on top |
| Every other agent | ✗ | skipped with a warning at launch: RimZ enforces a window only on an agent whose interrupt key and stop it has checked |

Profiles without an explicit or inherited `auto-compact` use their harness base's, then the machine [`[harness] auto_compact`](../guide/configuration.md#auto-compaction-ceiling) default: when unset, `272k` on every native-enforced or RimZ-enforced kind. An explicit token count replaces it; `"off"` applies no machine ceiling. This covers home, pack, and granted repository Markdown definitions. Bare-kind launches get no injected ceiling. A switch with `--harness` applies the unset default to the final enforced kind, and a switch to a provider with no enforcer silently drops this injected default, while a declared value warns instead. The clamps above still apply.

## The wiring matrix

The wiring matrix is the mechanism under the thirteen features: seventeen integration concerns, each naming one thing an adapter reads from or drives in its agent. Use it to find why a feature reads partial, or when [building an adapter](../contributing/agent-adapters.md).

<!-- BEGIN GENERATED: support-grid wiring -->
| Agent | `turn` | `perm` | `plan` | `ask` | `answer` | `compact` | `sub` | `remind` | `bg` | `bgsh` | `end` | `usage` | `live$` | `install` | `spend` | `tools` | `remote` |
| --- | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: |
| Claude Code | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● |
| Codex | ● | ● | ● | ● | ● | ● | ● | ● | – | ✗ | ? | ● | ● | ● | ● | ● | ● |
| Pi | ● | – | – | ● | ● | ● | ● | ● | – | – | ● | ● | ● | ● | ● | ● | ✗ |
| OpenCode | ● | ● | ● | ● | ✗ | ● | ● | ● | ? | ✗ | ● | ● | ? | ● | ● | ● | ✗ |
| Antigravity | ● | ● | ✗ | ● | ● | ● | ● | ● | ● | ● | – | ● | ● | ● | ✗ | ◐ | ✗ |
| Copilot | ? | ? | ✗ | ? | ✗ | ? | ? | ✗ | ? | ✗ | ? | ? | ? | ● | ✗ | ? | ✗ |
| Droid | ? | ? | ✗ | ? | ✗ | ? | ✗ | ● | ? | ✗ | ? | ? | ? | ● | ✗ | ? | ✗ |
| Amp | ? | ? | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ? | ✗ | ? | ✗ | ✗ | ● | ✗ | ? | ✗ |
| Kiro | ? | ? | ✗ | ? | ✗ | ✗ | ✗ | ✗ | ? | ✗ | ? | ? | ✗ | ● | ✗ | ? | ✗ |
| Qwen | ? | ? | ? | ? | ✗ | ? | ? | ● | ? | ✗ | ? | ? | ? | ● | ✗ | ? | ✗ |
| Qoder | ? | ? | ? | ? | ✗ | ? | ? | ● | ? | ✗ | ? | ✗ | ✗ | ● | ✗ | ? | ✗ |
| Kimi | ? | ? | ? | ? | ✗ | ? | ? | ✗ | ? | ✗ | ? | ? | ? | ● | ✗ | ? | ✗ |
| Grok | ● | ● | ? | ● | ✗ | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● | ◐ | ✗ |
| Hermes | ? | ? | ✗ | ? | ✗ | ✗ | ? | ✗ | ? | ✗ | ? | ? | ✗ | ● | ✗ | ? | ✗ |
| OMP | ? | ? | ✗ | ? | ✗ | ? | ✗ | ● | ? | ✗ | ? | ? | ? | ● | ✗ | ? | ✗ |
| Muse | ? | ? | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ? | ✗ | ? | ✗ | ✗ | ● | ✗ | ? | ✗ |
| MiniMax Code | ? | ? | ✗ | ✗ | ✗ | ? | ✗ | ● | ? | ✗ | ? | ✗ | ✗ | ● | ✗ | ? | ✗ |
| DeepSeek | ● | ● | ● | ● | ✗ | ● | ● | ✗ | ? | ✗ | ● | ● | ● | ● | ✗ | ◐ | ✗ |

<sub>● all essentials proven · ◐ some proven · ✗ unsupported · ? untested · – does not apply. `answer`, `remind`, and `install` rest on the action report (and `spend` and `remote` on typed adapter facts), where ● means RimZ implements the action or capability and not that a live agent answered.</sub>
<!-- END GENERATED: support-grid wiring -->

| Concern | What it drives |
| --- | --- |
| `turn` | Live status at every turn start and end. |
| `perm` | Permission prompts raising a waiting card. |
| `plan` | A plan-approval gate raising a waiting card as a plan approval. |
| `ask` | The agent's ask-the-user tool raising a waiting card. |
| `answer` | `rimz answer` driving a native prompt of the agent. |
| `compact` | Context compaction shown on the card. |
| `sub` | Child agents as nested rows. |
| `remind` | RimZ launch reminders reaching the agent's system or developer prompt. |
| `bg` | A turn parked on background work. |
| `bgsh` | Background shells listed in the card's waits section while they run. |
| `end` | The card clearing when the session closes. |
| `usage` | Context-window fill and token counts. |
| `live$` | The live dollar figure. |
| `install` | `rimz hooks install` setting up the reporting hooks. |
| `spend` | Account-level dollar history needed for [account budget caps](./cli/budget.md); an agent marked `✗` can still show estimated dollars in [`rimz stats`](./cli/stats.md). |
| `tools` | Named tool-call counts, live and historical. |
| `remote` | Provider remote control for pane or background sessions. |

Identical-tool loop detection needs both the tool name and its structured arguments on the hook, because a name-only match would flag legitimate repeated reads. Only Claude Code, Codex, and MiniMax Code send both. Every other agent has loop detection off.

## The lifecycle hook surface

The lifecycle grid tracks ten lifecycle signals folded into each agent's state. `rimz coverage --wiring` prints the same grid with the same five marks (`●`, `◐`, `✗`, `?`, `–`), and each agent's [mapping doc](#per-agent-mappings) lists the native hook event names behind each signal.

<!-- BEGIN GENERATED: support-grid lifecycle -->
| Agent | `registered` | `turn_started` | `turn_ended` | `tool_used` | `awaiting_input` | `subagent_started` | `subagent_stopped` | `compacting` | `compaction_ended` | `ended` |
| --- | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: | :--: |
| Claude Code | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● |
| Codex | – | ● | ● | ● | ● | ● | ● | ● | ● | ? |
| Pi | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● |
| OpenCode | ? | ● | ● | ● | ● | ● | ● | ● | ● | ● |
| Antigravity | – | ● | ● | ● | ● | ● | ● | ● | ● | – |
| Copilot | ? | ? | ? | ? | ? | ? | ? | ? | ? | ? |
| Droid | ? | ? | ? | ? | ? | ✗ | ✗ | ? | ? | ? |
| Amp | ? | ? | ? | ? | ? | ✗ | ✗ | ✗ | ✗ | ? |
| Kiro | ? | ? | ? | ? | ? | ✗ | ✗ | ✗ | ✗ | ? |
| Qwen | ? | ? | ? | ? | ? | ? | ? | ? | ? | ? |
| Qoder | ? | ? | ? | ? | ? | ? | ? | ? | ? | ? |
| Kimi | ? | ? | ? | ? | ? | ? | ? | ? | ? | ? |
| Grok | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● |
| Hermes | ? | ? | ? | ? | ? | ? | ? | ✗ | ✗ | ? |
| OMP | ? | ? | ? | ? | ? | ✗ | ✗ | ? | ? | ? |
| Muse | ? | ? | ? | ? | ? | ✗ | ✗ | ✗ | ✗ | ? |
| MiniMax Code | ? | ? | ? | ? | ? | ✗ | ✗ | ? | ? | ? |
| DeepSeek | ● | ● | ● | ● | ● | ● | ● | ● | ● | ● |

<sub>● all essentials proven · ◐ some proven · ✗ unsupported · ? untested · – does not apply.</sub>
<!-- END GENERATED: support-grid lifecycle -->

| Signal | What it records |
| --- | --- |
| `registered` | Session registered before the first prompt. |
| `turn_started` | A turn started running. |
| `turn_ended` | A normal turn finished and settled the card. |
| `tool_used` | A tool call completed and counted on the card. |
| `awaiting_input` | A permission prompt or native question paused the agent waiting on the user. |
| `subagent_started` | A child agent started and nested under its parent card. |
| `subagent_stopped` | A child agent stopped and settled its status. |
| `compacting` | Context compaction began. |
| `compaction_ended` | Context compaction finished. |
| `ended` | The session exited cleanly and cleared its card. |

`lost` sits outside the grid: it means the agent's multiplexer session died under it. No agent reports that, because its hooks stop firing at the moment of death, so RimZ derives it from the `rimz exec` launch wrapper for every agent.

Where `ended` is derived from pane liveness (Codex, Antigravity, Amp), RimZ clears the card on the next snapshot tick after the pane is gone, not at the instant the agent exits. Hermes's `ended` also comes from the `rimz exec` wrapper, because Hermes fires its session-finalize hook on `/new` as well as at exit.

Codex's `Interrupt` hook ends the turn with an interrupted outcome. RimZ does not install Codex's `SessionEnd` hook, because Codex also fires it when an idle app server unloads while the pane stays open.

## Per-agent mappings

Each agent's mapping doc carries its native hook event mappings, install target, resume and fork surface, and account probing, and links the upstream protocol reference. These are internals pages, written for contributors.

| Agent | Mapping | Upstream protocol |
| --- | --- | --- |
| Claude Code | [adapter_claude.md](../internals/agents/adapter_claude.md) | [claude-reference.md](../externals/agent-adapter/claude-reference.md) |
| Codex | [adapter_codex.md](../internals/agents/adapter_codex.md) | [codex-reference.md](../externals/agent-adapter/codex-reference.md) |
| Pi | [adapter_pi.md](../internals/agents/adapter_pi.md) | [pi-reference.md](../externals/agent-adapter/pi-reference.md) |
| OpenCode | [adapter_opencode.md](../internals/agents/adapter_opencode.md) | [opencode-reference.md](../externals/agent-adapter/opencode-reference.md) |
| Antigravity | [adapter_antigravity.md](../internals/agents/adapter_antigravity.md) | [antigravity-reference.md](../externals/agent-adapter/antigravity-reference.md) |
| Copilot | [adapter_copilot.md](../internals/agents/adapter_copilot.md) | [copilot-reference.md](../externals/agent-adapter/copilot-reference.md) |
| Droid | [adapter_droid.md](../internals/agents/adapter_droid.md) | [droid-reference.md](../externals/agent-adapter/droid-reference.md) |
| Amp | [adapter_amp.md](../internals/agents/adapter_amp.md) | [amp-reference.md](../externals/agent-adapter/amp-reference.md) |
| Kiro | [adapter_kiro.md](../internals/agents/adapter_kiro.md) | [kiro-reference.md](../externals/agent-adapter/kiro-reference.md) |
| Qwen | [adapter_qwen.md](../internals/agents/adapter_qwen.md) | [qwen-reference.md](../externals/agent-adapter/qwen-reference.md) |
| Qoder | [adapter_qoder.md](../internals/agents/adapter_qoder.md) | [qoder-reference.md](../externals/agent-adapter/qoder-reference.md) |
| Kimi | [adapter_kimi.md](../internals/agents/adapter_kimi.md) | [kimi-reference.md](../externals/agent-adapter/kimi-reference.md) |
| Grok | [adapter_grok.md](../internals/agents/adapter_grok.md) | [grok-reference.md](../externals/agent-adapter/grok-reference.md) |
| Hermes | [adapter_hermes.md](../internals/agents/adapter_hermes.md) | [hermes-reference.md](../externals/agent-adapter/hermes-reference.md) |
| OMP | [adapter_omp.md](../internals/agents/adapter_omp.md) | [omp-reference.md](../externals/agent-adapter/omp-reference.md) |
| Muse | [adapter_muse.md](../internals/agents/adapter_muse.md) | [muse-reference.md](../externals/agent-adapter/muse-reference.md) |
| MiniMax Code | [adapter_minimax.md](../internals/agents/adapter_minimax.md) | [minimax-reference.md](../externals/agent-adapter/minimax-reference.md) |
| DeepSeek | [adapter_deepseek.md](../internals/agents/adapter_deepseek.md) | [deepseek-reference.md](../externals/agent-adapter/deepseek-reference.md) |

## Agents not yet supported

An agent without an adapter runs fine in a pane, but shows as a plain process row: no card, no live state, no attention routing. A new agent gets support through one adapter over its hooks or local store ([adding an agent](../internals/agents/adapter.md#adding-an-agent)).

Two cases stay dark even for built-in agents. Remote sessions with no local pane (a `claude remote-control --spawn` worktree, or a Codex thread started from the web) are tracked but not shown. An agent whose hooks you declined at the consent prompt reports nothing until you run [`rimz hooks install`](./cli/hooks-trust.md#install-hooks).

## Third-party plugins

A process plugin connects a third-party agent through a shim that speaks RimZ's canonical event protocol. The path is under active development and not ready for outside use. Loaded plugins appear in `rimz coverage` with `?` in every cell; their manifest and `rimz agents check` describe what they emit and probe. The contract is [agent plugins](./agent-plugins.md).

## See also

- [Agents](../guide/fleet.md): launching agents and profiles.
- [Configuration](../guide/configuration.md#agent-profiles-commands-and-teams): where profiles, teams, and the skill library live on disk.
- [Token insight](../guide/insight.md): where the `live$` and `spend` figures surface.
- [Hooks and trust](./cli/hooks-trust.md): what `rimz hooks install` writes per agent.
- [The agent model](../internals/agents/model.md): the rollup, state machine, and adapter boundary.
- [Troubleshooting](../guide/troubleshooting.md): hooks not reporting.
