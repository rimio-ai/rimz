# Launch middleware

Launch middleware is an ordered chain of machine-local JavaScript ES modules evaluated before RimZ admits a fresh agent seat. Each middleware receives a frozen seat request, a frozen launch context, and a `next` callback that invokes the next middleware or RimZ's own seat resolver, and returns an accepted plan, a rejection, or a hold.

For an introduction with a working example, see [configuration → launch middleware](../guide/configuration.md#launch-middleware). For the architecture, boundaries, and design rationale, see [the middleware internals](../internals/harness/middleware.md).

## Files and loading

Declare the chain in `~/.rimz/config.toml` under `[middleware]`:

```toml
[middleware]
launch = ["first", "second"]
```

- Each entry in `middleware.launch` is a non-empty file stem containing no `/`, `\`, or NUL byte, and cannot be `.` or `..`. Each stem `<stem>` resolves to `~/.rimz/middleware/<stem>.js` (`$RIMZ_HOME/middleware/<stem>.js` when `RIMZ_HOME` is set).
- An absent `[middleware]` table, an absent `launch` key, or `launch = []` leaves the chain empty. An empty chain reads no files and creates no QuickJS runtime.
- A non-list `launch` value, a non-string, empty, separator- or NUL-containing, or `.`/`..` entry, or any key under `[middleware]` other than `launch` and `data` makes `config.toml` unreadable and refuses launches and strict config reads. A `[middleware]` table in project `.rimz/config.toml` warns as a machine-only key and is ignored.
- Each module must be a regular UTF-8 file inside the canonical `~/.rimz/middleware` directory (a symlink whose target leaves that directory is refused) and must fit within the 32 MiB memory limit.
- Each module must export a default function: `export default function (req, ctx, next) { ... }`. Top-level `await` is refused.
- Static relative imports starting with `./` or `../` are allowed when the target resolves canonically to a regular UTF-8 file inside the canonical `~/.rimz/middleware` directory. Import attributes (`with { ... }`) and dynamic `import()` are refused.
- RimZ loads all listed stems and their static imports once per launch attempt and snapshots their source bytes in memory, so every seat in one attempt sees the same files. Each seat evaluates the chain in a fresh QuickJS runtime and context, so module-level variables never carry from one seat to another.
- Room entry and `rimz doctor` run the same loader on every listed stem: each module's top level runs under the per-file [limits](#limits), and no middleware function is called. Room entry still opens and records one warning per failing stem (naming the stem, file, load error, enabled chain, and fix); `rimz doctor` reports each file under `MACHINE CONFIG` (and JSON `machine_config.launch_middleware_checks`).
- Middleware runs on fresh launches (typed, supervised `-p`, subagent, MCP `agent`, `team`, and `subagent`, loop fire, workflow `agent` and `team` steps, and `rimz message --create`), including reconcile-only re-issues onto a live cohort (so a rejection, `hold`, refusal, or missing listed file blocks them, while `limit` passes without holding or rejecting a launch that starts no seat), on fresh refill seats in `--continue` cohort resumes and lane resumes (`rimz agents resume <lane>` with or without `--fresh`), on override molts (`rimz agents molt` or MCP `self_molt` with `--harness`, `--model`, or `--effort`), and on conversation forks (`rimz agents fork`). Command-only layouts load and validate the listed chain (refusing on a missing or broken file) without evaluating any agent seats. Replay paths that do not choose a seat afresh (recorded seats in `--continue` and lane resume, `rimz agents resume @<ref>`, `rimz agents restart`, plain `rimz agents molt` and plain MCP `self_molt`, room rebirth including its fresh team refill seats, supervised retries, child follow-ups, unload wakes, startup relaunches, and loop deliver fires) do not run middleware.

## Data sources

A data source is a command RimZ runs on a schedule, outside any launch, whose JSON stdout it caches for launch middleware to read. Declare each source in `~/.rimz/config.toml` as a `[middleware.data.<name>]` table:

```toml
[middleware.data.billing]
command = ["my-billing-probe", "--json"]
every = "5m"
timeout = "10s"
```

| Key | Value | Default |
| --- | --- | --- |
| `command` | Argv array of strings whose first entry names a non-empty program. RimZ runs it without a shell; run a pipeline as `["sh", "-c", "..."]`. | Required |
| `every` | Refresh interval, a duration from `10s` to `24h` (`s`, `m`, `h`, `d`). | `"5m"` |
| `timeout` | Longest run before RimZ kills the command, a duration from `1s` to `1m` (`s`, `m`, `h`, `d`). | `"10s"` |

- `<name>` starts with a lowercase ASCII letter, continues with lowercase ASCII letters, digits, `_`, and `-`, and is at most 64 bytes.
- A malformed name, a row that is not a table, a missing or malformed `command`, an unparsable or out-of-range duration, or a key other than `command`, `every`, and `timeout` makes `config.toml` unreadable, as a malformed `launch` list does, with an error naming the key and the file.
- `rimz config set` and `rimz config unset` refuse `middleware.data` and every key under it, and `rimz config set middleware` refuses a table holding `data`, naming `config.toml` to edit. While `config.toml` declares a source, `rimz config set middleware` and `rimz config unset middleware` refuse too, naming `middleware.launch` and `config.toml` ([what set refuses](./cli/config.md#what-set-refuses)); `rimz config set middleware.launch` and `rimz config unset middleware.launch` leave the data source rows as they are. `rimz config get middleware.data.<name>` prints a declared row with its defaults filled in.
- Removing a `[middleware.data.<name>]` table stops its refreshes and leaves its cache record and lock file in place.

### Refresh

A refresh runs one source's command and replaces its cache record:

- The command runs directly (no shell) in its own process group, with stdin from `/dev/null`, from `$HOME` (the RimZ home directory when `HOME` is unset or empty), with RimZ's environment minus `RIMZ_CHANNEL`, `RIMZ_WORKTREE_PATH`, the room pin (`RIMZ_WORKSPACE_ID` and `RIMZ_PROJECT_ROOT`), every `RIMZ_AGENT_*` and `RIMZ_LOOP_*` variable, the run, team, launch, and workflow variables, the mount-view markers, and the multiplexer pane variables.
- A run succeeds when the command exits `0` within `timeout` and its stdout, at most 256 KiB, parses as one JSON value (surrounding whitespace allowed). The record stores the value, its `read_at` takes the time the run started, and its `last_attempt_at` the time the run ended.
- Any other result keeps the record's previous `value` and `read_at`, sets `last_attempt_at` to the time the run ended, and stores `error`. At `timeout`, or once stdout passes 256 KiB, RimZ kills the command's whole process group.
- `error` is one line of at most 1 KiB, with whitespace runs collapsed to single spaces and control characters written as escapes (an escape byte reads `\u{1b}`): the reason, then `; stderr: ` and the end of the command's stderr (RimZ keeps its last 4 KiB) when stderr is not empty.

| Reason | Cause |
| --- | --- |
| `` could not run `<program>`: <error> `` | The program could not start, for example because it is not on `PATH`. |
| `timed out after <timeout>` | The command outlived `timeout`. |
| `output exceeded 256 KiB` | Stdout passed 256 KiB. |
| `exited with status <code>` | The command exited non-zero. |
| `killed by signal: <n> (<NAME>)` | A signal ended the command. |
| `output is not one JSON value: <parse error>` | Stdout is empty, is not JSON, or holds more than one value. |

A source is due when its cache holds no readable record, its record names a different `command` than the declaration, or its last attempt, successful or not, ended `every` or more ago or carries a future time. A failing source therefore runs once per `every`.

Three things refresh due sources, one source at a time in name order:

- `rimz middleware refresh` ([below](#rimz-middleware-refresh)).
- Each open room's sidebar host, at most once every 10 seconds, checks whether any source is due and, when one is, starts one detached `rimz middleware refresh`.
- `rimz loop tick`, which the [loop timer](./cli/loop.md#timer) runs, checks after its task walk, whether or not any room is open, and when a source is due starts one `rimz middleware refresh` that outlives the tick (in its own transient scope under systemd, in its own process group otherwise) without waiting for it. A failed start logs a warning and leaves the tick's result alone. A tick that refuses its pass because it cannot start loop runs outside the timer's unit starts no refresh either.

With no room open and no active loop timer, nothing refreshes, and `rimz doctor` warns.

Each source refreshes under the lock `~/.rimz/cache/middleware-data/<name>.lock`. A refresher that finds the lock held skips that source and goes on to the next, while `--force` waits for it, up to the source's `timeout` plus 30 seconds. Without `--force`, a refresher checks again under the lock whether the source is still due, so two refreshers do not run one source twice in one interval.

### Cache record

Each source's record is `~/.rimz/cache/middleware-data/<name>.json` (`$RIMZ_HOME/cache/middleware-data/<name>.json` when `RIMZ_HOME` is set), one JSON object:

| Field | Value |
| --- | --- |
| `v` | Record version, `1`. |
| `command` | The argv that produced the record. |
| `value` | The last successful JSON value, `null` before any success. |
| `read_at` | RFC 3339 time the last successful refresh started, or `null`. |
| `last_attempt_at` | RFC 3339 time the last refresh ended, successful or not. |
| `error` | The last refresh's error, `null` after a success. |

Reading a source never runs its command, takes a lock, or writes. A reader returns `value` only when `read_at` is set, and reads a missing record as `not refreshed yet`, a record whose `command` differs from the declaration as `command changed since the last refresh`, and an unparsable record or one of another version as `cache unreadable: <error>`. `rimz doctor` lists each source under `MACHINE CONFIG` with its last read and verdict ([doctor](./cli/getting-started.md#diagnose-with-doctor)).

### `rimz middleware refresh`

```sh
rimz middleware refresh [NAME...] [--force]
```

Runs the selected sources that are due, one at a time in name order, and prints one line per source. It needs no room.

| Argument | Effect |
| --- | --- |
| `NAME...` | Declared source names to refresh. Default: every declared source. An undeclared name fails before any refresh with `` unknown middleware data source `NAME`; declared: <names> `` (`none` when no source is declared). |
| `--force` | Run each selected source whether or not it is due, waiting for a refresh in progress instead of skipping it. |

| Line | Meaning |
| --- | --- |
| `<name>: refreshed` | The command succeeded and the record holds its value. |
| `<name>: not due (read <age> ago, next refresh in <wait>)` | The last attempt is newer than `every`. `read <age> ago` reads `no successful read` when no refresh has succeeded. |
| `<name>: skipped, a refresh is in progress` | Another refresher holds the source's lock. |
| `<name>: failed: <error>` | The refresh failed and the record keeps its previous value. |

With no source declared, it prints `no middleware data sources declared; add [middleware.data.<name>] to ~/.rimz/config.toml` and exits `0`. An unreadable `config.toml` refuses the command with its error. It exits `0` when no selected refresh failed, `1` when one failed (after every line, with `<n> middleware data source(s) failed to refresh` on stderr) or `config.toml` is unreadable, and `2` for an undeclared `NAME`.

## Signature and globals

Each middleware module's default export runs synchronously with three arguments:

```js
export default function (req, ctx, next) {
  return next(req)
}
```

- `req`: deep-frozen [request object](#request-object) for this seat.
- `ctx`: deep-frozen [context object](#context-object) for this launch and seat.
- `next(request)`: validates and freezes `request` as a request object, invokes the next middleware in the chain (or RimZ's seat resolver at the innermost layer), and returns a deep-frozen [plan object](#plan-object). `next` cannot be called re-entrantly or outside its own middleware invocation.

Seven global helpers are installed in every middleware runtime:

| Global | Arguments | Returns | Notes |
| --- | --- | --- | --- |
| `attempt(fn)` | `fn`: zero-argument function | Deep-frozen `{ plan }`, `{ reject: { reason, fixes } }`, `{ hold: { reason, key } }`, or `{ refusal: { message } }` | Runs `fn()` synchronously and catches latched `reject`, `hold` (from `hold(...)` or `limit(...)`), and resolver `refusal` outcomes. Does not catch script faults (throws, limit hits, request decode errors, refused globals, returned promises, or invalid returns). `fn` must return a plan from this invocation, `reject(...)`, or `hold(...)`. |
| `reject(reason, fixes?)` | `reason`: non-empty string after trimming; `fixes`: optional array of strings | Opaque frozen rejection token | Returning the token from a middleware rejects the launch. |
| `hold(reason, { key })` | `reason`: non-empty string after trimming; options object with only `key` (non-empty string after trimming) | Opaque frozen hold token | Unknown keys in the options object throw a `TypeError`. Returning the token holds the launch and re-evaluates on the hold cadence. |
| `note(plan, text)` | `plan`: plan returned by `next`, `note`, `label`, or `limit` in the current middleware invocation; `text`: string (empty string allowed) | New deep-frozen plan with `text` appended to `plan.notes` | Notes attached to plans that are not returned from the chain are discarded. |
| `label(plan, key)` | `plan`: plan returned by `next`, `note`, `label`, or `limit` in the current middleware invocation; `key`: non-empty string with no Unicode control characters and at most 128 UTF-8 bytes | New deep-frozen plan with `key` present in `plan.labels` (sorted unique array) | Idempotent on repeat keys; invalid keys throw a `TypeError`. Labels attached to plans that are not returned from the chain are discarded. |
| `limit(plan, key, max, options?)` | `plan`: plan returned by `next`, `note`, `label`, or `limit` in the current middleware invocation; `key`: valid [label key](#labels); `max`: integer from `0` to `4294967295`; `options`: optional plain object accepting `reason` (non-empty string after trimming, or `undefined`) and `per` (compact duration string from `1s` to `30d` with unit `s`, `m`, `h`, or `d`, or `undefined`) | New deep-frozen plan with `key` present in `plan.labels` and `{ key, max }` (or `{ key, max, per }` with canonical `per`) recorded in `plan.limits` (sorted by `(key, per)`, tightest `max` per `(key, per)`) | Unwinds like `next` on overflow (rejecting when this launch alone exceeds `max`, otherwise holding under key `limit:<key>` or `limit:<key>/<per>`); catchable by `attempt`. Invalid arguments, out-of-range or malformed `per`, or unknown options throw a `TypeError`; dropped candidates leave no label or limit behind. See [Label limits](#label-limits). |
| `log(...values)` | Any values | `undefined` | Formats each argument (strings raw, primitives via `String`, objects via `JSON.stringify` with `String` fallback), joins with single spaces, and records a line on the evaluation trace marked with its enclosing `next` call (`next_call`, `null` at the outermost middleware) and whether that branch was returned (`returned`). Charged against the memory cap; written to `~/.rimz/logs/middleware.log.jsonl` when a launch evaluates the chain. |

## Request object

`req` is a deep-frozen plain object with camelCase keys. Unset fields are omitted rather than `null`. Passing an unknown key, a value of the wrong type, or an unparsable `harness`, `account`, `budget`, or `timeout` string to `next(request)` is a chain error attributed to the calling middleware and cannot be caught by `attempt`.

| Field | Type | Values and ownership |
| --- | --- | --- |
| `profile` | `string` | Seat's own spec: the launch spec on a one-seat launch, `<team>.<role>` on a team role, the layout word on a non-role team layout cell, or the cell token without `:role` on an inline layout cell. Fixed on any seat of a multi-seat or team launch and on a team-role override molt (changing it is a resolver refusal). Changing it on a one-seat layout or solo override molt must still resolve to a single agent cell (and never a team on a run-bearing layout); changing it on `rimz agents fork` cannot change the fork's provider. |
| `harness` | `string` | Registered runtime or variant name (for example `"claude"` or `"opencode-mini"`). An unknown runtime name fails request decoding as a chain error; a runtime that cannot be pinned on a fresh launch (such as `"droid"` or `"deepseek"`) is a resolver refusal. On `rimz agents fork`, `harness` carries the forked session's runtime and the fork's provider is fixed (changing provider directly or via `model` or `profile` is a resolver refusal). |
| `model` | `string` | Model name, model alias, or model tier name (`"intern"`, `"junior"`, `"senior"`, `"principal"`). Leading and trailing whitespace is trimmed on decode, and whitespace-only strings normalize to unset. On `rimz agents fork`, choosing a model owned by another provider is a resolver refusal. |
| `effort` | `string` | Absolute effort value. Leading and trailing whitespace is trimmed on decode, and whitespace-only strings normalize to unset. |
| `account` | `string` | Provider login name (for example `"default"` or `"work"`). Validated per seat against that seat's resolved provider; an invalid login name syntax fails request decoding as a chain error, while an undeclared login is a resolver refusal. A typed `--account` on a mixed-provider layout still refuses before middleware runs. On `rimz agents fork`, `account` carries the forked session's login and is fixed (changing or clearing it is a resolver refusal). |
| `mode` | `string` | Permission mode: `"auto"`, `"auto-approve"`, `"ask"`, `"plan"`, or `"yolo"`. |
| `isolation` | `string` | Isolation posture: `"host"`, `"scoped"`, or `"sandbox"`. Subagent launches remain subject to parent isolation caps. |
| `budget` | `string` | Session or daily dollar cap accepted by `BudgetSpec` (for example `"$5"`, `"5"`, `"$20/day"`, `"20/day"`). Seat-owned (rewritable) on standalone supervised launches (`rimz agents -p`, `rimz agents --stay false`, `rimz subagents`, MCP `agent` with `stay: false`, MCP `subagent`, and loop `-p` or `--stay false` fires). Launch context (changing it is a resolver refusal) on layout launches (typed `rimz agents <spec>`, `rimz teams launch`, MCP `agent` with `stay: true`, MCP `team`, workflow `agent` and `team` steps, loop agent and team tab fires, and `rimz message --create`; shows the cohort `--budget` when set), `--continue` refills (`rimz agents <spec> --continue`, `rimz teams launch --continue`, and `rimz teams resume`), lane resume fresh seats (`rimz agents resume <lane>` with or without `--fresh`), override molts (`rimz agents molt` and MCP `self_molt` with overrides), and `rimz agents fork` (absent on the last four; `--continue` rejects `--budget`). |
| `timeout` | `string` | Compact duration with unit `s`, `m`, `h`, or `d` (for example `"30s"`, `"90m"`, `"2h"`, `"1d"`). Seat-owned (rewritable) on subagent launches (`rimz subagents` and MCP `subagent`, feeding the subagent deadline ladder). Launch context (changing it is a resolver refusal) on non-subagent supervised runs (`rimz agents -p`, `rimz agents --stay false`, MCP `agent` with `stay: false`, and loop `-p` or `--stay false` fires; shows the call deadline when set), layout launches (typed `rimz agents <spec>`, `rimz teams launch`, MCP `agent` with `stay: true`, MCP `team`, workflow `agent` and `team` steps, loop agent and team tab fires, and `rimz message --create`; shows the call deadline when set and is absent on workflow steps and `rimz message --create`), `--continue` refills, lane resume fresh seats, override molts, and `rimz agents fork` (absent on the last four). |
| `maxTurns` | `number` | Non-negative 32-bit integer turn cap. |
| `fast` | `boolean` | Fast mode toggle. |

## Plan object

`next(request)` returns a deep-frozen plan describing what RimZ would launch for that seat.

| Field | Type | Meaning |
| --- | --- | --- |
| `request` | `object` | The normalized request object that produced this plan. |
| `kind` | `string` | Resolved provider kind (for example `"claude"`, `"codex"`, `"opencode"`). |
| `harness` | `string` | Effective launch harness or variant name (for example `"opencode-mini"` or `"claude"`). |
| `model` | `string \| null` | Resolved model string, or `null` when the launch carries no explicit model. |
| `tier` | `string \| null` | Effective model tier (`"intern"`, `"junior"`, `"senior"`, or `"principal"`), reflecting the moved-to tier when a tier walk fell back, or `null` when not tier-routed. |
| `account` | `string` | Effective provider login name (for example `"default"` or `"work"`). |
| `mode` | `string \| null` | Effective permission mode (`"auto"`, `"auto-approve"`, `"ask"`, `"plan"`, or `"yolo"`), or `null` when unspecified on a layout seat. |
| `isolation` | `string` | Effective isolation (`"host"`, `"scoped"`, or `"sandbox"`). |
| `budget` | `string \| null` | Effective budget display string (for example `"$5.00"` or `"$20.00/day"`), or `null` when unset. |
| `ready` | `string` | Cached readiness for the resolved provider, account, and model: `"yes"`, `"no"`, or `"unknown"`. |
| `reason` | `string` (optional) | Absent when `ready` is `"yes"`. Present when `ready` is `"no"` or `"unknown"`, with the values below. |
| `passes` | `array` | Ordered list of `{ model, reason, error? }` entries passed over during tier resolution (excluding the chosen entry). `reason` is `"logged_out"`, `"exhausted"`, `"daily_cap"`, or `"unbuildable"`; `error` is present only when `reason` is `"unbuildable"`. Empty when no tier entry was passed over. |
| `readAt` | `string \| null` | RFC 3339 timestamp of the cached account probe reading, or `null` when no reading timestamp exists. |
| `notes` | `string[]` | Notes attached to this plan with `note(plan, text)` in order. |
| `labels` | `string[]` | Sorted unique labels attached to this plan with `label(plan, key)` or `limit(plan, key, max, options?)`, `[]` when empty. |
| `limits` | `array` | Sorted array of `{ key: string, max: number, per?: string }` entries attached to this plan with `limit(plan, key, max, options?)`, `[]` when empty (`per` is omitted on concurrent limits and canonicalized on windowed limits). Each `(key, per)` pair appears once with its tightest `max` (ties keep the first declarer), ordered by `key` then concurrent before ascending window duration. |

Values of `plan.reason` when `plan.ready` is `"no"`:

| `reason` | Meaning |
| --- | --- |
| `"logged_out"` | Cached probe shows the account is logged out (including a recent logout retained across a failed recheck within 10 minutes). |
| `"exhausted"` | Applicable usage window is spent with no usable credit or banked reset remaining, or the model was refused on that account. |
| `"daily_cap"` | Applicable account daily dollar cap is reached. |

Values of `plan.reason` when `plan.ready` is `"unknown"`:

| `reason` | Meaning |
| --- | --- |
| `"no_record"` | Cache parsed, but holds no entry for this provider and login. |
| `"ambiguous_login"` | Cache holds entries without a matching login key to disambiguate this login. |
| `"stale_probe"` | Cached probe reading is older than the freshness bound. |
| `"failed_probe"` | Latest probe attempt failed without a recent logout standing. |
| `"cache_missing"` | Provider accounts cache file does not exist. |
| `"cache_unreadable"` | Provider accounts cache file could not be read. |
| `"cache_corrupt"` | Provider accounts cache file could not be parsed. |

## Context object

`ctx` is a deep-frozen plain object populated per seat evaluation from that attempt's facts. Lazy fact properties (`accounts`, `agents`, `machine`), `reading(key, options?)`, and `count(key, options?)` are installed as non-enumerable, non-configurable own properties on `ctx`, so `JSON.stringify(ctx)`, `Object.keys(ctx)`, `{ ...ctx }`, and `log(ctx)` do not fire them. Each lazy property is read on first touch, deep-frozen, and cached for the rest of the evaluation so every later touch returns the exact same reference; `ctx.reading` caches each canonical `(key, provider, account)` tuple and `ctx.count` and `limit` share a per-`(key, per)` count cache for the evaluation. Readings, label censuses, and launch-start snapshots share a per-attempt memo across every seat and every `next` call of one launch attempt (refreshed on hold retries and stale limit retries), never start subprocesses, never acquire locks, and write nothing.

| Field | Type | Meaning |
| --- | --- | --- |
| `origin` | `string` | Launch origin: `"workflow"`, `"loop"`, `"agent"`, or `"typed"`. When more than one applies, precedence is `workflow` > `loop` > `agent` > `typed`. |
| `loop` | `{ task: string } \| null` | Loop task metadata when the launch comes from a loop fire or loop-started workflow, otherwise `null`. |
| `workflow` | `{ run: string, step: string \| null } \| null` | Workflow run metadata when launched by a workflow step (`step` is `"<step>.<attempt>"`) or under `RIMZ_WORKFLOW_RUN` (`step` is trimmed `RIMZ_WORKFLOW_STEP` or `null`), otherwise `null`. A loop-started workflow sets both `loop` and `workflow`. |
| `caller` | `{ profile: string \| null, kind: string, account: string, mode: string \| null, isolation: string \| null } \| null` | Calling agent metadata when started by an agent, otherwise `null`. |
| `launch` | `{ cwd: string, checkout: string, worktree: string \| null, team: string \| null, seats: array }` | Launch-wide context. `cwd` and `checkout` are directory paths; `worktree` and `team` are names or `null` (for a bare `-w` that generates a worktree name at settlement, `worktree` is `null` and `cwd` and `checkout` point to the current checkout); `seats` holds `{ request, plan }` for every seat in the launch in order, with each seat's base `request` and `plan` initially `null` until that seat completes evaluation in the attempt. |
| `seat` | `{ index: number, role: string \| null, prompt: string \| null, source: { address: string, kind: string, account: string, profile: string \| null, labels: string[] } \| null }` | Current seat identity: 0-based seat index, role name or `null`, seat prompt or `null` (on layout launches, `prompt` is populated only on the prompt leader seat when non-empty; on override molts, `prompt` carries the handoff note), and `source`, which holds the replaced agent on override molts and the forked agent on forks (`address` is its canonical handle, `kind` its provider kind, `account` its login name or `"default"`, `profile` its public profile name or `null`, and `labels` is its sorted array of recorded labels, `[]` when empty) and is `null` on all other launches. |
| `now` | `string` | RFC 3339 timestamp for the attempt's facts instant. |
| `accounts` | `array` | Lazy view of every valid declared account in the room (`default` first, then named accounts alphabetically per kind; excludes undeclared selected accounts and kinds with declaration errors). Reads shared caches and local account home and hook setup health on disk: never probes providers, queries a live mux, locks, or writes. Each object carries 15 fields matching `rimz accounts list --json`: `kind` (`string`), `account` (`"<kind>@<name>"`), `status` (`"ready"`, `"login_unknown"`, `"home_missing"`, `"hooks_missing"`, `"hooks_untrusted"`, `"hooks_disabled"`, or `"logged_out"`), `login` (`"logged_in"`, `"logged_out"`, `"unavailable"`, or `null` when no cached probe record exists), `plan` (`string \| null`), `plan_label` (`string \| null`), `plan_key` (`string \| null`), `capacity` (`{ units, unit, source, until? } \| null`), `window_readings` (`{ "5h": ... \| null, "7d": ... \| null }` projected at `ctx.now`), `windows` (array of cached windows with `state` and optional `remaining_percentage`, `observed_at`, `resets_at`, `used_percentage`, `duration_mins`, `scope`, `amount`, `source`, `lifted`, `fixed_period`), `spend_step` (`"subscription"`, `"paid_credit"`, `"reset_credit"`, `"spent"`, or `null` when no cached probe record exists), `extra_credits` (`"disabled" \| { known: ... } \| null`), `reset_credits` (`object \| null`), `day_budget` (`{ cap_usd, spend_usd, parked } \| null`), and `month_budget` (`{ cap_usd, spend_usd, parked } \| null`). Cross-room agent counts and probe metadata are omitted. |
| `agents` | `array \| null` | Lazy passive view of the room's live top-level agents across every lane from the published sidebar snapshot (same row selection as `rimz agents list --all --json`, without live mux probes, git calls, or writes; `[]` when no live pane-bound agents are published, or `null` when the published snapshot cannot be read). Each object matches a `rimz agents list --json` row for the room, carrying the 19 flat selector fields (`name`, `handle`, `profile`, `kind`, `account`, `model`, `effort`, `lane`, `team`, `role`, `parent`, `launcher`, `status`, `error`, `live`, `age`, `ctx`, `tokens`, `cost`) beside the non-content detail fields (`id`, `name_explicit`, `mode`, `phase`, `unread`, `attention_score`, `model_detail`, `context`, `stats`, `timeline`, `placement`, `budget`, plus optional `login`, `checkout`, `add_dirs`, `untrusted_checkout`, `idle_stop`, `hibernation`, `middleware`, `labels` when present, with `placement.pr` read from cached snapshot data only). Content-bearing fields (`description`, `background_shells`, `ask`, `pending_waits`, `turn_error`, `launch_warnings`), caller-relative `me`, and `sub_agents` are omitted. |
| `machine` | `{ pressure: { cpu, io, memory }, memory_available_bytes: number \| null, disk_free_bytes: number \| null }` | Lazy host snapshot. Each `pressure` entry is `{ avg10: number, avg60: number }` (Linux PSI `some` percentages) or `null` when unavailable or non-finite; `memory_available_bytes` is available host memory or `null` when unavailable; `disk_free_bytes` is free space at `ctx.launch.checkout` or `null` when the checkout does not exist yet or cannot be read (never falls back to the room root). |
| `reading(key, options?)` | `(string, { provider?: string, account?: string }?) => string \| null` | Frozen function returning the cached value `rimz loop explain --json` reports for `--when` key `key` (`team.stage`, `ci`, `pr`, `pr.queue`, `pr.mergeable`, `pr.review` with optional `[branch]`, plus `window.5h.left` and `window.7d.left`), or `null` when unread. Accepts the same optional whitespace before `[branch]` as `--when` (for example `"ci [main]"`) and canonicalizes it (`"ci[main]"`). Reads caches only: never runs freshness probes or subprocesses, returns `null` for bare `ci` wherever the commit fence applies (an open PR with a known head commit), and returns `null` for `team.stage[branch]` unless the in-process worktree rows cache already holds a fresh entry for that branch. Non-`window.*` keys ignore `options.provider` and `options.account` (canonicalized to `null` for caching, per-attempt memoization, and the evaluation's fact trace). Window keys canonicalize `options.provider` (provider kind or alias) and optional `options.account` using the launch's machine config and `ctx.now`, returning `null` when `provider` is omitted. Unknown keys, unknown `window.*` providers, or invalid `window.*` account names fail as chain errors; wrong argument types or unknown option keys throw a `TypeError`. |
| `count(key, options?)` | `(string, { per?: string }?) => number` | Frozen function returning a non-negative integer count for label `key` plus earlier seats already accepted in the same launch attempt (across both sibling seats and multi-tab lane refills). `key` follows the [label key rule](#labels) (non-empty string, no Unicode control characters, at most 128 UTF-8 bytes); `options`, when passed, must be a plain object accepting only `per` (compact duration string from `1s` to `30d` with unit `s`, `m`, `h`, or `d`, canonicalized so `"60m"` and `"1h"` match, or `undefined`). Non-string or invalid keys, non-plain `options`, unknown options, or invalid `per` values throw a `TypeError` without reading disk or recording a fact. Without `per`, `ctx.count(key)` counts live agents and live uncommitted launch reservations carrying `key` across launches RimZ made in rooms it can read (excluding the replaced source row on an override molt, counting the forked source row on a fork), reading the external census lazily at most once per attempt. With `per`, `ctx.count(key, { per })` counts distinct starts carrying `key` whose recorded start timestamp falls within the trailing `per` window ending at `ctx.now` (`started_ms + window > now_ms`), plus live uncommitted launch reservations carrying `key`, reading `~/.rimz/launch-starts/starts.jsonl` and live reservations lazily at most once per attempt (past starts remain counted on override molts). Both paths run lock-free and write-free without starting processes (`ctx.count` is an off-lock read and does not serialize concurrent launches; use [`limit`](#label-limits) for under-lock enforcement). |

## Composition

- Middleware entries wrap outermost first: `middleware.launch[0]` runs first, its `next` calls `middleware.launch[1]`, and the last entry's `next` calls RimZ's seat resolver.
- A middleware may call `next` zero times (returning `reject(...)` or `hold(...)` directly), once, or multiple times (for example inside `attempt` to try a fallback request), up to the resolver call cap.
- Rejections, holds (including from `limit`), and resolver refusals from an inner call or a same-layer `limit` latch on the host side. Catching an error with a plain JavaScript `try`/`catch` does not clear a latched outcome; only `attempt(fn)` consumes it and returns its tagged result object.
- Script faults (uncaught throws, limit hits, refused globals, request decode failures, returned promises or thenables, invalid return values, re-entrant or out-of-invocation `next` calls) terminate evaluation as a chain error and cannot be caught by `try`/`catch` or `attempt`.
- Every middleware must return a plan produced by its own invocation's `next` calls (directly, via `attempt`, via `note`, via `label`, or via `limit`), `reject(...)`, or `hold(...)`. Returning a plain object, a cloned plan, or a plan from another invocation is a chain error.
- Resolver warnings, subagent isolation or permission clamps, `note(...)` entries, `label(...)` entries, and `limit(...)` entries take effect only for the accepted plan; dropped candidates emit nothing.

Because `limit` unwinds into a latched hold keyed `limit:<key>` or `limit:<key>/<per>`, an outer balancer can catch an inner limiter's hold through `attempt` and try a fallback account without dropping the limiter's check (both `balance` and `cap-accounts` run in `middleware.launch = ["balance", "cap-accounts"]`):

```js
// ~/.rimz/middleware/cap-accounts.js
export default function (req, ctx, next) {
  const plan = next(req)
  return limit(plan, `acct:${plan.account}`, 2)
}

// ~/.rimz/middleware/balance.js
export default function (req, ctx, next) {
  const first = attempt(() => next(req))
  if (first.plan) return first.plan
  if (first.hold && first.hold.key === 'limit:acct:default') {
    const fallback = attempt(() => next({ ...req, account: 'work' }))
    if (fallback.plan) return note(fallback.plan, 'overflowed to work account')
  }
  if (first.hold) return hold(first.hold.reason, { key: first.hold.key })
  if (first.reject) return reject(first.reject.reason, first.reject.fixes)
  return next(req)
}
```

## Purity

Middleware evaluation is synchronous and deterministic against its inputs:

- `Date()`, `new Date()`, and `Date.now()` are refused. Use `ctx.now` for the attempt's timestamp.
- Local time-zone operations on `Date` are refused: multi-argument `new Date(year, month, ...)`, unzoned strings in `new Date(s)` or `Date.parse(s)`, local getters and setters (`getHours`, `setDate`, `getYear`, `setYear`, and peers), `getTimezoneOffset`, `toString`, `toDateString`, `toTimeString`, `toLocaleString`, `toLocaleDateString`, `toLocaleTimeString`, and string/default `Symbol.toPrimitive`. UTC and explicitly zoned operations work: `new Date(ms)`, `new Date(otherDate)`, `new Date(s)` and `Date.parse(s)` on zoned ISO 8601 / RFC 3339 strings (date-only forms or `T` timestamps with `Z` or `±HH:MM` and optional 1 to 9 fractional-second digits, truncated to milliseconds) or RFC 2822 `GMT` strings, `Date.UTC(...)`, `getUTC*`/`setUTC*`, `getTime`, `valueOf`, `toISOString`, and `toUTCString`.
- `Math.random()` is refused.
- Timers (`setTimeout`, `setInterval`, and peers) are absent.
- `WeakMap` and `WeakSet` are absent.
- Returning a `Promise` or any thenable (`typeof value.then === "function"`) from a middleware or an `attempt` callback is a chain error, as is top-level `await`.

## Limits

| Limit | Value | Scope and behaviour |
| --- | --- | --- |
| Memory | 32 MiB | Applies to QuickJS allocations (including materialized lazy `ctx` facts) plus tracked host accounting (loaded and evaluated module source bytes, stored plan handles, note, label, and limit bytes, cached count entries, `next` call trace entries, `log` entries with their formatted text, and recorded fact trace keys) during each file load and each seat evaluation; other host allocations are not counted. Exceeding it fails with a chain error. |
| Wall time | 5 s | Applies per file during loading and per seat during evaluation, including host time spent inside `next` and lazy `ctx` fact reads. Exceeding it fails with a chain error. |
| Resolver calls | 16 | Maximum innermost seat-resolver invocations per seat across the entire chain (a multi-middleware passthrough spends 1 call). Exceeding it fails with a chain error. |
| Hold re-evaluation | Every 500 ms within `[throttle] wait-timeout` | Default `wait-timeout` is `4m`, maximum `9m`, measured from the first attempt. Each retry reloads the chain and reads fresh attempt facts. |

## Results

- **Accepted with edits**: RimZ emits one warning per seat whose accepted request differs from its base request: `rimz: middleware changed <seat>: <field> <before> -> <after>, ...` (using `unset` where a field is absent). When a profile or routing edit changes the effective `mode` or `isolation`, the notice names those effective changes as well (or appends the accepted effective `mode` and `isolation` when the base request was never resolved). Launch history records the typed launch ask rather than middleware edits.
- **Reject**: the launch fails immediately without creating a worktree, pane, or store record, formatted as `middleware <file> rejected <seat>: <reason>` followed by each fix on its own line. CLI launches (`rimz agents`, `rimz agents -p`, `rimz agents resume` when launching fresh seats, `rimz agents molt` with overrides, `rimz agents fork`, `rimz teams`, `rimz subagents`, `rimz message --create`) exit `122`, loop fires record strike-neutral `launch refused`, and a workflow step fails with cause `invalid` (counted as a launch, catchable in script, and marking an uncaught run ending as `launch_refused` so a loop-started workflow stays strike-neutral).
- **Hold**: formatted as `middleware <file> held <seat>: <reason>` (from `hold(...)`, per-seat `limit(...)`, whole-launch off-lock capacity, or a post-retry stale [label limit](#label-limits)). Typed and automated launches wait in the start-gate attempt loop, printing `rimz: waiting to start: <reason>` whenever the hold reason changes, and fail on timeout with `start held for <duration>: <last hold>` (CLI exit `122`, loop fire strike-neutral `launch refused`). Typed launches wait on middleware holds without taking a machine start-throttle turn. On a workflow step, the hold persists on the run record with its `key` and reason (charging no attempt, launch budget, or journal entry) and retries on later advances under the step's `give_up` deadline (`--skip-capacity` does not bypass middleware holds or label limits); the same `key` with a new reason updates the stored reason in place without resetting `since`, while a different `key` starts a new hold, and neither counts as advance progress.
- **Refusal**: when no middleware changed any field between the base request and the refused request, the resolver's error surfaces directly (CLI rendering rewrites harness refusals into `--harness`/`--model`/`--tier` wording, exits with the command's normal refusal code, and strikes a loop fire). When one or more middleware files changed fields of the refused request, the error is wrapped as `after middleware <file> changed <fields>; ...: <cause>`, preserving the resolver's request-field wording and cause, exiting `122` on CLI launches, keeping loop fires strike-neutral (`launch refused`), and marking uncaught workflow run endings `launch_refused`.
- **Chain error**: formatted as `middleware <file>:<line>: <message>` when the fault frame is in the entry file, `middleware <entry> (<imported>:<line>): <message>` when the fault frame is in an imported helper, or `middleware <file>: <message>` when no stack frame applies. A missing middleware file fails naming its path. Chain errors exit `122` on CLI launches, record strike-neutral `launch refused` on loop fires, and mark uncaught workflow run endings `launch_refused`.

## Launch stamp

When a chain accepts a seat after changing at least one request field or attaching a `note(...)`, RimZ stamps a `middleware` record onto the agent's durable launch parameters and exposes it on `rimz agents list --json`, `rimz agents show --json`, and `ctx.agents`:

- **Shape**: `{ changes?: [{ field, before, after }], notes?: [string] }`. `changes` lists only request fields that differ between the base request and the accepted request, using camelCase request wire names (`profile`, `harness`, `model`, `effort`, `account`, `mode`, `isolation`, `budget`, `timeout`, `maxTurns`, `fast`), with `before` and `after` in their request wire types and `null` where absent. Effective `mode` and `isolation` deltas caused by switching profiles or models stay on the launch notice rather than the stamp. Empty `changes` or `notes` arrays are omitted, and an unmodified seat with no notes carries no `middleware` field.
- **Lifetime**: the stamp travels with the launch record across every replay (`resume`, `restart`, plain `molt`, child follow-up, unload wake, startup relaunch, supervised retry, room rebirth, and lane restore, except a lane restore that falls back to provider discovery, which carries labels but not the stamp), overrides and bare degrades included; it records what middleware changed at the seat's last evaluation while the row's own fields stay the truth for current choices. Any launch that evaluates the chain again (fresh launch, `--continue` or lane refill, override molt, or fork) carries only that evaluation's stamp or none and never inherits the prior seat's stamp.
- **Assist and stats**: once a seat whose request fields changed reaches placement, RimZ appends one `middleware_change` assist record (counted under `Middleware change:` and `middleware_changes` in [`rimz stats --assists`](./cli/stats.md#the-assist-timeline)) naming the agent, profile, changed fields, and any notes. Seats with only a `note(...)`, `label(...)`, or `limit(...)`, replayed stamps, supervised retries, and failed placements write no assist record, except for a same-pane exec, which writes the assist just before the exec so a failed exec still counts (matching the tier-fallback boundary).

## Labels

When a chain accepts a seat with one or more `label(plan, key)` or `limit(plan, key, max, options?)` calls, RimZ stores the sorted unique label set on the agent's durable launch parameters and agent state, separate from the `middleware` stamp:

- **Keys**: each key must be a non-empty string containing no Unicode control characters and at most 128 UTF-8 bytes. Invalid keys throw a `TypeError` inside the middleware.
- **No stamp or assist**: attaching labels or limits alone produces no `middleware` stamp and writes no `middleware_change` assist record.
- **Visibility**: non-empty labels appear as a sorted string array under `labels` on `rimz agents list --json`, `rimz agents show --json`, `rimz agents explain --json` (for fresh targets and `@handle` replays), and `ctx.agents` (omitted when empty), and as a sorted, JSON-quoted, comma-separated `labels` row in `rimz agents show` (under `Identity`) and `rimz agents explain` (under `Plan`). Within a middleware evaluation, `plan.labels` (and `ctx.launch.seats[i].plan.labels` for earlier seats) and `ctx.seat.source.labels` (on override molts and forks) are always sorted arrays (`[]` when empty).
- **Lifetime**: labels travel with the launch record across every replay (`resume`, `restart`, plain `molt`, child follow-up, unload wake, startup relaunch, supervised retry, room rebirth, and lane restore), overrides and bare degrades included. Any launch that evaluates the chain again (fresh launch, `--continue` or lane refill, override molt, or fork) carries only that evaluation's labels and never inherits source labels (on an override molt, the replacement carries only that evaluation's labels from its reservation on, while the source row keeps its own).
- **Launch reservations and start records**: whenever middleware attaches one or more labels (directly or via `limit`) to an accepted seat, RimZ mints that seat's launch id before commit and writes a per-seat reservation file under `~/.rimz/launch-reservations/` (`$RIMZ_HOME/launch-reservations/` when `RIMZ_HOME` is set) under the machine start lock (`~/.rimz/loops/throttle.lock`). The reservation stays visible to `ctx.count(key, options?)` and `limit(plan, key, max, options?)` in other launches (deduplicated by launch id against committed rows and start records so no seat is double-counted) until the launch commits its store record, appends a durable start record to `~/.rimz/launch-starts/starts.jsonl` (retained for 30 days), and unlinks the reservation file (on an override molt, until pane replacement binds or fails, keeping a label the replacement adds visible across the swap window and recording a start only on bind success), or drops the reservation without a start record on abort; reservations whose owning process has exited are ignored by reads and reaped on the next under-lock reservation pass, and foreign PID namespaces are refused rather than miscounting liveness. Unlabeled launches and replays write no reservation or start record and take no lock for one (automated and workflow-step starts still take `throttle.lock` for their throttle ticket).

## Label limits

`limit(plan, key, max, options?)` bounds either how many live agents (plus uncommitted launch reservations) may carry label `key` at once across launches RimZ made in rooms it can read (concurrent limit, when `per` is omitted) or how many starts carrying label `key` (committed starts within the trailing window plus live uncommitted reservations) may occur inside a rolling time window (windowed limit, when `per` is set):

- **Arguments**: `plan` must come from `next`, `note`, `label`, or `limit` in the current middleware invocation; `key` follows the [label key rule](#labels); `max` must be an integer from `0` through `4294967295` (`-0` normalizes to `0`); `options`, when passed, must be a plain object accepting `reason` (a non-empty string after trimming, or `undefined`) and `per` (a compact duration string from `1s` to `30d` using units `s`, `m`, `h`, or `d`, canonicalized so `"60m"` becomes `"1h"` and `"24h"` becomes `"1d"`, or `undefined`). Non-string or invalid keys, out-of-range or non-integer `max`, non-plain `options`, unknown option keys, blank `reason`, non-string/zero/sub-second/over-`30d`/malformed `per` (the error names the `1s` to `30d` range), or non-plan values throw a `TypeError`; calling `limit` outside a middleware or on a plan from another invocation throws an `Error` (chain error).
- **Auto-label, coexistence, plan state, and facts**: on pass, `limit` returns a new deep-frozen plan with `key` present in `plan.labels` (idempotent) and `{ key, max }` (or `{ key, max, per }` with canonical `per`) recorded in `plan.limits`. Limit identity is `(key, per)`: a concurrent limit and any number of distinct windowed limits on the same `key` coexist independently (for example `limit(p, "claude", 2)`, `limit(p, "claude", 5, { per: "1h" })`, and `limit(p, "claude", 10, { per: "1d" })`), sorted by `key` then concurrent before ascending window duration, keeping the tightest `max` per `(key, per)` (ties keep the first declarer). `plan.limits` is visible to outer middleware layers, in `ctx.launch.seats[i].plan.limits` for earlier accepted seats, in `rimz agents explain` (`Middleware` trace plan lines and JSON `middleware`), and in `middleware.log.jsonl` (not on durable agent records or `rimz agents list`/`show`). Every `limit` call reads the count fact for `(key, per)` and records `{"kind":"count","key":"<key>"}` (or `{"kind":"count","key":"<key>","per":"<per>"}`) once per canonical `(key, per)` in `trace.facts` in first-touch order across mixed `ctx.count` and `limit` calls (including when `limit` rejects or holds).
- **Per-seat evaluation (off-lock)**: `limit` splits the count for `(key, per)` into `external` (the live census or `--context counts` override for concurrent limits; the trailing-window start count at `ctx.now` plus live reservations, or `--context starts` override, for windowed limits) and `earlier_seats` (earlier seats already accepted in this launch attempt, spanning sibling seats and multi-tab lane refills):
  - When `earlier_seats + 1 > max` (always true when `max` is `0`), `limit` latches a reject and unwinds. Default reason: ``limit `<key>` allows at most <max>, but this launch needs at least <needed> seat`` (or ``limit `<key>` (per <per>) allows at most <max>, but this launch needs at least <needed> seat`` for windowed limits; `seats` when `needed != 1`); fix: ``raise the `<key>` limit in <file> to at least <needed>, or launch fewer seats under `<key>` `` (with `(per <per>)` after the first `` `<key>` `` for windowed limits, and ending after `<needed>` when `max` is `0`).
  - Otherwise, when `external + earlier_seats + 1 > max`, `limit` latches a hold under key `limit:<key>` (concurrent) or `limit:<key>/<per>` (windowed, using canonical `per`) and unwinds. Default reason: ``limit `<key>` reached (<count>/<max> running)`` (concurrent) or ``limit `<key>` reached (<count>/<max> started in <per>)`` (windowed), where `<count>` is `external + earlier_seats`.
  - When `options.reason` is set, it replaces the default reason of the hold or the reject. Both outcomes are catchable by `attempt(fn)` as `{ reject: { reason, fixes } }` or `{ hold: { reason, key } }`, whether raised by an inner middleware through `next` or by a same-layer `limit` call.
- **Whole-launch oversized reject and off-lock capacity check**: after all seats of an attempt pass evaluation (across every seat of a layout or team and every tab of a multi-tab lane `--fresh` resume) and before any workflow headroom hold, wait deadline, or admission, RimZ checks the launch's total seats carrying each limited key against the tightest `max` declared for each `(key, per)`. This catches asymmetric launches (such as seat 0 calling `limit(plan, "x", 2, { per: "1h" })` while seats 1 and 2 call `label(plan, "x")`). When the launch's own seats exceed `max`, the launch rejects immediately with exit `122` (workflow steps fail with cause `invalid` and `launch_refused`), even under a workflow headroom hold, a machine hold, or `--skip-capacity`, attributed to the tightest declarer's file and seat (ties keeping the first declarer). Default reason: ``limit `<key>` allows at most <max>, but this launch needs <needed> seat`` (or with `(per <per>)` for windowed limits; `seats` when `needed != 1`), replaced by `options.reason` when set; fix: ``raise the `<key>` limit in <file> to at least <needed>, or launch fewer seats under `<key>` `` (with `(per <per>)` after the first `` `<key>` `` for windowed limits, ending after `<needed>` when `max` is `0`). After that check (and any workflow headroom hold) and before the wait deadline or admission, RimZ compares each tightest `(key, per)` limit's off-lock external count (concurrent census honouring override-molt exclusion, or windowed start count at the attempt clock) plus this launch's total seats carrying `key` against `max`. When `external + needed > max`, the launch holds immediately under key `limit:<key>` or `limit:<key>/<per>` with no lock acquisition and no stale retries (workflow steps persist the hold on the run record, while typed and automated starts wait on the 500 ms hold loop), formatted as `middleware <file> held <seat>: <reason>` with default raw reason ``limit `<key>` reached (<count>/<max> running, this launch needs <needed>)`` or ``limit `<key>` reached (<count>/<max> started in <per>, this launch needs <needed>)`` when `needed > 1` (omitting `, this launch needs <needed>` for a single seat), replaced by `options.reason` when set. A multi-seat launch held at an early seat discovers that a later seat exceeds its limit only once the earlier hold clears.
- **Under-lock verification and stale re-evaluation**: before writing any launch reservation or throttle ticket under `~/.rimz/loops/throttle.lock`, RimZ reads fresh state for each limited `(key, per)` (a fresh label census honouring override-molt source exclusion when any concurrent limit applies, and live reservations plus `~/.rimz/launch-starts/starts.jsonl` at the current wall clock when any windowed limit applies) and checks `count + launch_total[key] > max`. When a concurrent launch changed the count between evaluation and the lock so `count + launch_total[key] > max`, RimZ writes no reservation or ticket for that attempt and re-evaluates the attempt immediately on fresh state (no sleep, honouring the wait deadline on non-workflow starts), up to `3` immediate re-evaluations in a row (any 500 ms hold sleep resets the counter). After `3` immediate re-evaluations (or when a non-workflow start reaches its wait deadline), the start falls back to a middleware hold keyed `limit:<key>` or `limit:<key>/<per>` formatted as `middleware <file> held <seat>: <reason>` with default raw reason ``limit `<key>` reached (<count>/<max> running)`` or ``limit `<key>` reached (<count>/<max> started in <per>)`` (plus `, this launch needs <needed>` when this launch needs more than one seat under `key`, replaced by `options.reason` when set): workflow steps persist the hold on the run record, while typed and automated starts wait on the 500 ms hold loop (clearing automatically once enough time passes for a windowed start to age out) and time out with exit `122`.
- **What counts as a start**: a windowed limit counts a seat from the moment its launch record commits, so a launch that fails afterwards (at placement, for example) still uses a slot; an override molt counts only once its swap succeeds, and a start record write failure after a bound swap warns without failing the molt (so windowed limits may undercount that slot).
- **Which starts a limit bounds**: limits bound every start that evaluates middleware and opens a new seat: fresh launches (typed, supervised `-p`, subagent, MCP `agent`, `team`, and `subagent`, loop fire, workflow `agent` and `team` steps, and `rimz message --create`), missing-role re-adds onto a live cohort (checked against the live members), fresh refill seats in `--continue` cohort resumes and lane resumes (`rimz agents resume <lane>` with or without `--fresh`), override molts (`rimz agents molt` and MCP `self_molt` with `--harness`, `--model`, or `--effort`, excluding the replaced source agent from concurrent census only so a same-key concurrent replacement under `max = 1` succeeds while past starts stay counted in windowed limits), and conversation forks (`rimz agents fork`, counting the forked source agent). Automated and workflow-step launches run the under-lock limit check and reservation write inside their existing `throttle.lock` admission pass; typed and off-kernel launches take `throttle.lock` briefly only when at least one seat carries a label (directly or via `limit`; unlabeled typed and off-kernel starts take no lock).
- **Which starts a limit never holds**: reopened and non-evaluating launches (recorded seats in `--continue` and lane resume, `rimz agents resume @<ref>`, `rimz agents restart`, plain `rimz agents molt` and plain MCP `self_molt`, room rebirth including its fresh team refill seats, supervised session resumes and retries, child follow-ups, unload wakes, startup relaunches, and loop deliver fires) never run middleware and are never held by a limit, while still counting toward their recorded labels once live. A reconcile-only re-issue onto a live cohort runs per-seat middleware so `limit` labels the plan and records the limit without holding or rejecting (while `ctx.count` still counts the live cohort members), skips the whole-launch check, lock, and reservations when the cohort stays live, and fails closed (`a cohort member ended while this launch was starting; run the launch again`) if a member ends before settlement on a labeled launch.
- **`--skip-capacity`**: on workflow runs, `--skip-capacity` bypasses machine throttle caps, queue, stagger, pressure, memory, disk, and profile headroom checks, never label limits, launch reservations, or the private-PID-namespace refusal when a seat carries a label.

## Evaluation log

Launches append machine-wide JSONL records to `~/.rimz/logs/middleware.log.jsonl` (`$RIMZ_HOME/logs/middleware.log.jsonl` when `RIMZ_HOME` is set), rotating at 4 MiB with one kept generation (`middleware.log.1.jsonl`). Writes are best-effort diagnostic evidence and never block a launch.

- **When a record is written**: one record per seat evaluation that rejects (including whole-launch oversized limit rejects, logged on the declaring seat as `reject`), holds (including per-seat limit holds, whole-launch off-lock capacity holds, and post-retry stale limit holds under `limit:<key>` or `limit:<key>/<per>`), faults, is refused after a middleware request change, or emits at least one `log(...)` line. For accepted evaluations that emitted `log(...)` lines, the record writes after admission for every non-over-limit answer (admitted, no-admission fast return, machine hold, admission error, and deadline return); an over-limit admission answer that triggers an immediate stale re-evaluation is not logged as accepted and does not set the accepted deduplication state. A quiet accepted evaluation (including one with only `label(...)` or `limit(...)`) and a resolver refusal with no middleware request changes and no `log(...)` lines write nothing. A chain load failure writes one record with `seat: null`, `load_error`, and no `trace`.
- **Hold deduplication**: during a wait inside the start-gate retry loop, repeating the same hold (`seat`, `key`, and `reason`) writes nothing for any seat of the retried attempt until the hold changes or clears, and consecutive accepted attempts (while waiting on a machine hold) record only the first accepted evaluation until an intervening middleware hold resets it. On a workflow step, repeating the hold already stored on the run record writes nothing on subsequent advances until the hold changes or clears.
- **Record fields**: each line carries `at` (RFC 3339 timestamp), `workspace_id`, `project_root`, `origin`, `seat` (seat label or `null`), and either `trace` (for a seat evaluation, where `trace.result` is the tagged outcome: `"plan"`, `"reject"`, `"hold"`, `"refusal"`, or `"fault"`) or `load_error` (for a chain load failure, carrying `file`, `message`, and optional `stem` and `location`), plus `truncated: true` when size-capped.
- **Trace contents and bounds**: `trace` holds `chain` (ordered `{ stem, file }`), `next_calls` (each with `id`, enclosing `parent`, `stem`, `file`, `request`, `outcome`, and `returned`), `result` (the final tagged outcome), `logs` (each with `stem`, `file`, `message`, `next_call`, and `returned`), and `facts` (each lazily read property, canonicalized reading key, or count key). `returned` is `true` for the `next` calls and `log` lines along the branch whose plan the chain accepted, and `false` on dropped `attempt` branches and non-plan outcomes. RimZ adds no `ctx`, prompts, or handles to a trace; a script's own `log(...)`, `note(...)`, `label(...)`, and `limit(...)` values are recorded as written (with `plan.labels` and `plan.limits` each capped at 32 entries per plan in `middleware.log.jsonl`). Each JSONL record is capped at 64 KiB, truncating long text (including request and plan strings) and trimming `next_calls`, `logs`, `facts`, and plan `notes`, `labels`, `limits`, and `passes` while keeping `trace.result`, setting `truncated: true`. A quiet accepted evaluation with only `label(...)` or `limit(...)` writes nothing to `middleware.log.jsonl`.

## Testing with explain

[`rimz agents explain`](./cli/agents.md#explain-a-launch) runs `[middleware] launch` on fresh targets through the launch seat-resolver kernel once, without waiting on holds or writing store state, assists, or `middleware.log.jsonl`. An `@handle` target explains a replay, skips the chain, and refuses `--context`. `explain` evaluates only the single-seat off-lock pass: it runs per-seat `limit(...)` against live or overridden counts and reports `plan.limits` in the trace, without running the whole-launch multi-seat total check, acquiring `throttle.lock`, running the under-lock limit recheck (fresh label census for concurrent limits, live reservations plus `~/.rimz/launch-starts/starts.jsonl` for windowed limits), or performing stale retries (those run on real launches only).

- **Output**: with an empty chain, output omits middleware trace sections and JSON keys. With a chain configured, an accepted plan adds a `Middleware` section (chain order, `next` calls with requests, outcomes including non-empty `notes`, `labels`, and `limits`, and returned marks, final result, `log` lines with marks, and facts read) and a `middleware` key in `--json` carrying the same trace shape as the evaluation log (including `plan.limits`). A reject, hold, chain fault, refusal, or post-accept error (such as a failed preflight or plan compile) prints the trace (`{ target, middleware, warnings }` under `--json`) without an accepted plan and exits with the launch's own error and status (exit `122` for a hold, failing immediately instead of waiting).
- **Context overrides (`--context <JSON|PATH>`)**: accepts a JSON object inline (`{...}`) or from a file path and lays it over `ctx` and its lazy facts before evaluation. Valid top-level keys are `origin`, `loop`, `workflow`, `caller`, `launch`, `seat`, `now`, `accounts`, `agents`, `machine`, `reading`, `counts`, and `starts`. The parser requires a JSON object with only those top-level keys and validates `now` (RFC 3339 string), `reading` (object of valid `--when` keys and string, null, or window-target values), `counts` (object of valid label keys and non-negative integer values), and `starts` (object of valid label keys mapping valid canonicalized `1s` to `30d` window strings, with no duplicates after canonicalization, to non-negative integer values), failing with exit `2` on an unreadable file, non-object document, unknown key, or invalid `now`, `reading`, `counts`, or `starts` value even when the chain is empty; all other keys are merged or applied as given. Overriding `launch.checkout` changes only the exposed `ctx.launch.checkout` string; `machine.disk_free_bytes` and checkout-keyed readings still use the real checkout.
- **Merge rules**: JSON objects merge recursively key by key (so overriding `launch.cwd` keeps `launch.checkout`, and overriding `machine.pressure.cpu` keeps `machine.disk_free_bytes`), and any non-object value replaces the base value.
- **Lazy properties**: `accounts`, `agents`, and `machine` remain lazy; untouched overrides are absent from `trace.facts`, and touched overrides are recorded as read. An object overlay merges over the live property, while a non-object value (such as an `accounts` array or `null`) replaces without reading disk.
- **Readings**: `reading` is a JSON object mapping canonicalized `--when` keys (`team.stage`, `ci`, `pr`, `pr.queue`, `pr.mergeable`, `pr.review` with optional `[branch]`, `window.5h.left`, `window.7d.left`) to `string | null`. Window keys (`window.5h.left`, `window.7d.left`) also accept an object mapping `<provider>` (matching `ctx.reading(key, { provider })` with omitted `account`) or `<provider>@<account>` (matching `ctx.reading(key, { provider, account })`) to `string | null`. Un-overridden readings delegate to real caches, and every touched reading records its canonical key in `trace.facts`.
- **Counts**: `counts` is a JSON object mapping valid label keys to non-negative integers. Each overridden key replaces the external concurrent label census value for both `ctx.count(key)` and concurrent `limit(plan, key, max, options?)` without running a live census (earlier accepted seats in the same launch still add on top), while un-overridden keys read the live census write-free and lock-free. Every touched concurrent key records `{"kind":"count","key":"<key>"}` in `trace.facts` (rendered as `ctx.count("<key>")` in text output).
- **Starts**: `starts` is a JSON object mapping valid label keys to objects of `{ "<per>": <count> }` where each `<per>` is a valid `1s` to `30d` window string (canonicalized like `per`; duplicate windows after canonicalization such as `"60m"` and `"1h"` are refused with exit `2`) and each `<count>` is a non-negative integer. Each overridden `(key, per)` pair replaces the external windowed start count for both `ctx.count(key, { per })` and windowed `limit(plan, key, max, { per })` without reading `~/.rimz/launch-starts/starts.jsonl` (earlier accepted seats in the same launch still add on top), while un-overridden `(key, per)` pairs read the live start record and live reservations against `ctx.now` write-free and lock-free. Every touched windowed pair records `{"kind":"count","key":"<key>","per":"<per>"}` in `trace.facts` (rendered as `ctx.count("<key>", per="<per>")` in text output).
- **Clock (`now`)**: when set, `now` must be an RFC 3339 timestamp string. It replaces `ctx.now` and sets the clock used to project un-overridden lazy facts (`accounts`, `agents`, `window.*` readings, and live windowed `ctx.count`/`limit` cutoffs), while `next(...)` continues resolving against real state and the real clock.
