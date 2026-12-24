# Agent plugins

An agent plugin connects an agent CLI that RimZ has no built-in adapter for. It is a bundle directory with three parts. A manifest declares the agent's identity, launch flags, and what it reports. A shim, called by the agent's own hooks, translates native events into RimZ's canonical JSON envelope. Optional probe executables, run by RimZ, read spend, account, and version.

> **Early surface, not ready for public use.** The bundle format, the canonical envelope, and the probe contracts are under active development and change without notice. Prototype against them and send feedback, but do not depend on them in production.

A plugin is machine configuration: RimZ runs the launch, resume, and probe commands its manifest declares. Install only bundles you trust. Project configuration cannot register a plugin, so plugin commands sit outside [project trust](./cli/hooks-trust.md#project-trust).

## Register a bundle

`rimz agents register <kind>` creates a working skeleton under `~/.rimz/agents.d/<kind>/` (`$RIMZ_HOME/agents.d/<kind>/` when `RIMZ_HOME` is set):

```console
$ rimz agents register mybot
registered `mybot` at /home/me/.rimz/agents.d/mybot
edit agent.toml and README.md, then run `rimz agents register --check`
```

| File | Starts as |
| --- | --- |
| `agent.toml` | A valid manifest that emits only `session_start` and launches `bin = "<kind>"`. The optional `[launch]` flags, `[transcripts]`, and the `[probes]` entries are commented out. |
| `README.md` | The setup document `rimz doctor` points at. Write the agent's hook installation steps here. |
| `shim.sh` | The forwarding shim from [Shim contract](#shim-contract), executable. |
| `probes/spend` | A stub spend probe that returns no entries, executable. |
| `probes/account` | A stub account probe that reports logged out, executable. |

The scaffold's `[probes]` entries are commented out, so the stub probes do nothing until you uncomment them. Until then, `rimz agents check` prints `probes: none declared`.

`register` exits 1 and creates nothing for a kind that breaks the [kind rules](#top-level-keys), the reserved kind `fallback`, a built-in kind, alias, or launch variant such as `claude`, `agy`, or `opencode-mini`, a kind a valid bundle already uses, and a directory that already exists. `fallback` belongs to `[harness.prompt_cache_ttl]`.

`rimz agents register --check` validates every bundle under `agents.d` and creates nothing. It takes no kind. It prints `N agent plugin(s) valid`, or exits 1 listing each invalid manifest with its path and error:

```console
$ rimz agents register --check
error: agent plugin validation failed:
  /home/me/.rimz/agents.d/mybot/agent.toml: editing tool `edit` must also appear in tools.mutating
```

The complete [ScriptBot example](../../examples/agent-plugin/README.md) adds a fake agent, a shim, a priced spend probe, an account probe, and a fixture transcript.

## Check a plugin

`rimz agents check <kind>` is the authoring loop: run it after each change to the manifest, shim, or probes.

```sh
rimz agents check mybot
rimz agents check mybot --spend-file ~/.mybot/sessions/sess-123.jsonl
rimz agents check mybot --replay ./events.jsonl
```

| Flag | Effect |
| --- | --- |
| `--spend-file <PATH>` | Runs the spend probe on this transcript. Without it, the spend probe is reported `skipped`. |
| `--replay <JSONL>` | Parses each nonblank line as one envelope and steps it through RimZ's agent state machine, without touching any room. |

The report names and validates the manifest and runs each declared probe. The account and version probes run without a flag. This run used the manifest from [Manifest](#manifest) with the scaffold's stub probes. The stderr warning lines for undeclared events are left out:

```console
$ rimz agents check mybot --spend-file sess.jsonl --replay events.jsonl
plugin `mybot`
manifest: valid (/home/me/.rimz/agents.d/mybot/agent.toml)
probes:
  spend: ok (present, executable; ./probes/spend) — 0 entries
  account: ok (present, executable; ./probes/account) — canonical account response
  version: ok (present, executable; mybot --version) — mybot 1.4.2
replay: events.jsonl
LINE  EVENT           SIGNAL          STATE              RESULT
1     session_start   registered      idle               ok
2     turn_start      turn_started    running/reasoning  ok
3     tool_use        tool_used       running/acting     ok
4     context         context         running/acting     ok
5     awaiting_input  awaiting_input  waiting            warning: event `awaiting_input` is absent from manifest emits
6     turn_end        rejected        unchanged          error: invalid canonical envelope: invalid type: string "yes", expected a boolean
7     turn_end        turn_ended      success            ok
8     future_event    unknown         unchanged          warning: event `future_event` is absent from manifest emits
9     turn_start      rejected        unchanged          error: lifecycle observation has no agent identity
final AgentState:
  sess-123: status=success, phase=idle, compacting=false
error: agent plugin check failed
```

Each probe line is `ok`, `skipped`, or `failed`. Then come the executable's state (`present, executable`, `present, not executable`, or `missing`), the command, and a detail: the entry count, `canonical account response`, the version string, or the failure reason.

A replay row's `SIGNAL` is one of these:

- the lifecycle signal the envelope produced, such as `turn_started`
- `context` for a `context` event
- `unknown` for an event name outside [the vocabulary](#events)
- `rejected` when RimZ would drop the envelope

`STATE` is the agent's state after the row: `<status>` or `<status>/<phase>`, `<status>/compacting`, `ended` after `session_end`, or `unchanged`. A row is rejected for invalid JSON or a missing `hook_event_name` (its `EVENT` reads `-`), a field of the wrong type, a `protocol` other than 1, a missing `session_id`, or an `agent_id` that fails [subagent identity](#subagent-identity). An event missing from `emits` is accepted with a warning, as live ingestion accepts it. `final AgentState` lists each session still open at the end, or reads `none`.

Replay differs from a live room in two places. A live room drops the rejected envelopes without an error. And a live room records no waiting state for `awaiting_input` when the manifest sets `native-ask-ui = false`, while replay still shows `waiting` ([capabilities](#capabilities)).

`check` exits 1 when any declared probe is missing, is not executable, or fails, when any replay row is rejected, or when the `--replay` file cannot be read. With a spend probe declared, a `--spend-file` that does not exist fails the spend probe. Without one, `--spend-file` is ignored. `check --spend-file` also fails a spend entry whose timestamp is not RFC 3339, which a live room skips. `check` refuses a built-in kind, alias, or launch variant, a kind with no bundle, and an invalid manifest, printing the manifest error:

```console
$ rimz agents check mybot
error: manifest invalid: /home/me/.rimz/agents.d/mybot/agent.toml: editing tool `edit` must also appear in tools.mutating
```

## Bundle layout

```text
~/.rimz/agents.d/mybot/
├── agent.toml        manifest
├── README.md         setup-doc: how to install the agent's hooks
├── shim.sh           called by the agent's hooks
└── probes/
    ├── spend
    └── account
```

RimZ reads every `agents.d/*/agent.toml` once per process. The directory name must equal the manifest's `kind`.

These plugin manifests remain TOML. They register provider kinds and are separate from the [Markdown definitions](./definitions.md) that select models, tools, crafts, and team seats.

RimZ installs no hooks for a plugin: `rimz hooks install` has no installer for an unknown agent, so wiring the agent's native hooks to the shim is the bundle's job, documented in its `setup-doc`.

## Manifest

A manifest using every field that has an effect:

```toml
protocol = 1
kind = "mybot"
display-name = "MyBot"
process-names = ["mybot", "node"]
emits = ["session_start", "turn_start", "turn_end", "tool_use", "context"]
setup-doc = "README.md"

[brand]
emblem = "[mb]"
color = 141
color-rgb = [175, 135, 255]

[capabilities]
native-ask-ui = true
subagents = false
registers-lazily = false
reports-start-on-resume = false
context-usage = true

[tools]
mutating = ["write", "shell"]
editing = ["write"]

[launch]
bin = "mybot"
args = []
model-flag = "--model"
effort-flag = "--effort"
system-prompt-file-flag = "--system-prompt-file"
resume = ["mybot", "--resume", "{session_id}"]
compact-command = "/compact"

[launch.permission-args]
ask = []
auto = ["--auto"]
yolo = ["--yolo"]
plan = ["--plan"]

[transcripts]
globs = ["~/.mybot/sessions/*.jsonl"]
thread-key = "per-file"

[probes]
spend = ["./probes/spend"]
account = ["./probes/account"]
version = ["mybot", "--version"]
```

Keys are kebab-case. RimZ ignores keys it does not recognise in every table, so a misspelled key such as `native_ask_ui` has no effect and raises no error. `rimz agents check` validates the manifest and runs its declared probes.

### Top-level keys

| Key | Required | Meaning |
| --- | --- | --- |
| `protocol` | yes | Must be `1`. |
| `kind` | yes | The agent's name in `rimz agents <kind>`, profiles, and addresses. Lowercase letters, digits, and `-`, starting and ending with a letter or digit. Must equal the bundle directory name and differ from every built-in kind, alias, launch variant, and other plugin. `fallback` is reserved for prompt-cache configuration. |
| `display-name` | yes | Name shown in the sidebar and reports. Must not be empty. |
| `process-names` | yes | Process names RimZ matches to find the agent running in a pane. At least one, none blank, no duplicates. A name that a built-in agent also uses stays with the built-in agent, and a name that two plugins list goes to the plugin whose `kind` sorts first. |
| `emits` | yes | The canonical events the shim sends, from [Events](#events). Must include `session_start`, which creates the session. No duplicates or unknown names. |
| `setup-doc` | yes | Path to the hook installation guide, relative to the bundle. The file must exist. |

### `[brand]`

| Key | Default | Meaning |
| --- | --- | --- |
| `emblem` | the shared fallback emblem | Short text shown as the agent's emblem. RimZ draws its first four rows, and `rimz agents check` warns when there are more. A plugin ships no pixel logo; a user's `[theme.providers.<kind>] logo` can give it one. |
| `color` | `141` | Terminal 256-color index. |
| `color-rgb` | `[175, 135, 255]` | Truecolor value. |

### `[capabilities]`

Every key defaults to `false`.

| Key | Meaning |
| --- | --- |
| `native-ask-ui` | The agent shows its own permission, plan, and question prompts. RimZ records `awaiting_input` as a waiting agent only when this is `true`. When `false`, those events change nothing. |
| `subagents` | The agent runs child agents. Child cards follow the `subagent_start` and `subagent_end` events whatever this is set to. |
| `registers-lazily` | The agent can be running before its first `session_start` arrives, so RimZ binds a late session to its pane by working directory. |
| `reports-start-on-resume` | A resume fires `session_start` under the resumed session id before the first prompt. A message to a resumed subagent then waits for that event instead of one delivery window, and fails at its deadline without it. Leave it `false` unless the agent does this. |
| `context-usage` | Enables live context tracking when the shim sends context figures on lifecycle events instead of dedicated `context` events. Emitting `context` enables live context tracking too. |
| `background-tasks` | Accepted and has no effect. |

### `[tools]`

| Key | Meaning |
| --- | --- |
| `mutating` | `tool_name` values that change files or state. A `tool_use` naming one, with `is_error` false, counts as a mutation. No duplicates. |
| `editing` | `tool_name` values that edit files. Each must also appear in `mutating`. No duplicates. |

### `[launch]`

Without `[launch]`, RimZ has no command to start the agent. With it, `rimz agents mybot "fix the parser"` runs `bin`, then `args`, then the arguments RimZ adds for the launch (the permission mode's arguments, the model, effort, and prompt-file flags, and any `--` passthrough arguments), then `--` and the prompt. A launch without a prompt ends at the added arguments.

| Key | Meaning |
| --- | --- |
| `bin` | Executable. Must not be empty. |
| `args` | Arguments always passed after `bin`. |
| `model-flag` | Flag that takes the `model` value, as in `--model mybot-pro`. |
| `effort-flag` | Flag that takes the `effort` value. |
| `system-prompt-file-flag` | Flag that takes the path of the composed system prompt file and replaces the agent's system prompt. Declare it only for a flag that reads a file and replaces the whole prompt. |
| `resume` | Full argv to resume a session. Must not be empty and must contain `{session_id}`, which RimZ replaces with the session id. |
| `compact-command` | Text RimZ sends into the pane to compact the agent (`rimz agents compact` and smart compaction). Must not be empty. RimZ sends it bare: `rimz agents compact` refuses an instruction for a plugin, and refuses the plugin entirely unless `emits` includes `turn_start`. |

A launch that sets `model` or a system prompt (`--system-prompt-file`, a definition body, or a harness base) fails before any pane opens when the matching flag is not declared. A missing `effort-flag` instead warns and launches without the requested effort. A launch that sets `auto-compact`, `fast`, or `code-mode` warns and runs without that setting for a plugin, since the manifest has no switch for it ([auto-compaction window](./agent-support.md#auto-compaction-window)). Invalid auto-compact counts still refuse.

`[launch.permission-args]` holds the arguments each permission mode (`ask`, `auto`, `yolo`, `plan`) appends. Each defaults to no arguments, so the agent keeps its own default. When `yolo` is non-empty, `auto-approve` joins the Yolo group: RimZ records `auto-approve`, appends the `yolo` arguments, runs no delayed press, and warns that `auto-approve` runs as yolo on the plugin; when `yolo` is empty, `auto-approve` maps to `auto` and stays manual. Modes are described in [permission modes](./agent-support.md#permission-modes).

### `[transcripts]`

| Key | Default | Meaning |
| --- | --- | --- |
| `globs` | none | Transcript file patterns. `~/` expands to `$HOME`, an absolute pattern stands as written, and a relative pattern resolves from the bundle directory. |
| `thread-key` | `per-file` | `per-file` counts each transcript file as one session, and `session-dir` counts each directory as one. |

Spend history needs both `[transcripts]` and a spend probe: RimZ sends each matching file to the probe.

### `[probes]`

Each probe is an argv array: `spend`, `account`, and `version`. A declared probe must name an executable as its first element. See [Probe contracts](#probe-contracts).

### Paths

An executable in `bin`, `resume`, or a probe resolves the same way. An absolute path is used as written, a path containing `/` (such as `./probes/spend`) resolves from the bundle directory, and a bare name (such as `mybot`) is looked up on `PATH`.

## Canonical event envelope

The shim sends one JSON object per event. Three fields are required:

| Field | Meaning |
| --- | --- |
| `protocol` | `1`. Any other value is dropped. |
| `hook_event_name` | One of the [events](#events). |
| `session_id` | The root session's id. An event without one updates no session. |

### Subagent identity

A child agent's events carry the parent's id in `session_id` and the child's own id in `agent_id`. A `subagent_start` or `subagent_end` is dropped when its `agent_id` or `session_id` is missing or blank, or when the two are equal. Any other event whose `agent_id` differs from its `session_id` is treated as the child's and dropped, so it never advances the parent.

### Shared fields

Any event may carry these optional fields:

| Field | Type | Meaning |
| --- | --- | --- |
| `agent_id` | string | Child id, see [Subagent identity](#subagent-identity). |
| `cwd` | string | Working directory. RimZ uses it to match the agent to a worktree. |
| `model` | string | Model in use. |
| `effort` | string | Effort level in use. |
| `context_pct` | integer | Percent of the context window used. Values above 100 read as 100. When sent beside `total_tokens` with no `context_window` (and no `default_context_window`), RimZ uses it for the gauge and percent thresholds while displaying `total_tokens`; once a window is known, tokens over the window win. |
| `context_window` | integer | Context window size in tokens. |
| `total_tokens` | integer | Tokens in context (read on both lifecycle and `context` events). |
| `input_tokens`, `output_tokens` | integer | Token counts for the latest turn. |
| `cache_read_input_tokens`, `cache_write_input_tokens` | integer | Cache token counts. |
| `transcript_path` | string | The session's transcript file. |
| `total_cost_usd` | number | Session cost in US dollars. Read from `context` events only. |
| `rate_limits` | object | `{"windows": [...]}` in the [window shape](#account). Read from `context` events only. |

### Events

| Event | Event fields | Effect |
| --- | --- | --- |
| `session_start` | none | Registers the session. |
| `turn_start` | `prompt?` | Starts a turn. `prompt` becomes the turn's task. Required in `emits` for `rimz message` delivery. |
| `turn_end` | `errored?`, `error_message?`, `last_assistant_message?` | Ends the turn, as failed when `errored` is `true`, or as paused when `error_message` reads as a rate limit, spend limit, or overload. `last_assistant_message` becomes a supervised run's output. Required alongside `session_start` and `turn_start` in `emits` to park messages or run supervised (`rimz agents -p`, `rimz subagents`, loops, workflows). |
| `tool_use` | `tool_name?`, `is_error?` | Records tool activity, classified by [`[tools]`](#tools). |
| `awaiting_input` | `ask` (`permission`, `diff_review`, `plan_approval`, or `question`), `question?` | Marks the agent waiting, when `native-ask-ui = true`. |
| `compaction_start` | none | Marks the agent compacting. |
| `compaction_end` | `trigger?` (`auto` or `manual`) | Ends compaction. |
| `subagent_start` | child `agent_id` | Registers a child under the parent `session_id`. |
| `subagent_end` | child `agent_id`, `errored?`, `outcome?` (`succeeded`, `failed`, or `cancelled`) | Ends the child, deriving `errored` from `outcome` (`true` for `failed`, `false` for `succeeded` or `cancelled`) when `errored` is omitted, and carrying the optional provider-reported outcome (`cancelled` renders distinct from success and failure on the card). When both `errored` and `outcome` are present, they must agree (`errored: true` only with `failed`, `errored: false` with `succeeded` or `cancelled`). |
| `session_end` | none | Ends the session and hides its card. The session stays available to resume. |
| `context` | shared fields, plus the context fields below | Updates the card's context, cost, and rate limits without changing state. |

A `context` event also accepts these optional fields from RimZ's [`AgentContext`](../../crates/rimz/src/agents/context.rs) record: `session_name`, `session_preview`, `model_id`, `model_display_name`, `model_provider`, `sub_provider`, `effort`, `fast`, `thinking_enabled`, `output_style`, `vim_mode`, `agent_version`, `exceeds_200k_tokens`, `cost`, `tokens`, `rate_limits`, `last_cache_write`, `pr`, and `account`. Protocol 1 ignores `permission_mode`, `request_retry`, and RimZ's internal context fields (`turn_error`, `settle`, `permission_settle`, `post_compaction_estimate`, `model_context_limits`, `recorded_request_at`, `unstopped_rest_at`, `turn_opened_by`, `wait_observed_at`, and `wait_released_at`). `fast` is a live boolean reading: `false` clears the fast-mode badge, while an absent value preserves the last live reading or launch fallback. `last_cache_write` is the newest cache-writing request's retention: `"5m"`, `"1h"`, or `"unsplit"`. A split observation overrides static lifetime settings, even `off` or `infinite`. `unsplit` falls through to them, and omission keeps the prior observation ([cache lifetimes](../guide/configuration.md#idle-compaction)). The top-level `model`, token, `context_pct`, `total_cost_usd`, and `rate_limits` fields fill the same record when its own fields are absent or `null`. RimZ sets `source` and `observed_at` itself.

### Dropped envelopes

RimZ drops an envelope without an error, changing nothing, when a field has the wrong type (such as `"errored": "yes"`), `awaiting_input` has no valid `ask`, `subagent_end` pairs disagreeing `errored` and `outcome` values, `protocol` is not 1, or `hook_event_name` differs from the shim's `--event`. An event name outside the vocabulary is also ignored. An event that is valid but missing from `emits` is processed, and RimZ logs a warning once per event. Add it to `emits` so runtime capabilities derived from the manifest match what the shim sends. `rimz agents check --replay` shows each of these decisions.

## Shim contract

The agent's hook calls the shim with the event name as its argument and the envelope on stdin. The scaffold's shim forwards an envelope that is already canonical:

```sh
#!/bin/sh
set -eu
event=${1:?canonical event name}
exec rimz hooks feed --source mybot --event "$event"
```

`--source` is the plugin's `kind`. `--event` is optional. Without it, RimZ reads the event from `hook_event_name`, and when both are given they must match.

`rimz hooks feed` prints nothing on stdout for a plugin event. A dropped envelope and empty stdin still exit 0. Nonempty stdin that is not JSON exits 1 with `error: parsing hook payload`. Plugin hooks stay neutral so the user answers in the agent's own UI (delayed `auto-approve` is opt-in on eligible built-in adapters, never plugins). Before setting `native-ask-ui = true`, confirm that an empty, successful hook response leaves the agent's prompt in place.

## Probe contracts

Probes are optional enrichment. RimZ runs each one in the bundle directory, with stdin, stdout, and stderr piped:

| Limit | Value |
| --- | --- |
| Time | Killed after 3 seconds. |
| stdout | At most 1 MiB. |
| stderr | The first 16 KiB, quoted in the warning when the probe exits nonzero. |
| Failure | A missing executable, nonzero exit, timeout, oversized output, or invalid JSON drops that reading and logs a warning. Session state is never affected. |

### Spend

RimZ sends one JSON line per transcript file matched by [`[transcripts]`](#transcripts):

```json
{"file":"/home/me/.mybot/sessions/sess-123.jsonl","cursor":{"line":18}}
```

`cursor` is `null` on the first request for a file, and afterwards whatever the probe last returned (`null` again when the probe returned no `cursor`). Return the entries after that cursor and a new cursor:

```json
{
  "entries": [
    {
      "thread_id": "sess-123",
      "timestamp": "2026-06-01T12:00:00Z",
      "model": "mybot-pro",
      "input_tokens": 1200,
      "output_tokens": 300,
      "cache_read": 400,
      "cache_write": 100,
      "cost_usd": 0.02
    }
  ],
  "cursor": {"line":19},
  "origin": "/work/project"
}
```

| Field | Meaning |
| --- | --- |
| `entries[].timestamp` | Required, RFC 3339. An entry with an unparseable timestamp is skipped. |
| `entries[].cost_usd` | Cost in US dollars, used as given: RimZ applies no price table. Missing or non-finite counts as 0. |
| `entries[].thread_id`, `model`, `input_tokens`, `output_tokens`, `cache_read`, `cache_write` | Optional. Token counts still appear in `rimz stats` when cost is 0. |
| `cursor` | Any JSON value. RimZ returns it unchanged on the next request. |
| `origin` | Optional working directory the transcript belongs to. |

### Account

The account probe gets empty stdin and prints one JSON object:

```json
{"plan":"pro","account_id":"account-123","rate_limit_windows":[{"used_percentage":42,"duration_mins":300,"resets_at":"2026-06-01T17:00:00Z","source":"authoritative"}]}
```

| Field | Meaning |
| --- | --- |
| `plan` | Plan name shown on the provider label. |
| `account_id` | Identity label for the account. |
| `rate_limit_windows` | Usage windows for the provider dashboard. RimZ keeps each window's `observed_at` if supplied, or stamps it with the time before the probe ran. |
| `logged_out` | `true` reports the user logged out. A response with none of `plan`, `account_id`, and `rate_limit_windows` counts as logged out too. |

Each window uses the fields listed in [accounts window fields](./cli/accounts.md#json-output): `used_percentage` (an integer from 0 to 100), `resets_at`, and either `duration_mins` for a time window or `scope` for a named quota. A `scope` needs both `id` and `label`. With known usage, an optional `amount` pair carries `used` and `limit` as unsigned integers in the same units across the account's unscoped windows. Its limit must be positive, and usage may exceed it. Derive the percentage by flooring `used * 100 / limit`, capped at 100. Omit `amount` when unknown, rather than sending null. Set `source` to `"authoritative"` when the reading comes from the provider's usage API. Without it, the reading counts as best-effort. Set `fixed_period` to `true` for a window whose clock runs independently of usage, such as a billing month, and keep `duration_mins` stable as its identity and nominal length. Such a window counts down even at zero usage. Omit `fixed_period` or send `false` for the default sliding-window detection. A window of the wrong shape, such as a fractional `used_percentage` or a zero amount limit, invalidates the whole response. A `context` event from a live session may send the same windows in `rate_limits`.

A named quota with no fixed length carries a `scope` with a stable `id` and a short `label` (three cells fit the dashboard slot) and no `duration_mins`:

```json
{"plan":"business","account_id":"account-123","rate_limit_windows":[{"scope":{"id":"build_minutes","label":"bld"},"used_percentage":42,"resets_at":"2026-06-01T17:00:00Z","source":"authoritative"}]}
```

Without `duration_mins`, the dashboard shows the reset time but no refill, burn pace, or not-started state. A window with both `scope` and `duration_mins` is a sub-cap: it draws as a tick on the unscoped window of the same duration, and not at all when that window is absent. The [provider dashboard](../interface/sidebar.md#the-provider-dashboard) shows how bars and ticks read.

```json
{"logged_out":true}
```

### Version

The version probe gets empty stdin. Its first non-empty stdout line, trimmed, is the agent version. Output with no such line, or that is not UTF-8, reports no version, and `rimz agents check` marks the probe `failed`.

## Coverage and doctor

`rimz coverage` lists every valid plugin after the built-in agents with `?` in every cell (`untested: plugin adapter` in JSON), because plugins are not graded against the built-in sample corpus. The manifest's `emits`, `[capabilities]`, and `[probes]` instead determine which runtime capabilities RimZ enables for the plugin:

- `session_start`, `turn_start`, and `turn_end` in `emits` mark turn lifecycle ready (required for message parking, supervised runs, loops, and workflows); `turn_start` alone is required for `rimz message` delivery and `rimz agents compact`.
- `awaiting_input` in `emits` with `native-ask-ui = true` records waiting asks.
- `compaction_end` in `emits` makes RimZ count a compaction as finished only when that event reports it. Without it, an open compaction also counts as finished at the agent's next lifecycle event. `compaction_start` and `compaction_end` together, with `compact-command`, `turn_start`, and live context tracking, allow [smart compaction](../guide/configuration.md#smart-compaction) when a message is about to reach the resting agent.
- `context` in `emits` (or `context-usage = true`) enables live context tracking; `context` in `emits` also enables live cost reconciliation.
- A declared `spend` probe marks authoritative account spend available (enabling account budget caps); a declared `account` probe enables account login and usage reads.

`rimz doctor` prints an `AGENT PLUGINS` section when any `agents.d/*/agent.toml` exists. Its columns are `AGENT`, `STATUS`, `MANIFEST`, and `DETAIL`, with one row per manifest:

| Status | Detail |
| --- | --- |
| `valid` | The setup document's path. |
| `valid; probe unavailable` | The names of the declared probes that are missing or not executable, joined by commas. Counted as a warning. |
| `invalid` | The manifest error. Counted as a problem. |

Under a valid manifest, each declared probe gets its own row: `<name> probe` in `AGENT`, `executable`, `not executable`, or `missing` in `STATUS`, and the probe command in `DETAIL`. A missing or non-executable probe counts as a warning.

An invalid bundle under `agents.d` is skipped: `rimz start` warns, records every manifest error, and names `rimz agents register --check`, while the room still opens. For a non-built-in kind, the broken kind is absent and cannot launch, and `rimz hooks feed --source <kind>` exits 0 with no output and reads nothing from stdin so the agent's hooks keep working while you fix the manifest. If an invalid bundle directory uses a built-in kind, alias, or launch variant, the built-in still resolves and launches as usual, and built-in kinds and aliases still handle `rimz hooks feed` as usual.

## Protocol version

`protocol = 1` in the manifest and `"protocol": 1` in each envelope name the only version RimZ reads. A manifest declaring another version is invalid, and an envelope carrying another version is dropped.

## See also

- [Agent control CLI: register a third-party kind](./cli/agents.md#register-a-third-party-kind): where `register` and `check` sit among the `rimz agents` verbs.
- [Agent support](./agent-support.md): the feature, wiring, and lifecycle grids plugins appear in.
- [Agent plugin internals](../internals/agents/plugin.md): how RimZ loads bundles, decodes envelopes, and runs probes.
