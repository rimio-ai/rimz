# Config CLI

`rimz config` reads and edits the per-machine config: three commented TOML files under the RimZ home, `~/.rimz/`, that you own and can edit by hand. `rimz list-themes` and `rimz list-pets` print the choices for the two settings with many values, `theme.scheme` and `theme.pets.pet`. What each key means, the merge order, and the project config tier are in the [configuration guide](../../guide/configuration.md).

```sh
rimz config init [--force] [--print]
rimz config path
rimz config get [KEY] [--json]
rimz config set <KEY> <VALUE>
rimz config unset <KEY>
rimz list-themes [--json]
rimz list-pets [--json]
```

A refusal or error exits 1, following the CLI-wide [exit codes](../cli.md#exit-codes); the [global flags](../cli.md#global-flags) are defined there too.

## The config files

The directory is `$RIMZ_HOME`, or `~/.rimz/` when `RIMZ_HOME` is unset; [`rimz paths`](./paths.md) prints it with every other location. A dotted key's first segment decides which file `rimz config set` and `rimz config unset` write.

| File | Keys routed to it | What it holds |
| --- | --- | --- |
| `config.toml` | every key not listed below (`agents.*` preferences and commands, `resume.*`, `harness.*`, `sidebar.*`, `remote_control.*`, `timezone`, ...) | room behaviour: accounts, notifications, remote control, multiplexer options, resume, compaction |
| `theme.toml` | `theme.*` | sidebar appearance and pets |
| `loop.toml` | `loop.*` | loop defaults and task definitions |

Two key families land under a different table than their dotted name suggests. `theme.colors.*` lands in the root `[colors.*]` tables of `theme.toml`, so an Alacritty palette pasted there keeps working. `loop.*` drops the `loop.` prefix inside `loop.toml`, so `loop.default-timeout` is the file's top-level `default-timeout`.

The same directory holds `remote.toml` (SSH room aliases, managed by [`rimz remote`](./remote.md)) and `agents/`, `subagents/`, `teams/`, `traits/`, and `skills/` ([Markdown definitions](../definitions.md) and the shared [skill library](../../guide/configuration.md#skills)), `workflows/` ([workflows](./workflow.md)), plus installed [packs](./packs.md) under `packs/`. `RIMZ_AGENTS_HOME` relocates the definition trees, library, workflows, and packs together. `rimz config get` includes loaded definitions; `set` does not edit their source files.

## Write the templates

```sh
rimz config init           # write all three files
rimz config init --print   # print the templates, write nothing
```

`init` writes the shipped template for each of the three files and prints `wrote <path>` for each, in the order `config.toml`, `theme.toml`, `loop.toml`. Every template setting is commented, so a fresh file follows the defaults; `rimz config init --print` is the complete, current list of keys and defaults.

| Flag | Effect |
| --- | --- |
| (none) | Refuses when any of the three files exists: `` <path> already exists; pass --force to replace the per-machine config set ``. Nothing is written. |
| `--force` | Overwrites all three files with fresh templates. Every value and comment you added is lost. |
| `--print` | Prints the three templates to stdout, each under a `# === <file> ===` header, and touches no file. `--force` has no effect alongside it. |

`init --force` is the clean reset; [`rimz setup --reset`](./getting-started.md#set-up-the-machine) does the same after a confirmation, then asks the setup questions. To refresh existing files against newer templates and keep your values, run [`rimz setup`](./getting-started.md#set-up-the-machine), which merges instead.

## Print the config path

`rimz config path` prints the resolved path of `config.toml`, whether or not the file exists. `theme.toml` and `loop.toml` sit beside it.

```console
$ rimz config path
/home/me/.rimz/config.toml
```

## Read a value

`rimz config get` loads the effective config (the three files layered over built-in defaults, plus profiles and teams from `~/.rimz/`) and prints it. It reads strictly: a TOML error or an invalid value in `config.toml`, `theme.toml`, or `loop.toml` fails the command with that error instead of falling back to defaults. An unknown `scheme` or a malformed inline `[colors]` palette in `theme.toml` does not fail it: the value loads as written, and `rimz start` and `rimz doctor` report it. An invalid `[accounts.capacity.<kind>]` entry does not fail it either: the entry is ignored as if absent, and room entry and `rimz accounts` warn. An invalid `[[palette.pins]]` row does not fail it either: valid rows load in file order and each bad row is skipped while the rest of `config.toml` loads. A broken Markdown definition does not fail it either; `rimz agents validate` names it.

| Form | Prints |
| --- | --- |
| `rimz config get` | The whole effective config as TOML, with `[models.<kind>]` rendered as aligned inline tables and trailing comment marks. |
| `rimz config get <KEY>` | A scalar or array bare on one line; a table as TOML. |
| `rimz config get models` | Every built-in and added model across every kind that has any, grouped under `[models.<kind>]` headers as aligned inline tables with trailing comment marks (`# yours`, `# yours: <fields>`, `# follows the newest <name>`). |
| `rimz config get models.<kind>` | That kind's effective model lines without a `[models.<kind>]` header. |
| `rimz config get models.<kind>.<name>` | One model's effective inline table (built-in or added), with its trailing comment mark if any. |
| `rimz config get models.<kind>.<name>.<field>` | One effective field (`id`, `tier`, `effort`, `max-effort`) bare on one line, or `config key ... is unset` when absent. |
| `--json` | The same selection as pretty-printed JSON, with merged model entries and no comment marks. |

```console
$ rimz config get sidebar.focus_key
Alt+p
$ rimz config get theme.scheme
error: config key `theme.scheme` is unset
```

A key RimZ knows but that has no stored value and no printed default fails with `` config key `KEY` is unset `` and exit 1. Several optional keys whose default is resolved at runtime answer this way until you set them, among them `theme.scheme`, `theme.mode`, and `loop.default-timeout`; the template shows their defaults. A key RimZ does not know fails with `` unknown config key `KEY` ``, and a key with an empty segment (`theme..scheme`) fails with `config keys use non-empty dotted segments`.

## Set a value

`rimz config set <KEY> <VALUE>` changes one key in its owning file and prints a plain-text value receipt on stdout: `set <full key> = <TOML value>  (<previous value>)`. Shorthands print the expanded key, such as `theme.scheme`. Values omit comments and surrounding whitespace. Tables print inline, and multiline strings use escaped line breaks to keep the receipt on one line. The parenthesis is `was <old TOML>` when the key was present in the file, `was <default TOML>, the default` when it was absent but had a built-in default, or `was unset`. A value semantically equal to the previous value, including an absent key set to its default, prints `unchanged` instead. The file is written in that case too.

```console
$ rimz config set theme "Catppuccin Mocha"
set theme.scheme = "Catppuccin Mocha"  (was "TokyoNight Night", the default)
```

It runs these steps, and stops without writing at the first one that fails:

1. Parses the value (rules below) and rejects a key RimZ does not know or does not let `set` write, so a typo never lands in the file.
2. Reads the owning file, or starts from its template when the file does not exist.
3. Checks the value against the key's type and format.
4. Sets the key in place: it uncomments the file's commented line for the key when there is one and otherwise adds the key. An inline table on the key's path becomes a standard `[table]` block, keeping its comments; every other line stays as it was.
5. Validates the whole resulting file.
6. Writes the file atomically (a temporary file renamed over the original).

```sh
rimz config set theme "Catppuccin Mocha"                # theme.scheme in theme.toml
rimz config set theme.pets.enabled true                 # a TOML boolean
rimz config set notifications.triggers '["waiting", "failed"]'
rimz config set theme.display.context_meter.red '{ percent = 90, tokens = 400000 }'
```

To undo a change, set the old value again, or [unset the key](#unset-a-value) to return to the default.

### How the value is parsed

A value that parses as a TOML value is written as that value (`80`, `true`, `["a", "b"]`, an inline table); anything else is written as a string (`fresh`, `Catppuccin Mocha`). Quote a string that would otherwise parse as another type, such as `'"true"'`.

These keys always take a string: a value that parses as another TOML type is written as its text, so `200k`, `50/day`, `3`, or a theme named `0x96f` needs no extra quoting.

| Keys | Value |
| --- | --- |
| `theme.scheme`, and the shorthand `theme` | a bundled theme name or a path to an Alacritty TOML file |
| `theme.glyphs.set` and the shorthand `theme.glyphs`; `theme.glyphs.<set>.<namespace>.<role>` | a glyph set name or glyph string |
| `models.<kind>.<name>.id`, `models.<kind>.<name>.tier`, `models.<kind>.<name>.max-effort` | the provider model ID, display-only tier (`intern`, `junior`, `senior`, or `principal`), or effort ceiling for that model; see [models](../../guide/configuration.md#models) |
| `harness.auto_compact` | `off` or a token count from `100k` through `1M` (unset by default: `272k` on native-enforced and RimZ-enforced kinds); see [auto-compaction ceiling](../../guide/configuration.md#auto-compaction-ceiling) |
| `harness.smart_compact` | `off`, a token count (`258k`, the default), or a percentage (`70%`); fallback for [the mid-turn compaction reminder and compact-first delivery](../../guide/configuration.md#smart-compaction), overridden per role or profile |
| `harness.flip_compact` | `off`, a token count (`180k`), or a percentage (`70%`); unset by default; see [hand-off compaction](../../guide/configuration.md#hand-off-compaction) |
| `harness.compact_instruction` | any string, including `""` |
| `harness.idle_compact` | `off` or a token floor such as `100k` (default); see [idle compaction](../../guide/configuration.md#idle-compaction) |
| `harness.typing_hold` | a non-zero duration (default `30s`), or `off`; holds message writes after counted pane input on Linux, including after leaving the pane, or a current viewing client's input on other platforms; see [input timing](../../guide/messaging.md#park-steer-interrupt-or-schedule) |
| `harness.prompt_cache_margin` | a non-zero duration (default `1m`): how long before a prompt cache expires that cache pings and idle compaction fire. It must be shorter than every finite static prompt-cache lifetime (settings, provider defaults, fallback) and than `harness.cache_keepalive_max`. An agent's observed cache write overrides the static lifetimes, even `off` or `infinite`, and may be shorter; see [idle compaction](../../guide/configuration.md#idle-compaction) |
| `harness.prompt_cache_ttl.<kind>` | `off`, `infinite`, or a non-zero duration longer than `harness.prompt_cache_margin`, such as `5m`; `<kind>` is a built-in or installed plugin kind |
| `harness.prompt_cache_ttl.<kind>.<sign-in>` | the same, for one sign-in: `<sign-in>` is `subscription` or `api-key`, never an account name; refused with `` `<kind>` is not a table `` when `<kind>` already holds a plain value |
| `harness.prompt_cache_ttl.fallback` | `off` (default), `infinite`, or a duration longer than the margin |
| `harness.cache_keepalive_max` | `off` or a non-zero duration longer than the margin (default `6h`); stops keepalive pings that would start this long after the agent's last request of its own. The same value is how far off a [limit-parked subagent's](./subagents.md#a-child-paused-on-a-provider-limit) reset may be for its run to be held (`6h` when `off`), even with `harness.cache_keepalive` set to `false` |
| `harness.keep_warm` | `off` (default; bare `false` is accepted and written as `"off"`) or a duration such as `2h`; global idle keep-warm maximum, overridden by profiles, teams, or roles; no block form; see [keep-warm](../../guide/configuration.md#keep-warm) |
| `harness.keep_warm_min_ttl` | `off` or a duration (default `30m`); see [keep-warm](../../guide/configuration.md#keep-warm) |
| `harness.budget` | an amount ending in `/day` |
| `harness.turn_budget` | a dollar amount such as `3` or `$2.50` |
| `accounts.budget.<kind>` | an amount ending in `/day` or `/month`; monthly caps count API-key billing, not subscriptions |
| `accounts.<kind>.<name>.budget` | an amount ending in `/day` or `/month`, overriding the kind cap; requires `history = "standalone"`, except on a Grok account, which is always standalone |
| `accounts.use.<kind>` | an account name or `default`; declaration is checked when a room resolves that provider's account for start or launch, not by `set`. Prefer [`rimz accounts use --global`](./accounts.md#use), which preflights a named account before selecting it. `accounts.use` itself and deeper paths are not settable. |
| `accounts.<kind>.<name>.label` | a display-only string following the [account label rules](./accounts.md#kinds-names-and-homes). `set` validates it and declares the account when `<name>` is not yet declared, so check the name; clear with `rimz accounts add <kind> <name> --label ''`. |
| `accounts.capacity.<kind>.<plan_key>.until` | an optional inclusive calendar date `YYYY-MM-DD` evaluated in the configured `timezone`; requires `units` on the same entry; see [accounts](../../guide/configuration.md#accounts) |
| `harness.auto_redeem.min_gain`, `harness.auto_redeem.<kind>.min_gain` | a positive duration (`s`, `m`, `h`, `d`); default `72h`; see [auto-redeem](../../guide/configuration.md#auto-redeem) |
| `gc.older_than` | a duration such as `8h` or `3d` (default `7d`) |
| `gc.tmp_grace` | a positive duration (`s`, `m`, `h`, `d`); default `1d`, separate from owned-state retention |
| `gc.transcript_retention` | `forever` (default) or a positive duration (`s`, `m`, `h`, `d`); governs transcript and message history together |
| `gc.team_notes_retention` | `forever` (default) or a positive duration (`s`, `m`, `h`, `d`); removes whole closed team-note runs by their newest recursive entry modification |
| `gc.tmp_floor_min` | a byte size (`B`, `KB`, `KiB`, `MB`, `MiB`, `GB`, `GiB`, or decimal `K`/`M`/`G`); default `10GiB` |
| `remote.paste_max` | a byte size, as `gc.tmp_floor_min`; default `1GiB`, the largest total of one `rimz remote connect` upload |
| `throttle.min-memory`, `throttle.min-disk` | a positive byte size, as `gc.tmp_floor_min`; unset by default; see [agent start limits](../../guide/configuration.md#agent-start-limits) |
| `agents.hibernate.after`, `agents.hibernate.deep_after` | a duration from `0s` through `24h` (`s`, `m`, `h`, `d`) with `deep_after >= after`; defaults `30m` and `120m`; see [agent hibernation](../../guide/configuration.md#agent-hibernation) |
| `agents.hibernate.unload_after` | `off` or a duration from `0s` through `30d` (`s`, `m`, `h`, `d`); default `6h`; see [agent hibernation](../../guide/configuration.md#agent-hibernation) |
| `agents.startup-relaunch-wait` | a duration from `0s` through `24h` (`s`, `m`, `h`, `d`); default `3s`; see [startup relaunches](../../guide/configuration.md#startup-relaunches) |
| `agents.auto-approve-delay` | a duration of at least `3m` (`s`, `m`, `h`, `d`); default `5m`; see [delayed auto-approve](../../guide/configuration.md#delayed-auto-approve) |

The two shorthands write the full key: `rimz config set theme <name>` sets `theme.scheme`, and `rimz config set theme.glyphs <set>` sets `theme.glyphs.set`. Each refuses a value that is not a string.

These keys follow the general rule, and `set` checks their format:

| Keys | Value |
| --- | --- |
| `harness.cache_keepalive` | a boolean, default `true`; `false` disables all cache pings |
| `harness.stall_nudge` | a boolean, default `true`; `false` disables automated stall interrupts (once per stalled turn at `agents.attention.stalled_after_secs`), silent-subagent parent notices (once per run, 60 seconds past `agents.attention.stalled_after_secs` for mid-turn silence and at the window for never-started or stopped-on-error children), and the [stalled-team nudge](../../guide/configuration.md#stalled-team-nudge) (one per stage visit once an unfinished stage stalls at `agents.attention.stage_stalled_after_secs`). |
| `accounts.<kind>.<name>.history` | `shared` or `standalone`; `set` only declares the mode. For Claude, Codex, Pi, and Grok (where Grok is always effectively `standalone`), or switching Antigravity to `shared`, `rimz accounts add <kind> <name>` or the next launch on the account reconciles the account home (linking or unlinking entries for Claude, Codex, Pi, and Grok, or setting non-login entries aside for shared Antigravity). Switching an Antigravity account from `shared` to `standalone` leaves the account home without `settings.json`, so launches refuse with `hooks missing` until `rimz accounts add antigravity <name>` installs hooks there. `get` reports `shared` as unset, since absent means shared. |
| `accounts.capacity.<kind>.<plan_key>`, `accounts.capacity.<kind>.<plan_key>.units` | a weekly capacity override entry (`{ units = N }` with optional `until = "YYYY-MM-DD"`) or its positive integer `units` field, keyed by a provider with a built-in table and one of its declared `plan_key` values; `accounts.capacity` and `accounts.capacity.<kind>` are not settable; see [accounts](../../guide/configuration.md#accounts) |
| `harness.auto_redeem.level`, `harness.auto_redeem.<kind>.level` | `rescue` (default), `gain`, or `paced`; `paced` runs as `gain` for `claude`, and `harness.auto_redeem.claude.level = "paced"` warns; see [auto-redeem](../../guide/configuration.md#auto-redeem) |
| `harness.auto_redeem.spend_order`, `harness.auto_redeem.<kind>.spend_order` | `credits_first` (default) or `resets_first`; paid credit before useful banked resets, or the reverse. Expiry rescue is independent of this order. |
| `gc.tmp_floor_percent` | an integer from `0` to `100`; default `10` |
| `keys.keymap` | `rimz` (default), `tmux`, `zellij`, or `vim` |
| `keys.prefix` | a modified chord such as `Alt+p`; a terminal key alias is refused |
| `models.<kind>.<name>`, `models.<kind>.<name>.effort` | a model entry inline table (`{ id, tier, effort, max-effort }`) or an effort level string or `false` (`true` is refused); see [models](../../guide/configuration.md#models) |
| `middleware.launch` | an ordered TOML list of non-empty file stems containing no `/`, `\`, or NUL byte and not `.` or `..`; default `[]` |

### What set refuses

| Attempt | Error |
| --- | --- |
| `agents.profiles.*`, `agents.teams.*`, `subagents.profiles.*` | `edit <path>`, naming the Markdown definition file (`agents/<name>.md`, `teams/<name>.md`, or `subagents/<name>.md` under the definitions root); edit that file and run `rimz agents validate`. |
| A key RimZ does not know | `` unknown config key `KEY` `` |
| A retired `[resume]` redeem key (`resume.auto_redeem`, `resume.auto_redeem_min_gain`, `resume.spend_order`), for `get` and `unset` too | `` config key `KEY` is retired; set `NEW` under `[harness.auto_redeem]`, or under a provider's subtable such as `[harness.auto_redeem.codex]` `` |
| A retired `[throttle]` check key (`throttle.check`, `throttle.check-timeout`), for `get` and `unset` too | `` config key `KEY` is retired; delete it from ~/.rimz/config.toml; `[middleware] launch` replaces it `` |
| The retired `lsp.kill-floor-percent` key, for `get` and `unset` too | `` config key `lsp.kill-floor-percent` is retired; the watchdog now stops servers at the reserve (`reserve-percent`, `reserve-min`) `` |
| An unknown field under `models.<kind>.<name>` or a model name containing a dot (such as `models.opencode.deepseek-v4.1-flash.tier` or `models.opencode.deepseek-v4.1-flash`), for `get` and `unset` too | `` unknown config key `KEY`: model fields are `id`, `tier`, `effort`, and `max-effort`; a model name with a dot cannot be set by key, so write it quoted under `[models.<kind>]` in ~/.rimz/config.toml instead `` |
| A model name written in quote marks (such as `models.claude."opus[1m]".effort`) | `` models.KIND.NAME: a model name cannot contain a quote mark; use the key `models.KIND.UNQUOTED` `` |
| `middleware.data` and any key under it, for `unset` too, and a `middleware` table holding `data` | `` config key `KEY` belongs to a `[middleware.data.<name>]` data source; edit <path to config.toml> `` ([data sources](../middleware.md#data-sources)) |
| `middleware` while `config.toml` declares a `[middleware.data.<name>]` row, for `unset` too | `` config key `middleware` contains `[middleware.data.<name>]` data sources; set `middleware.launch` or edit <path to config.toml> `` |
| A whole table, such as `theme.display`, `accounts.use`, or `loop.tasks.<name>`, and any key under `keys.bind` | `` unknown config key `KEY` ``. Set one field inside the table, or edit it in the file. |
| `notifications`, `palette` | `` config key `KEY` contains the array of tables `TABLE`; edit <path to config.toml> ``, where `TABLE` is `notifications.handler` or `palette.pins` |
| `notifications.handler`, `palette.pins`, and their fields | `` config key `KEY` is an array of tables; edit <path to config.toml> `` |
| A key with an empty segment | `config keys use non-empty dotted segments` |
| A value of the wrong type or format | `` invalid value VALUE for `KEY`: ... ``, or a key-specific message such as `harness.idle_compact must be off or a positive token floor in digits or k, such as 100k or 1000k` |
| A key under a path segment that holds a plain value | `` `SEGMENT` is not a table `` |
| Any key, when the owning file already has a TOML or validation error | `` cannot set `KEY`: the existing config is invalid `` (or `cannot edit <path> — the file has a TOML error`). Fix the file first. |

Strict loads (`get`, and the validation inside `set`) refuse a `config.toml` that holds a retired setting, and name the fix:

- `harness.idle_compact_after`, or a recognized retired `idle_compact` value (`auto`, `always`, `on`, or a duration such as `25m`): run `rimz setup`, or run `rimz config set harness.idle_compact 100k` and delete `idle_compact_after`. See [setup's repair](../../guide/setup.md) for keeping current preferences.
- A `[agents.profiles]`, `[agents.teams]`, `[subagents.profiles]`, or `[profiles]` table: move each entry into its Markdown definition file.
- `[throttle] check` or `[throttle] check-timeout`: refused as removed; delete the key from `~/.rimz/config.toml` (`[middleware] launch` replaces them).

Lenient runtime loads keep the whole-file fallback to built-in defaults for room entry, read-only views, `theme.toml`, and `loop.toml`, while launches and worktree creation refuse an unreadable `config.toml` ([when a file is broken](../../guide/configuration.md#when-a-file-is-broken)).

### Keys that do more than write

Four keys check or change the machine beyond the file.

`agents.isolation scoped` probes bubblewrap before writing. On Linux it looks for `bwrap` on `PATH` and runs a trivial command inside a bubblewrap mount view; on any other OS, with `bwrap` missing, or when the probe fails (commonly unprivileged user namespaces disabled by sysctl or AppArmor), the command prints the reason and leaves `config.toml` unchanged. `host`, the default, and `sandbox` run no probe, when saved or at launch, since `sandbox` only adds each provider's own sandbox flag. The setting applies to later launches, restarts included; running panes keep the isolation they started with. The per-launch `--isolation` flag on [`rimz agents`](./agents.md), [`rimz teams`](./teams.md), [`rimz subagents`](./subagents.md), and `rimz agents fork` takes precedence, and what isolation changes is in [security](../../guide/security.md#provider-sandbox-isolation).

`agents.shell` accepts an installed shell's bare name or absolute path. A bare name is looked up on this process's PATH and validated before writing; the file keeps the name. Its receipt adds `  resolves to <path> here`, followed by `  also on PATH: <path>; pass its full path to use that one instead` for each later distinct file in PATH order. Copies of the same file collapse, including symlinks and, on Unix, hard links. An unknown name, a relative path containing a slash, a login-disabled shell such as `nologin` or `false`, or a csh-family shell refuses without writing. Absolute paths are validated and used as written. See [launch preferences](../../guide/configuration.md#agent-definitions-and-launch-preferences) for the room-start lookup, per-launch fallback, and full-path pin.

`remote_control.claude` and `remote_control.codex` switch the provider's remote-control host on the running machine. Setting either to `true` checks the host's preconditions first and refuses with the fix when they fail. After the write, `claude` adds or closes the `claude remote-control` pane in every running room's `rimzd` daemons tab, and `codex` starts or stops the shared Codex remote-control daemon. A hand edit reaches Claude hosts on the background view's next repair pass, but for Codex it changes only what later room starts do, so use `set` to start or stop a running daemon. A stopped room starts with blocked hosts off for that run and records the warnings without prompting or changing `config.toml`. Entry to a live room warns without changing its applied policy. What each host runs is in the [remote guide](../../guide/remote.md#answer-asks-from-your-phone).

## Unset a value

`rimz config unset <KEY>` returns one key to its default by removing it from its owning file, and prints a receipt on stdout: `unset <full key>  (was <old TOML>; <default>)`. The default part is `default <TOML>` for a key with a built-in default, `now the scheme default` for a color the color scheme supplies (a `[theme]` color role such as `selection_bg`, a `theme.colors.*` slot, or a `theme.providers.*` color), and `no default` otherwise. A key that is not in the file, or a file that does not exist, prints `unset <full key>  (unchanged)`, writes nothing, and exits 0.

```console
$ rimz config set theme.display.highlight_steps.band 128
set theme.display.highlight_steps.band = 128  (was 5, the default)
$ rimz config unset theme.display.highlight_steps.band
unset theme.display.highlight_steps.band  (was 128; default 5)
$ rimz config unset theme.display.highlight_steps.band
unset theme.display.highlight_steps.band  (unchanged)
$ rimz config unset theme.selection_bg
unset theme.selection_bg  (was "#2f3b63"; now the scheme default)
```

A table key, such as `theme.display.highlight_steps`, clears every key under it, including those in its sub-tables, and keeps each `[table]` header and every comment. A whole-entry table, a `theme.display.context_meter.<band>`, an `lsp.servers.<name>`, an `accounts.capacity.<kind>.<plan_key>`, or a `models.<kind>.<name>` entry, is removed whole, header included (unsetting the last remaining field of a `models.<kind>.<name>` entry removes the entry whole too); comments above its header move to the next one. The receipt prints the old and default tables inline. The shorthands `theme` and `theme.glyphs` unset `theme.scheme` and `theme.glyphs.set`.

It runs these steps, and stops without writing at the first one that fails:

1. Rejects the keys `set` rejects ([What set refuses](#what-set-refuses)), except a whole table that `get` can read, which `unset` accepts.
2. Reads the owning file. An inline table on the key's path becomes a standard `[table]` block, keeping its comments, as `set` does.
3. Removes each value's line, with any comment on that line. A key the template documents as a commented `## key = default` line under the same header gets that line back, unless the file still has one: this undoes the uncommenting `set` does, so a `set` followed by an `unset` of the same key leaves a file written from the template as it was. A key written as a dotted key under another header (`highlight_steps.band = 9` under `[theme.display]`) is removed without restoring a line. Every other line stays as it was.
4. Validates the whole resulting file.
5. Writes the file atomically.

`unset` also refuses these:

| Attempt | Error |
| --- | --- |
| `loop`, which names all of `loop.toml` | `` `loop` is the whole of <path to loop.toml>; unset one key inside it ``. `rimz config init --force` resets every file. |
| `accounts.<kind>` or `accounts.<kind>.<name>` for a kind with named accounts | `` `KEY` declares accounts; run `rimz accounts remove <kind> <name>` ``. Its fields (`label`, `home`, `history`, `budget`) unset one at a time. |
| A removal that leaves the file invalid, such as a required field of a whole-entry table | `` cannot unset `KEY`: <validation message> `` |

`unset remote_control.claude` or `unset remote_control.codex` returns the host to its default, off, and applies that to the running machine as `set ... false` does. `unset remote_control` does the same for both hosts ([Keys that do more than write](#keys-that-do-more-than-write)).

## List themes

`rimz list-themes` prints the bundled Alacritty theme names, sorted. Each name works as the value of `rimz config set theme.scheme <name>`; quote a name with spaces.

| Output | Shape |
| --- | --- |
| On a terminal | An aligned table: each name, then color chips for background and foreground and for the six ANSI hues (red, green, yellow, blue, magenta, cyan), under a legend row that labels them `bg fg` and `r g y b m c`. |
| Piped | One name per line. |
| `--json` | A JSON array of names. |

```console
$ rimz list-themes | head -3
0x96f
12-bit Rainbow
3024 Day
```

Custom scheme files and color slots are in the [theming guide](../../guide/theme.md#color-scheme).

## List pets

`rimz list-pets` lists every pet id you can give `theme.pets.pet`: the built-in pets first, then each pet installed under `$HOME/.codex/pets/` (a directory holding `pet.json`), sorted by directory name. An installed pet's id is that directory name.

A built-in id wins a collision: install a petdex pet named `rocky` and the list prints `rocky` twice, but `theme.pets.pet = "rocky"` still selects the built-in, so reach the installed one by its directory path instead. RimZ resolves the setting in order: a built-in id, then an `http://` or `https://` selector as a remote sprite sheet (an `http://` sheet fails to load, since remote sheets must be HTTPS), then a selector containing `/` or `.` or starting with `~` as a local path, and anything else as an installed pet's directory name.

| Output | Shape |
| --- | --- |
| On a terminal | A preview grid sized to the terminal width, each pet's idle sprite over its id. Sprites draw as pixels when `theme.pets.glyphs` and the terminal allow kitty graphics, and as cell art otherwise. |
| Piped | One id per line. Loads no sprite. |
| `--json` | A JSON array of ids, built-ins first. Loads no sprite. |

On a machine with no installed pets:

```console
$ rimz list-pets --json
[
  "codex",
  "dewey",
  "fireball",
  "rocky",
  "seedy",
  "stacky",
  "bsod",
  "null-signal"
]
```

The terminal preview fetches each built-in sprite sheet over HTTPS into `~/.rimz/cache/pets/v1/assets/` on first use and reads installed pets from disk. With `RIMZ_PETS_OFFLINE=1` it reads the cache only. A pet that cannot load leaves an empty slot, and the grid ends with `(some pets unavailable - check network, or RIMZ_PETS_OFFLINE serves cache only)`; the command still exits 0. Render tiers, custom sheets, and petdex installs are in the [pets guide](../../guide/pets.md).
