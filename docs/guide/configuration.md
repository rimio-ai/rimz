# Configuration

RimZ starts with no configuration: run it in a project and you have a working room. Everything you change afterwards is a file you own. Preferences are TOML under `~/.rimz/`, and reusable agents and teams are Markdown with YAML frontmatter. There is no config daemon holding your settings, no separate UI, and nothing to learn beyond TOML.

Change one line when you have a reason: pin a theme, save a launch profile, route a notification to your phone. This page opens with the settings most people touch and what changing one does to your disk, then maps where configuration lives and how the layers combine, then gives a section per file so you can jump to the one you are editing. On a fresh machine, [set up your machine](./setup.md) walks the first pass; this page is what it links into.

## Common changes

Most people touch a handful of settings and leave the rest on their defaults. Each line below is the whole change: `rimz config set` writes the value into the file that owns it, in place, so you never open an editor.

```sh
rimz config set theme "Catppuccin Mocha"       # sidebar palette; `rimz list-themes` shows the choices
rimz config set theme.style modern             # truecolor plus Nerd Font glyphs
rimz config set theme.pets.enabled true        # an animated companion on the provider dashboard
rimz config set resume.auto_continue true      # resume rate-limit and API-error parks on their own
rimz config set harness.smart_compact 200k     # remind a filling turn to compact; compact before the next prompt
rimz config set harness.idle_compact off       # disable idle compaction on this machine
rimz config set notifications.triggers '["waiting", "failed"]'   # which cards raise a banner
rimz config set sidebar.focus_key "Alt+p"      # the chord that jumps to the sidebar from any pane
rimz config set sidebar.zoom_key "Alt+g"       # smart fullscreen zoom that skips sidebar chrome
rimz config set timezone "America/New_York"    # transcript times, scheduling, and the "today" cutoff
```

### What `rimz config set` does to your disk

`set` edits one real file, and knowing which file and how is what makes it safe to run.

It takes a dotted key and routes it to the file that owns it: `theme.*` to `theme.toml`, `loop.*` to `loop.toml`, everything else to `config.toml`. A key RimZ does not know is refused, so a typo never reaches the file. The edit itself is in place, through `toml_edit`, so your comments and surrounding formatting survive. RimZ then re-validates the whole result and writes it as a temp file renamed over the original, so a crash mid-write never leaves half a file.

What lands is byte-for-byte the file you would have edited by hand, which is what makes undoing ordinary: run `set` again with the old value, or run `rimz config unset <key>` to fall back to the default. `unset` removes the line and, where the template documented the key as a commented default, puts that commented line back.

A bare value becomes a TOML value when it parses (`80`, `false`, an array, an inline table) and a string otherwise (`fresh`, `always`). Set a whole color band as an inline table: `rimz config set theme.display.context_meter.red '{ percent = 90, tokens = 400000 }'`. Keys under `theme.colors.*` write to the root `[colors.*]` table in `theme.toml`, so an Alacritty palette pasted there stays paste-compatible. The step list, the value grammar, and every refusal are in the [config reference](../reference/cli/config.md#set-a-value).

### Read a value back

```sh
rimz config path                          # the resolved config.toml path
rimz config get                           # the whole effective config as TOML
rimz config get theme.display.max_cols    # one value
rimz config get sidebar --json
```

`get` prints the effective config: your overrides layered over the built-in defaults. It answers "what is RimZ actually using", not "what did I write", so a key you never set prints the default it follows. A few optional keys whose default is resolved at runtime, `theme.scheme` among them, answer `config key ... is unset` instead ([reference](../reference/cli/config.md#read-a-value)).

## Where your configuration lives

Configuration comes from two places, and each answers a different question.

Your personal settings live in one directory, the RimZ home `~/.rimz/`: your terminal, accounts, notifications, theme, and launch shortcuts. This tier is yours, uncommitted and outside project trust, so nothing you set here follows a repository to someone else's machine.

A repository can also carry shared configuration under `<repo>/.rimz/`: `<repo>/.rimz/config.toml` (agent environment overrides, loop tasks, language servers, and account defaults), Markdown definitions under `<repo>/.rimz/{agents,subagents,teams,traits}/`, and workflows under `<repo>/.rimz/workflows/`. Because each entry can run a command, alter a launch, or redirect credentials, RimZ tracks every entry as its own trust item (`<kind>:<name>`) and holds it until you review its privilege and grant it. The full model is [Project config](#project-config).

### The files in your home directory

You rarely open these by hand: `rimz config set` writes to them for you, and `rimz config init` creates them. The directory splits by concern so every command has one place to write and you always know which file owns a setting.

| File | What it holds |
| --- | --- |
| `config.toml` | room behavior, accounts, notifications, palette pins and prompt history, agent launch preferences and commands, machine start limits, worktree defaults, attention timing, resume, compaction |
| `theme.toml` | sidebar appearance: palette, slots, glyphs, animations, provider styling, pets ([theme.md](./theme.md)) |
| `loop.toml` | recurring loop task definitions and scheduled command checks |

Two more files in the directory are managed for you, and you reach both through their commands rather than by hand: `remote.toml` holds the named SSH room aliases [`rimz remote`](../reference/cli/remote.md#saved-aliases) writes; `trust/` holds the per-project grants [`rimz trust`](../internals/harness/trust.md) records.

Alongside them, `~/.rimz/` holds `agents.d/` for plugins, `middleware/` for [launch middleware](#launch-middleware), and `agents/`, `subagents/`, `teams/`, and `traits/` for [Markdown definitions](../reference/definitions.md), plus the shared `skills/` library, installed [packs](../reference/cli/packs.md) under `packs/`, the [`notes/`](../reference/cli/notes.md) store that `rimz notes add` writes, and `mcps/`, where a file replaces the wording of [RimZ's MCP tools](#rimz-tools-over-mcp). You edit your home Markdown files directly; `rimz config set` refuses profile and team definition keys.

Two environment variables move the directory. `RIMZ_HOME` moves the whole home. `RIMZ_AGENTS_HOME` moves only the definition trees, skill library, workflows, and packs, and it wins over `RIMZ_HOME` for them. `rimz doctor` lists it under HOME with the path it resolved to.

### Where RimZ keeps its files

Everything RimZ keeps for itself across a reboot lives under the home: the config files at the top, `ws/<name>/` for each project's room state, `accounts/<kind>/<name>/` for the provider homes RimZ placed, machine-wide `logs/`, `loops/`, `launch-history/`, `launch-reservations/`, `launch-starts/`, `command-history/`, `web/`, `builds/`, and `cache/`, and `mods/claude/`, the Claude mod every Claude account's settings list ([what install writes](../reference/cli/hooks-trust.md#what-install-writes)). What RimZ writes outside the home it writes into other programs' config: the reporting hooks `rimz hooks install` adds to each agent CLI, and the [skill links](#skills) a host launch makes in a provider's own skill directory.

Two of those are worth knowing by name. `cache/` holds downloaded assets, the presence plugin, and provider caches under `cache/providers/`, plus two non-rebuildable ledgers: account budget choices and park state, and auto-redeem stamps and rate memos. Deleting it loses those choices and memos and costs a cold provider dashboard and one full spending walk, but keeps recorded spend history. `accounts/` holds provider account homes with their credentials and transcripts, and `.history/` holds shared role, effort, closed-day spend, and quota records. A spend day whose transcripts are gone cannot be regenerated; no RimZ command removes this tree.

Room files that only matter while the machine is up (sockets, locks, wakeup pipes) sit on tmpfs under `$XDG_RUNTIME_DIR/rimz/ws/<name>/`, or `/tmp/rimz-<uid>/rimz/ws/<name>/` without a runtime dir, and `~/.rimz/run` links there once a room is born. Panes, scoped views, and hooks all inherit the `RIMZ_HOME` the room was born with.

A room's directory name is the project's basename plus the first hex digits of its workspace id, such as `ws/myrepo-3f2a/`, and the durable tree under the home and the runtime tree on tmpfs use that same name. When two projects share a basename and those digits, the newer one gets a longer name. `rimz paths` prints every location for the project you run it in, including its `team-notes/` archive, and `rimz paths --json` gives scripts the same thing ([reference](../reference/cli/paths.md)).

### How the layers combine

RimZ reads configuration in four layers, and a later layer wins:

1. built-in defaults,
2. project config (`<repo>/.rimz/config.toml` and `<repo>/.rimz/{agents,subagents,teams,traits}/`),
3. per-machine config (`~/.rimz/`),
4. CLI flags and `RIMZ_*` environment variables.

The per-machine layer applies to everything; CLI flags and `RIMZ_*` variables override where each command defines them. The project layer is narrower than a general override: RimZ reads it per trust item for `[[agents]]` environment overrides, repository definitions, language servers, accounts, and loop tasks below.

Within the per-machine definition layer, installed packs supply names below your own home files. Your home `coder` replaces a pack's `coder` everywhere a bare name is used, including the seats of a pack team. Two packs claiming a name without a home override conflict instead of choosing by install order. The [definition tier rules](../reference/definitions.md#definition-tiers) also cover repository definitions, broken overrides, and qualified parents.

One case inverts the order on purpose: a repository's Markdown definitions (`.rimz/{agents,subagents,teams,traits}/`) and project loop tasks (`[tasks]` in `.rimz/config.toml`) overlay your machine config and win name collisions for launches and repository definitions once granted (and refuse by name while held, without stepping aside for a home or pack copy), while machine definitions and machine workflows stay isolated from repository names ([Project config](#project-config)).

### When a file is broken

A missing per-machine TOML file uses defaults, and unknown keys warn except inside `[middleware]`, where an unknown key is a core parse error. A broken `theme.toml` warns, and every command that reads it runs on the built-in theme except `rimz config get`, which remains strict. A broken `config.toml` or `loop.toml` falls back to defaults with a warning in room entry (start, attach, web session) and the sidebar, and a broken `loop.toml` does the same in interactive agent launches. A broken `config.toml` refuses every launch (typed, supervised, MCP, workflow agent and team steps, loop agent and team fires, `rimz message --create`, `--continue`, `--resume`, `rimz teams`, `rimz agents resume` when launching fresh seats, `rimz agents fork`, and `rimz agents molt` with overrides) and worktree creation without writing a store event or creating a worktree (CLI launches exit `122`, and a refused loop fire records a strike-neutral `launch refused` row), while non-override replays (rebirth, pure recorded lane restores, `rimz agents restart`, child follow-ups, and plain `rimz agents molt`) still run ([details](./troubleshooting.md#rimz-cannot-parse-a-config-file)). A broken `config.toml` also disables delayed auto-approve presses so permission prompts stay in the pane for you ([delayed auto-approve](#delayed-auto-approve)). Commands that read the whole per-machine config (profile and team listings, `rimz accounts add`, `remove`, `redeem`, and `use --global`, and `rimz config get`) refuse with the error for either file. For any of the three files, `rimz config get` shows the strict error, `rimz config set` refuses to edit a broken one, and `rimz doctor` reports the failure.

Markdown definitions are strict about keys and types instead. A broken definition refuses only the launches that select it, every other profile keeps working, and read-only views still show the definitions that loaded. `rimz doctor` reports these failures and points at `rimz agents validate`, which names the file and the error; fixing the named source restores the launch.

## Generate and refresh the files

You never have to write these files from scratch. RimZ ships a commented template for each one, and generating them is safe to repeat.

```sh
rimz                       # first start writes whichever of the three files is missing, then opens the room
rimz setup                 # detect this machine, write or refresh config, and ask the setup questions
rimz config init           # write all three, refusing if any exists unless you pass --force
rimz config init --print   # print the commented templates without writing anything
```

Most people run `rimz` inside a project once, or `rimz setup` once, then edit the few lines they care about. A first start on an interactive terminal may ask which multiplexer to use, writes the per-machine config, offers hook install, and opens the room on defaults; a non-interactive first start writes the same defaults without prompting. `rimz setup` writes the same files and then asks about keys, appearance, and automation ([set up your machine](./setup.md)). It writes each file independently: delete `config.toml` and keep your `theme.toml`, and the next start writes the one that is missing and leaves the one you kept exactly as it is.

**Rerunning setup keeps your values.** On a machine that already has config, `rimz setup` merges without asking and opens on its review screen. `rimz setup --config-only` merges the same way, installs no hooks, and grants no trust. A non-interactive `rimz setup` without `--config-only` changes nothing at all.

A file that will not parse is the case to know first: setup leaves it byte-for-byte untouched, names the offending line and key when it can, and asks you to fix it before rerunning. Nothing is lost while the file is broken.

The merge itself starts from the shipped template and carries each value you set explicitly onto that template's own documented line, uncommented in place, so the refreshed file keeps the template's structure instead of collecting overrides at the top. It names every key it drops: an unknown key, and a recognized key whose value no longer validates.

Two things do not survive that rebuild. Comments you wrote yourself are gone, because the file is rebuilt from the template and only the template's own comments come back. And a value whose template line sits inside a commented-out table (`[agents]`, `[agents.worktree]`, `[agents.attention]`, `[agents.subagents]`) returns in a table the merge appends rather than on that line, so it keeps working but moves.

Markdown definitions are never touched. The files setup overwrites outright are `teams/consensus.md`, the [read-only copy of the built-in team consensus](../reference/definitions.md#the-built-in-consensus-copy), and `teams/consensus/reflect.md`, the copy of the shipped [`reflect` consensus piece](../reference/definitions.md#consensus-pieces): generated output RimZ never reads back.

Three paths replace a file wholesale with fresh templates: `rimz setup --reset` after you confirm it, `rimz config init --force`, and `rimz config init` on a machine with none of the three files. Plain `rimz config init` where one exists refuses and tells you to pass `--force`.

**The template is close to a field reference.** Every persisted `config.toml` and `theme.toml` section ships as commented TOML, so `rimz config init --print` is the fastest current list of keys and defaults. The `[throttle]` block shows example limits, all unset by default. The loop template shows the common task fields, and [loop tasks](#loop-tasks) below covers the rest. A line left commented keeps following the default future RimZ versions ship; uncommenting it makes that value this machine's override.

## config.toml: room behavior

`config.toml` holds how the room behaves. Each section below shows its shape and names every key it owns with that key's default, except the multiplexer tables, which are long enough that the section points at the template instead. The `[agents]` tables live under [agent definitions](#agent-definitions-and-launch-preferences), one section down.

### Notifications

Notifications deliver attention off-screen, best-effort, alongside the sidebar's unread cards. The [notifications guide](./notifications.md) covers what fires before you change anything; this section is the keys.

```toml
[notifications]
enabled = true
triggers = ["waiting", "failed"]
desktop = "auto"
sound = "bell"
suppress_focused = true
debounce_ms = 5000
coalesce_ms = 1000
remind_secs = 60
title = "RimZ: {{agent}} {{kind}}"
body = "{{task}}"
command = "ntfy publish rimz"

[[notifications.handler]]
name = "waiting-ntfy"
command = "ntfy publish --title {{title}} rimz {{body}}"
when = { kind = ["waiting"], worktree = ["feat/*"], handle = ["@planner"] }
```

| Key | Default | What it does |
| --- | --- | --- |
| `enabled` | `true` | `false` stops banners, bells, nudges, and all handlers and leaves the unread cards alone. |
| `triggers` | `["waiting", "failed"]` | Which newly unread kinds raise a banner or a handler. `paused` and `success` also become unread cards; `running` and `idle` stay quiet. |
| `desktop` | `"auto"` | `auto` emits terminal OSC notifications under tmux and skips them under Zellij, which drops notification OSCs. `osc` always emits, `off` never does. |
| `sound` | `"bell"` | `bell` writes a BEL byte and your terminal decides whether it is audible; `off` writes nothing. |
| `suppress_focused` | `true` | Skips the push for a pane you are already looking at. |
| `debounce_ms` | `5000` | The floor between two pushes for one agent. |
| `coalesce_ms` | `1000` | The window that batches several agents into one notification; `0` pushes as soon as the sidebar sees the change. |
| `remind_secs` | `60` | Seconds between reminders about cards still unread; `0` stops them. |
| `title`, `body` | unset | Optional banner templates for agent and coalesced notifications. Reminders and remote-link alerts keep their built-in text. |
| `command` | unset | Shorthand for one unconditional handler. |
| `[[notifications.handler]]` | none | A command RimZ runs through `sh -c` when every `when` clause present matches. |

`title`, `body`, and a handler `command` substitute `{{kind}}`, `{{agent}}`, `{{handle}}`, `{{status}}`, `{{worktree}}`, `{{task}}`, `{{count}}`, `{{unread}}`, `{{pane}}`, and `{{root}}`; a handler command may also use `{{title}}` and `{{body}}`, the rendered banner strings. `agent` and `handle` join the handles or roles when one notification covers several agents, and a variable a notification kind does not carry renders empty.

Each substituted value in a command is shell-quoted as one token, so write `ntfy publish --title {{title}} rimz {{body}}`, never `--title "{{title}}"`. Handlers also receive the same event as `RIMZ_NOTIFY_*` environment variables, listed beside the templates in [what the handler receives](./notifications.md#what-the-handler-receives).

A handler's `when` clauses filter it. `kind` names notification kinds (`waiting`, `failed`, `paused`, `success`, `coalesced`, `reminder`, `loop_disabled`, `link_lost`, `link_restored`), `worktree` glob-matches an agent's branch or path, and `handle` glob-matches its handle or role, with a leading `@` accepted in the pattern.

### Resume

```toml
[resume]
on_rebirth = true
max = 128
auto_continue = false
auto_continue_backoff_secs = [180, 300]
auto_continue_max_retries = 12
auto_continue_text = "continue"
```

Resume covers two moments: bringing the room back after the machine or the multiplexer went down, and picking a turn back up after a provider parked it. The behavior model is [loops → keep the fleet moving](./loops.md#keep-the-fleet-moving); these are its keys.

**A rebirth after a reboot or multiplexer crash.** RimZ offers to recover the prior top-level agents from the durable record: the prompt defaults to yes, a non-interactive start recovers without asking, and each restored non-team agent comes up idle in its own tab (named teams come back in their declared layout tab). If a team's definition is gone or no longer resolves, or its saved launch settings cannot be restored, a warning names the team and why: its members resume individually without the team's layout and prompt layers. If a tab fails to open, RimZ names it and offers its agents again at the next rebirth; a running room only tells you they stay parked. A top-level agent that cannot be resumed is dropped only when you say so at a second prompt, which defaults to no; until then it remains parked. Its prior subagents are closed automatically, because a resumed parent relaunches any children it still needs. A missing worktree is listed as `worktree gone` and kept until you choose to drop the agent, so a volume not yet mounted after a reboot does not lose its agents. `on_rebirth = false`, `--no-resume`, and a plain `rimz reset` come up with no agents: at a terminal that is your decision and the prior agents are recorded as ended, while a start with no terminal leaves the top-level agents parked. `max` (default 128) caps how many loose agents one birth relaunches; team panes are planned before that cap applies, so a large team can exceed it on its own. When a team seat has been refilled, RimZ retires its old parked session instead of offering it again.

Subagent children are never restored. A child's open run cut off by the crash reports as canceled to its parent, which can relaunch the work if it is still needed.

A running room never asks about parked agents, whether you use Zellij or tmux. Use `rimz agents resume '#channel'` or `rimz agents resume <worktree>` to bring a group back. An attended `rimz start --no-resume` ends all parked candidates instead, without a prompt. The host reports the ended count; if there were none, start or attach prints `rimz: --no-resume changed nothing: the room was already running with no parked agents`. Remote connects with `--no-resume` report the same outcome.

**A park while the room is live.** `auto_continue` is off by default. Turned on, it picks a parked turn back up by typing `auto_continue_text` down the same path as `message --steer`:

- A rate-limit or spend-limit park fires when the limit refills, the later of the account's budget window reset and the refill time the provider's stop names, or five minutes after that for a Claude agent (below).
- An overload or transient API-error park (a stalled stream, a timeout, a dropped connection) fires on the retry ramp. `auto_continue_backoff_secs = [180, 300]` sends the first retry three minutes after the failure, then one every five minutes.
- Every park type stops after `auto_continue_max_retries` (default 12, about an hour on the default ramp) and stays parked for you.

Claude Code has its own resume at a usage limit: shortly after the limit resets, it submits a prompt of its own asking Claude to continue the task it was on. With `auto_continue` on, RimZ launches Claude with that resume on (`autoContinueAtUsageLimit: true` in the launch's settings), which outranks an off you set in Claude's own `/config`, so Claude picks the turn back up first. RimZ's own continue for a Claude rate-limit or spend-limit park is the fallback: it waits five minutes past the reset and is typed only if no turn has started by then. A value you set for `autoContinueAtUsageLimit` in a profile's own `--settings` wins; with it off, Claude can open its limit menu by itself, and RimZ's continue then lands in that menu until you close it. The choice is fixed when the agent launches: changing `auto_continue` reaches a running Claude agent at its next restart.

`rimz setup` offers `auto_continue`, [auto-redeem](#auto-redeem) (when Codex is installed), and `idle_compact` as numbered rows in one question, each flipped by its number; auto-redeem writes `level = "paced"` under `[harness.auto_redeem.codex]` when on and `"rescue"` when off, idle compaction starts at `100k`, turning it off writes `off`, and turning it back on writes `100k` ([set up your machine](./setup.md#while-youre-away)).

### Auto-redeem

The `[harness]` section configures RimZ's automated actions around agents and is not where a provider CLI is chosen (that is the `harness:` profile key or `--harness`).

```toml
[harness.auto_redeem]
level = "rescue"
min_gain = "72h"
spend_order = "credits_first"

[harness.auto_redeem.codex]
level = "paced"
```

Codex and Claude plans grant reset credits (Claude calls them limit resets) that refill a spent usage window on the spot, and they expire. `level` sets how far RimZ goes in spending them for you, by the [rules in loops](./loops.md#auto-redeem) that the assist record names afterwards. It does not wait for an agent to park.

- **`rescue` (default) spends a credit only within thirty minutes of its expiry,** because the capacity is already paid for. The rescue runs at every level and covers every Codex and Claude account you declared, not only the ones this room uses.
- **`gain` also refills an in-use account's spent subscription window** when its natural reset is at least `min_gain` away, since that is how much blocked time the credit recovers.
- **`paced` also spreads credits that expire together** over the week, so each lands on a window with room to use it. A Claude credit leaves the window's reset where it was, so Claude has nothing to pace and runs `paced` as `gain`.

The table's keys are defaults for every provider. A subtable named for a provider, such as `[harness.auto_redeem.codex]`, sets only the keys that differ for it. Auto-redeem serves Codex and Claude: room entry warns about a subtable for any other provider, and the room runs without it. It also warns when `[harness.auto_redeem.claude]` sets `level = "paced"`, which runs as `gain`.

`min_gain` takes a positive duration (`s`, `m`, `h`, or `d`) and defaults to `72h`. Lower it to redeem into a window that would block for less than three days.

`spend_order` chooses which paid-for capacity comes next after the subscription: `credits_first` (default) uses available paid credit before a banked reset; `resets_first` prefers a reset when the redemption rules allow it, then paid credit. Expiry rescue runs under either order.

The `[resume]` keys `auto_redeem`, `auto_redeem_min_gain`, and `spend_order` have no effect: room entry warns about each, and `rimz config set` refuses each, naming the key under `[harness.auto_redeem]` that replaces it.

### Dollar budgets

```toml
[harness]
budget = "50/day"
turn_budget = "3"

[accounts.budget]
claude = "100/day"
codex = "100/day"
```

`harness.turn_budget` caps every agent turn in the room. It takes a plain dollar amount such as `"3"` or `"$2.50"`, and each new prompt starts a fresh turn baseline. `harness.budget` caps a room's whole fleet for one day. An `[accounts.budget]` entry accepts `/day` or `/month` and caps `default` and its shared accounts together, with a separate cap of the same size for each standalone account, shared by every room signed in to them. A named account's own `budget` overrides the kind entry and requires `history = "standalone"` (a Grok account is always standalone); shared spend cannot be capped separately.

A daily cap runs from local midnight in your [`timezone`](#sidebar-rendering) and must carry the `/day` suffix; a bare amount is refused with the form to use. A monthly account cap runs from 00:00 UTC on the 1st and counts API-key billing only: a pool containing any subscription account is never parked by it, while a cold account cache does not disable it. An account entry also needs a provider that publishes a complete dollar history, which [five of them do](./budget.md#cap-the-room-and-the-account) today. A subscription quota bar or a partial estimate does not qualify, so `rimz config set`, strict config loading, and launches of an ineligible kind such as Antigravity refuse and name the key to remove. Room start warns instead. `rimz budget --account KIND` checks only the targeted kind; fleet reports omit ineligible kinds and warn on stderr about each key to remove without blocking adjustments. Ineligible kinds still take per-agent and room caps, just not account caps. None of these keys runs a command, so none of them enters a project trust item.

The cap keys supply standing defaults. `rimz budget 50/day` can also arm a room cap without touching config, and `rimz budget --account claude 100/day` or `300/month` can arm an account pool. `rimz budget off` lifts the room cap; add `--account claude` to lift that pool's cap. The command shows `harness.turn_budget` read-only, so change that standing per-turn cap with `rimz config set harness.turn_budget 3` or delete the key. The cap model (the [four scopes](./budget.md#one-model-four-scopes), what a park does, and what resumes it) is the [budgets guide](./budget.md).

### Auto-compaction ceiling

Claude and Codex compact automatically when a conversation reaches their native ceiling, and RimZ enforces the ceiling itself on Antigravity, Pi, and Grok by compacting the busy agent at once: on Antigravity it steers `/compact <continue>` into the open turn, and on Pi and Grok it interrupts the turn, types the compact command, and sends the continue once the compaction ends. `auto_compact` sets the ceiling RimZ applies to profiles whose chain and harness base set no `auto-compact`:

```toml
[harness]
auto_compact = "272k"
```

When unset, the built-in default is `272k` on every enforced provider, whether the provider (Claude and Codex) or RimZ enforces it. Setting an explicit token count from `100k` through `1M` inclusive (`"272k"`, `"272000"`, or `"1m"`, never a percentage) applies that count instead. Set it to `"off"` to apply no machine ceiling and leave the provider's default alone. It applies to home, pack, and granted repository Markdown definitions on enforced providers; other providers and bare-kind launches such as `rimz agents claude` or `rimz agents antigravity` get no injected ceiling. Switching a profile with `--harness` onto another enforced kind applies the unset default for that final kind, and switching onto a provider with no enforcer silently drops the injected default. A profile's own `auto-compact`, inherited values, its harness base's value, and explicit team role overrides still win, and warn when the final provider has neither a native window nor RimZ enforcement. Claude caps the native window at the model's context window; Codex clamps it to 90%; on a RimZ-enforced provider, RimZ watches the recorded line while a turn is open and enforces it with a 10-minute cool-down after each compaction, withheld if `[resume] auto_continue_text` is blank, a compaction other than the agent's own `rimz agents compact @me` is already queued, a compaction is unprompted, the line is not below the model's window, or the login's usage holds compaction back; when the agent's own compaction waits for its turn end, RimZ compacts it now instead, and when the turn ends or the reading falls below the line just before RimZ presses a key, it types nothing ([provider support](../reference/agent-support.md#auto-compaction-window)). On any model whose window is at or below `258k` (a 200k Claude model, or Codex GPT-5.5 after its 90% clamp), the ceiling sits below the built-in smart threshold, so smart compaction never fires there unless you lower it.

### Smart compaction

```toml
[harness]
smart_compact = "200k"
compact_instruction = "preserve the open questions and exact decisions"
```

`smart_compact` sets one fallback threshold for two moments: a filling turn and a message about to reach a resting agent. It takes an occupied-token count (`"200k"` or `"120000"`) or a percentage of the window (`"70%"`). During a turn, RimZ reminds the agent at the line, and once more if its context climbs 10% past it, to finish and rest if this turn ends its work, or else to write down what is left and compact itself with [`rimz agents compact @me`](../reference/cli/agents.md#compact), which compacts it first when the turn ends and then sends continue if nothing else is waiting. Before a message, including a scheduled loop wait, it compacts the resting agent first. The launch's `auto-compact` ceiling (enforced natively by Claude and Codex, or by RimZ on Antigravity, Pi, and Grok) remains the hard backstop. See [loops → smart compaction](./loops.md#smart-compaction) for what the agent sees.

Left unset, the threshold defaults to `258k`; `"off"` disables the fallback. A profile or team role's [`smart-compact`](../reference/definitions.md#smart-compaction) overrides it: the role wins, then the nearest value in the recipient's profile chain, with an explicit `off` stopping inheritance. Agent and subagent definitions both accept the field; a supervised child uses its launch profile's namespace. `rimz message --smart-compact` overrides the recipient's line for that send, including an `off`, not the mid-turn reminder. Queued messages keep the threshold selected when they were enqueued. The continue after a self-compaction uses the trimmed `[resume] auto_continue_text` (default `continue`) even with `auto_continue = false`; blank text sends no continue and withholds the mid-turn reminder, but not compact-first delivery. While the agent's account shows a spent cap for the agent's model, or a spent 5-hour or weekly usage window that no usable paid extra usage carries, RimZ sends no reminder, and a message that would compact first is delivered at once without the compaction. Unlike [cache pings](#idle-compaction), compaction goes ahead when paid extra usage carries the spent window. An account RimZ has no usage reading for behaves as usual.

For a different threshold on just the work in front of one agent, [`rimz agents tune @coder smart-compact 70%`](../reference/cli/agents.md#tune) overrides its configured chain for the session; `reset` restores it, and an explicit message threshold still wins.

The mid-turn reminder needs a compact command, a live context reading, a compaction signal, a turn-start hook, and a hook that can add context to the agent's turn, which carries the reminder: a post-tool hook, or on Antigravity the hook before each model call, where a Claude model reads the reminder and ignores it. Amp has no compact command; MiniMax and Qoder have no live context reading; Hermes, Kiro, and Muse have no compaction signal; DeepSeek, Kimi, and OMP have no hook context, and neither does an OpenCode session on OpenCode's shared service, whose client discards RimZ's reply. These get no mid-turn reminder: an `auto-compact` ceiling still compacts them where the provider or RimZ enforces one, and you can still compact them with `rimz agents compact` where they have a compact command. `rimz doctor` lists detected kinds that skip, with the reason. Setting `smart-compact` on one of their seats also warns at launch; the fallback alone does not produce that launch warning. Plugins skip it, since a plugin manifest declares no hook context.

When the resolved smart-compaction token line is at or above the launch's effective `auto-compact` token ceiling, launch warns that the provider (or RimZ, on a RimZ-enforced provider such as Antigravity) compacts first. RimZ compares only configured token counts: a percentage on either side, or no effective ceiling, produces no comparison and no assumed provider default.

`compact_instruction` is the summary brief for smart, idle, and hand-off compaction alike; [`rimz agents compact`](../reference/cli/agents.md#compact) uses it too unless you pass an instruction on the command line. Unset, RimZ picks a built-in brief by the agent's seat: a solo agent is asked to preserve decisions, problems, alternatives, exact details, current state, and next steps, while a [team](./teams.md) member's brief points at the board, the stage files, and git by path and section and keeps only what its own window knows plus what is in flight. Set the key to another string to replace both briefs, or to `""` to send the bare command. Only adapters whose native command accepts trailing text receive it on the command: Claude, Grok, Droid, MiniMax, OMP, Qoder, and Hermes do; every other adapter gets its bare command. When an agent compacts itself with `rimz agents compact @me` after the mid-turn reminder, this brief is what the command sends; an instruction the agent appends replaces it on a trailing adapter and makes the command refuse on the others.

### Idle compaction

```toml
[harness]
idle_compact = "100k"
```

An idle agent may get its next prompt after its provider's warm prompt cache has expired, and that prompt then pays to cache the whole conversation again. Idle compaction shrinks the conversation first, while the cache is still warm. `idle_compact` is a token floor: once an agent has sat idle for its provider's prompt-cache lifetime less `prompt_cache_margin`, RimZ compacts it if its occupied context has reached the floor. It defaults to `"100k"`; it takes a token count in digits or `k` (`"50k"`, `"250000"`, `"1000k"`) or `"off"`; an `m` suffix is refused, since an old minute value such as `"25m"` would otherwise read as millions. A profile's or team role's [`idle-compact`](../reference/definitions.md#idle-compaction) sets its own floor, so a cheap reviewer can compact at `50k` while a long-running planner stays at `250k` or `off`.

To change one session without changing its profile, [`rimz agents tune @coder idle-compact 120k`](../reference/cli/agents.md#tune) replaces the configured floor; `reset` restores it.

For Claude seats whose floor is enabled and whose configured lifetime is a finite span exceeding the margin for every sign-in (including unknown sign-in), RimZ switches off Claude's own idle compaction per launch unless your launch settings explicitly choose otherwise; `idle-compact = "off"` leaves Claude's own setting alone, as do children and a lifetime that is `off`, `infinite`, or too short for any sign-in. Configuration changes take effect at the next launch or restart.

| Provider | Default prompt-cache lifetime | Compacts after idle (default margin) |
| --- | --- | --- |
| Claude, every sign-in | 60 minutes | 59 minutes |
| Codex, subscription | 12 hours | 11 hours 59 minutes |
| Codex, API key or unknown sign-in | 30 minutes | 29 minutes |
| Antigravity, every sign-in | off (its cache has no fixed lifetime) | never |
| Other providers, via fallback | off (no lifetime unless set) | never |

Each agent's newest observed cache write wins over settings, even `off` or `infinite`: a five-minute write uses five minutes, a one-hour write uses one hour, and a mixed write uses five minutes because its shorter-lived part expires first. Claude observes main-chain requests and Pi observes its active branch; read-only requests do not change the observation. A write with no retention split falls through to settings. Before an observation, the first match wins: the provider's sign-in setting, its plain setting, its built-in sign-in default, then `fallback` (default `off`). Unknown sign-in skips split settings; Codex uses its shorter default until its account is classified. Providers with no lifetime (including other providers under the default `off` fallback) get no cache pings, no RimZ idle compaction, and no hand-off compaction withdrawal on a cold cache; on the sidebar, their cards stay muted with no countdown for one hour after the last request, then show expired with the re-warm estimate as a display-only cue. `infinite` behaves the same at runtime while silencing keep-warm lifetime warnings in `rimz agents validate`.

Configure lifetimes for your setup, use `off` for a cache with no lifetime RimZ can time, or use `infinite` for a provider cache that never goes cold (its card still shows the assumed expiry after an hour):

```toml
[harness.prompt_cache_ttl]
claude = "5m"
codex = { subscription = "12h", api-key = "30m" }
fallback = "off"
```

Keys name built-in or installed plugin provider kinds, not models or named logins; `fallback` is reserved and cannot name a plugin. Any kind accepts `off`, `infinite`, or a plain duration, or a table with optional `subscription` and `api-key` keys. Those keys classify billing, not named accounts (which may also be named `subscription` or `api-key`). `fallback` takes only `off`, `infinite`, or a plain duration. Unknown kinds, other sub-keys, and invalid durations are refused. `harness.prompt_cache_margin` (default `"1m"`) is how long before a prompt cache expires both cache pings and idle compaction fire; raise it if pings land too late on a slow machine. A margin of 30 seconds or less makes that ping the one sent past the typing hold ([loops](./loops.md)). At load it must be shorter than every finite lifetime resolved from settings, defaults, and the fallback, and than `cache_keepalive_max`; `off` and `infinite` skip that check, and it does not judge an agent's own cache writes. An observed lifetime at or below the margin still shows its card clock but gets no idle compaction or pings.

`harness.cache_keepalive` defaults to `true` and controls waiting-agent and [keep-warm](#keep-warm) cache pings independently of idle compaction. `harness.cache_keepalive_max` (default `"6h"`) stops subsequent pings that would start that long after the agent's last request of its own; the first sleeping ping is always uncapped. The last ping says so, and the agent's next turn of any other kind restarts the clock. The maximum accepts `off`, which keeps pinging for as long as the agent sleeps, or a duration longer than `prompt_cache_margin`. Cache pings never wake a hibernated agent. Nor do they go to an agent whose account shows a spent 5-hour or weekly usage window, or a spent cap for the agent's model, even when paid extra usage would carry the request: the ping would be refused or spend paid usage, and once the window resets a ping still due goes out. An account RimZ has no usage reading for is pinged as usual. The same maximum, or 6h when it is `off`, is how far off a subagent's provider-limit reset may be for its run to be [held to the reset](./subagents.md#deadlines-stopping-and-cleanup) rather than failed, even with `harness.cache_keepalive` off.

Solo agents and team members both qualify, whoever launched them, the user or another agent; `rimz subagents` children need an explicit runtime floor, and provider subagents never qualify. A team member compacts on the same schedule whatever its board says, including after `Done`. The agent needs a bound pane and must be idle rather than working, sleeping with a pending wait, awaiting input, budget-parked, or already compacting. The reflex sends the native command with the seat's [brief](#smart-compaction) at a turn boundary and fires at most once per idle stretch. Once an agent has compacted (by this reflex, by hand, or on its own while resting), neither idle compaction nor keep-warm touches it again until a real prompt arrives. Idle time starts at the last tool event or, without one, the turn start, capped at the completed turn's end. On Claude it starts instead at the provider's own record of the last main-conversation request, read from the transcript, while no newer prompt, tool event or keepalive ping has landed after it. A request the provider refuses for a usage limit does not count. Restarting an idle agent does not restart this clock. An agent found past its cache lifetime is left alone rather than compacted cold. A hibernated agent is woken for compaction shortly before its cache expires, then freezes again after the usual grace. Timing is best-effort: missing hooks, a slow sidebar pass, or early provider eviction can cost a cache write, never correctness. A seat that [keep-warm](#keep-warm) is holding is not compacted until its horizon passes or its stage condition stops holding. Nor is an agent whose account shows a spent cap for its model, or a spent 5-hour or weekly window that no usable paid extra usage carries: the agent compacts once the window resets if it is still due. Unlike the cache pings above, which stop at any spent window, compaction goes ahead when paid extra usage carries the account. An account RimZ has no usage reading for compacts as usual. See [loops → idle compaction](./loops.md#idle-compaction) for the action and its record.

### Keep-warm

An agent you expect to come back to can keep its prompt cache warm while it sits idle. Set machine-wide `harness.keep_warm`, or `keep-warm` on a profile, team, or team role, to a maximum such as `2h`: after each real turn ends, RimZ pings the agent shortly before every cache expiry until that time passes, so your next prompt inside it reads the context from cache. The global default is `off`; nearer settings override it, including explicit `off`.

In a profile Markdown file (such as `~/.rimz/agents/coder.md` or a granted `.rimz/agents/coder.md`):

```markdown
---
description: Keep-warm coding agent.
harness: claude
keep-warm: 1h
---
```

In machine configuration, set the default horizon and choose the shortest cache lifetime to hold:

```toml
[harness]
keep_warm = "2h"
keep_warm_min_ttl = "30m"
```

With keep-warm enabled for a Pi seat and `harness.cache_keepalive` on, RimZ launches Pi with `PI_CACHE_RETENTION=long`, requesting the one-hour Anthropic prompt cache. A team `while` rule with no maximum qualifies when `harness.cache_keepalive_max` supplies one; the current stage and lifetime floor do not change this launch choice. `rimz subagents` children never qualify. The change takes effect on the next launch or restart, not in an already running process.

Your own `PI_CACHE_RETENTION` wins: export it in the environment RimZ starts from, set it in trusted `[[agents]]` `env` or a home definition's `env`, or set it in Pi's `auth.json` credential `env` (which Pi prefers over process env). An export only in your shell rc is not visible to this decision and is overridden after rc when RimZ chooses `long`. Processes Pi starts natively, including in-process subagents and a `pi` started from its shell tool, inherit the choice. On an Anthropic API key they pay the one-hour cache-write premium: about 2× base input price instead of 1.25× for five-minute writes.

A team can add `while` using the [loop `--when` condition grammar](../reference/cli/loop.md#conditions), restricted to `team.stage`, for example `keep-warm: { max: 6h, while: "team.stage!=Done" }`. Global `harness.keep_warm` accepts only a duration or `off` (bare `false` is accepted as an alias for `off`, written as `"off"` by `rimz config set`), never a block. Each role inherits `max` and `while` separately from the team; an unset team `max` falls back to the global value. A role's `off` cancels that field, including the global maximum. A duration is shorthand for `max` alone, so it still inherits the team's `while`; shorthand `off` cancels both. A plain duration does not stop at `Done`. The condition is reread, not latched: reopening the board can restore a hold if the cache is still warm. Before the first stage, or when the board is absent or unreadable, the condition permits the hold. A `while` with no resolved maximum uses `harness.cache_keepalive_max`; with that cap `off`, it holds nothing and validate asks you to set `max`.

A team seat ignores the profile behind it. A solo agent follows its profile's `max` (shorthand or block), inherited from the nearest `extends` parent or harness base, then falls back to `harness.keep_warm`; an explicit `off` wins. A seat without a profile name reads its harness base (`agents/<kind>.md`), then falls back to `harness.keep_warm`. `while` is refused on solo profiles and unstaged teams because they have no board, and other condition keys or undeclared stages are refused at load. See the full [`keep-warm` rules](../reference/definitions.md#keep-warm). A `rimz subagents` child has no configured hold; an explicit runtime tune can give it one. A ping turn does not restart the horizon, and it is not real activity: the card keeps its status, unread mark, and real-work quiet time, team signals and idle stops ignore it, and only the cache clock moves. During a hold on a card with a cache, the [sidebar age](../interface/sidebar.md#the-card) stays green and counts from the latest cache request, pings included; its face fills over an hour and stays full, rather than previewing the horizon's end. A no-cache card shows no pin even during a hold.

When an agent has handed its work off, [`rimz agents tune @coder keep-warm off`](../reference/cli/agents.md#tune) releases its idle cache hold for this session; `reset` restores the configured maximum and condition.

Each ping costs a cache read of the whole context, so a short cache lifetime makes a long horizon expensive. `keep_warm_min_ttl` is the shortest resolved prompt-cache lifetime admitted for any ping, sleeping or keep-warm, `30m` by default: a five-minute lifetime gets no pings and no hold. Set it to `off` to admit shorter lifetimes; they must still exceed the margin. Idle compaction has no lifetime floor. An unresolved lifetime whose fallback is `off` (the default) or `infinite` gets no hold. `harness.cache_keepalive = false` turns every ping off, keep-warm included, and `harness.cache_keepalive_max` (default `6h`) caps keep-warm like any other ping run: a horizon longer than the maximum ends at it, a card with a cache shows the heating clock from the last ping, and `rimz agents validate` names the cap. A horizon counts only while the pings can maintain it: with pings off, a cache that has already gone cold (a missed window is not pinged back), an idle stop pending, a lifetime under the floor or at or below the margin, a budget-parked agent, or one waiting on your answer, a card with a cache shows the ordinary heating clock and idle compaction runs on its normal schedule. A spent usage window stops the pings but not the hold: the card stays held until the unpinged cache goes cold, and idle compaction waits for the window to reset unless usable paid extra usage carries it. `rimz agents validate` judges settings and defaults only, naming each machine Markdown definition or team role whose effective keep-warm policy (including the global default) cannot take effect and the setting to change; an agent's own cache writes can change its lifetime. Trusted repository definitions are checked by `rimz doctor` instead. The pings need a running sidebar, appear in [`rimz stats`](../reference/cli/stats.md) as `holding warm`, and are described in [loops](./loops.md#wake-a-running-agent).

### Hand-off compaction

```toml
[harness]
flip_compact = "180k"
```

`flip_compact` compacts a [team](./teams.md) member at the stage flip that hands its own stage to another role, once its context is at least this full. It takes the same thresholds as `smart_compact`, or `"off"` to disable hand-off compaction. Unset uses the built-in role defaults: `120k` for a role owning `Plan`, `180k` otherwise. A role's own `flip-compact` field overrides the machine setting, including `"off"`, and the built-in defaults.

### Stalled-team nudge

```toml
[harness]
stall_nudge = true
```

`stall_nudge` defaults to `true` and gates the stall nudge suite: automated stall interrupts, silent-subagent parent notices, and stalled-team nudges. When enabled, any running agent whose turn goes quiet past `[agents.attention] stalled_after_secs` (default `900`, 15 minutes) with nothing ongoing gets one automated `STALL_INTERRUPT` key and note telling it to check effects and move long-running commands to `rimz shell -- <cmd>`; a launched [subagent](./subagents.md#deadlines-stopping-and-cleanup) still silent mid-turn 60 seconds past `stalled_after_secs`, or never started or stopped on a turn error nothing will retry at `stalled_after_secs`, sends its parent one `SUBAGENT_STALLED` notice; and an unfinished [team](./teams.md) whose stage raises the sidebar's stuck-stage `!` after `[agents.attention] stage_stalled_after_secs` (default `1200`, 20 minutes) without real member activity or a stage flip gets one `TEAM_STALLED` notice on the first pass carrying that mark. For a stalled team, RimZ addresses the last-active teammate at its next turn boundary, only while everyone is at rest with no armed wait or real message pending. The notice asks it to check the board and stage file and continue, or reach the leader when the user is needed. The leader asks the user. Reading or focusing a card and keep-warm pings do not restart any stall clock.

Set `stall_nudge = false` to keep the stall marks without sending stall interrupts, parent stall notices, or team nudges. Flipping away and back opens a new team visit; re-flipping the same stage does not. Even a failed delivery attempt consumes the visit's nudge. [`rimz stats`](../reference/cli/stats.md) records interrupts under `stall_interrupts`, parent notices under `stall_notices`, and team nudges under `stall_nudges`.

### Garbage collection

```toml
[gc]
auto = true
older_than = "7d"
transcript_retention = "forever"
team_notes_retention = "forever"
tmp_grace = "1d"
tmp_floor_percent = 10
tmp_floor_min = "10GiB"
```

Stale runtime files, orphaned temp files, dead workspace stores, and landed worktrees pile up as rooms come and go. With `auto` on, the default, every open room runs [`rimz gc`](../reference/cli/maintenance.md#sweep-stale-state) once a day, starting five minutes after the room comes up. A manual `rimz gc` sweeps only the current room; `--all` adds every room and shared machine state. One daily helper is elected to run that machine scope, so closed rooms also get cleaned without every open room repeating the machine sweep. Both scopes keep anything dirty, unmerged, held by an agent, pane, armed loop task, team board short of `Done`, or unfinished workflow run, or unproven. Each sweep shows up in `rimz stats --assists`.

Conversation transcripts and final message text stay forever by default, separately from diagnostic logs. Set `gc.transcript_retention` to a positive duration such as `30d` or `12h` to expire their weekly files by the time of the last append. A file can keep its earliest entries up to seven days longer than the setting. `rimz gc` reports both histories together as `transcript`, including their kept bytes; `--older-than` does not override this setting. This is a per-machine setting, not project config. Whole-room deletion (including machine GC of a deleted project), hard reset, and `uninstall --state` or `--all` still remove the history. Files already deleted by an older sweep cannot be recovered by changing retention.

Team boards and notes have their own archive under `~/.rimz/ws/<workspace-dir>/team-notes/`. They also stay forever by default. Set `gc.team_notes_retention` to `forever` or a positive duration with the same grammar to remove whole closed runs after their newest file or directory modification expires. An open board or one fresh entry keeps the whole run; removing a checkout does not remove its notes. `rimz gc` reports kept bytes in `team-notes`, independently of `--older-than`. Soft reset keeps the archive; hard reset, whole-room deletion, and `uninstall --state` or `--all` remove it.

`older_than` is the age past which eligible runtime files and atomic-write temp files go, and it is also what `rimz gc --older-than` defaults to. Runtime snapshot checkpoints have no age sweep. Agent scratch has its own `tmp_grace`: a unit stays while any agent sharing it is live or has not ended, then goes after both its latest end and its latest directory or direct-child modification are past the grace. Both durations take `s`, `m`, `h`, or `d` and must be greater than zero. `tmp_floor_percent` (0 through 100) and `tmp_floor_min` reserve the larger of a capacity percentage and a byte size; `GiB` is binary, `G` is decimal. When space falls below that floor, open rooms trigger [oldest-first pressure eviction](../reference/cli/maintenance.md#automatic-sweeps) of ended agents' scratch across all rooms, without waiting for the grace. Live agents' scratch stays. `rimz doctor` shows the free space and reclaimable units. Setting both floor settings to zero disables pressure eviction. `rimz config set gc.auto false` turns off both automatic deletion paths and leaves ordinary `rimz gc` for you to run by hand.

### Sidebar rendering

Two tables here shape the sidebar: the room-level keys and the timings behind card ranking. Its in-pane keys are [`[keys.sidebar]`](#sidebar-keys). What the sidebar shows is the [sidebar guide](./sidebar.md) and the [interface reference](../interface/sidebar.md); these are the settings behind it. Its colors, glyphs, width, render cadence, card density, and stale-card threshold live in `theme.toml` instead, under [theme → display](./theme.md#display).

```toml
timezone = "America/New_York"

[sidebar]
focus_key = "Alt+p"
zoom_key = "Alt+g"
afk_after_secs = 900
spend_window = "session"
```

`timezone` is an IANA zone for displayed transcript times, wall-clock scheduling, and the `"today"` spend cutoff. Unset or unknown, RimZ uses the system local zone. It is a top-level key, not part of `[sidebar]`.

With `[room] style = "native"`, `focus_key` is the multiplexer chord that focuses the sidebar from any pane and toggles back to the work pane you were last in in that tab. Both backends bind it at session birth, the default is `Alt+p`, and `""` or `off` registers nothing. `zoom_key` toggles fullscreen for the focused work pane; with the sidebar focused it picks that same last work pane first, so the sidebar is never zoomed. Its default is `Alt+g`, and `""` or `off` disables it. Under `style = "rimz"`, use the [room keymap](#room-keymap) instead.

`afk_after_secs` defaults to 900 seconds. On both backends it bounds how long a departed client's sidebar view is retained for reattach and sets the input-idle window before the footer shows `zᶻ idle`, adding `· Nm` after the first minute. tmux reads each client's `client_activity` clock (keys, terminal focus reports while `focus-events` is on, bracketed paste, mouse clicks and drags, and bare mouse motion when a pane app or tmux option enables any-event tracking), while Zellij uses the presence plugin's human-input timestamps (where CLI actions and buttonless mouse motion do not count), so an attached Zellij room can become idle too. With no known input timestamp, an attached room stays active until input supplies one. Both backends show `zᶻ away` on a full detach. The [sidebar guide](./sidebar.md#how-the-column-is-ordered) explains how views follow clients.

`spend_window` decides how far back the token and dollar figures in the sidebar count. `"session"`, the default, counts the current stretch of work: it opens when you prompt any agent after five idle hours and stays open while the work continues. `"24h"` counts a trailing twenty-four hours, and `"today"` counts from calendar midnight in `timezone`. [Per room: the cockpit](./insight.md#per-room-the-cockpit) works each choice through.

```toml
[agents.attention]
active_grace_secs = 180
stalled_after_secs = 900
stage_stalled_after_secs = 1200
no_request_after_secs = 60
tool_repeat_warn_after = 3
tool_repeat_attention_after = 20
inactive_after_secs = 3600
archive_after_secs = 86400
```

`[agents.attention]` moves the boundaries the [ranking](./sidebar.md) draws between cards. `inactive_after_secs` also sets the quiet window for landed groups to fold; `archive_after_secs` sets it for unlanded groups. Both use the latest agent launch or prompt, not cache pings or resume. A live workflow run keeps any group out of the inactive section, including a landed checkout or a group with no agents. So does an open pull request, drafts included, until it merges or closes.

| Key | Default | Boundary it moves |
| --- | --- | --- |
| `active_grace_secs` | `180` | How much silence inside an open working span still counts as active time. |
| `stalled_after_secs` | `900` | When a silent running agent, including native and launched children, escalates to the actionable `!` bucket. The same window covers a launched child given a task whose first turn has not started. A native child silent for three hours leaves its card, so a window of `10800` or more never flags one. |
| `stage_stalled_after_secs` | `1200` | When an unfinished team stage whose members are all idle or done raises `!` on its owner and triggers the [stalled-team nudge](#stalled-team-nudge), measured since the latest member activity or stage start. |
| `no_request_after_secs` | `60` | When a running agent whose turn has sent no request to the model since the prompt escalates to the actionable `?` bucket, reading `sent no request to the model 1m after the prompt; look at its pane`. A tool call, a compaction, or a running subagent since the prompt holds it. Only Claude Code 2.1.300 and later records request starts; every other agent, and a Claude session whose version the sidebar has not read, waits out `stalled_after_secs` instead. |
| `tool_repeat_warn_after` | `3` | Identical direct tool calls in a row before `⟲` appears on the selected or held card's stats line, or under `expanded` density ([the agent lifecycle](./sidebar.md#the-agent-lifecycle)). |
| `tool_repeat_attention_after` | `20` | Identical direct tool calls in a row before that agent escalates to `!` ([the agent lifecycle](./sidebar.md#the-agent-lifecycle)). |
| `inactive_after_secs` | `3600` | How long calm and parked cards stay hot after their last activity, and [process rows](./sidebar.md#process-rows) after their pane's first sighting; busy work does not renew a process row, and a shell an agent exits from keeps that card's band. Asks and failures hold their place while the agent is alive. |
| `archive_after_secs` | `86400` | When calm and parked cards, and process rows on the same clock, sink below hot and warm work. Asks and failures do not archive. |

Keep `archive_after_secs` above `inactive_after_secs`: a lower value is lifted to the first second after the inactive window.

The stuck-stage `!` shows even when [`harness.stall_nudge`](#stalled-team-nudge) is `false`.

### Palette

#### Prompt history

```toml
[palette]
prompt_history = true
```

`[palette] prompt_history` defaults to `true` and records prompts sent from the palette to `~/.rimz/launch-history/prompts.jsonl` so the prompt editor can recall and search earlier tasks. Each line is one JSON object carrying the prompt text, the profile or team name it went to, and the launch time in Unix seconds (`{"at": ..., "text": "...", "to": "..."}`), written at mode `0600` inside `~/.rimz/launch-history/` (mode `0700`). Recording an exact repeat of an earlier prompt moves it to the top with its new target and time instead of adding a line.

Only palette launches that opened an agent or team record a prompt; declined, refused, or failed palette launches and direct CLI launches such as `rimz agents launch --prompt` or `rimz teams launch` record nothing. The file is capped at 200 entries or 2 MiB (oldest dropped first), and a prompt over 64 KiB is not recorded. Prompts stay local on the machine, never enter project config or [off-box error reporting](#off-box-error-reporting), and `rimz uninstall` keeps `launch-history/` unless `--state` is passed.

Run `rimz config set palette.prompt_history false` to turn prompt history off (`rimz config unset palette.prompt_history` restores the default). With `prompt_history = false`, the palette stops reading and writing the file and deletes `prompts.jsonl` the next time it opens. Turning prompt history off does not stop the palette from keeping an unsent New draft in the room's runtime directory (`palette-draft.json`) or recording the last launch (`last-launch.json`), both of which room reset, teardown, and reboot clear.

#### Palette pins

Each `[[palette.pins]]` table stores a pinned launch combination (a profile plus optional launch flags) in file order. Because each pin only names a profile and launch flags, pins live in per-machine `config.toml` and stay outside project trust.

```toml
[[palette.pins]]
profile = "coder"

[[palette.pins]]
profile = "brainstormer"
model = "neon"
effort = "high"
mode = "yolo"
```

| Field | Required | Meaning |
| --- | --- | --- |
| `profile` | yes | Profile name as `rimz agents profiles` lists it. |
| `model` | no | Explicit model override; mutually exclusive with `tier`. |
| `tier` | no | Explicit model tier (`intern`, `junior`, `senior`, or `principal`); mutually exclusive with `model`. |
| `harness` | no | Explicit harness, by any name or alias `--harness` accepts. An unknown harness skips the row. |
| `effort` | no | Explicit effort override. |
| `fast` | no | Explicit fast mode toggle (`true` or `false`). |
| `mode` | no | Explicit permission mode (`ask`, `auto-approve`, or `yolo`). |

Any omitted optional field follows the profile's own default. Edit `[[palette.pins]]` directly in `config.toml` to reorder entries by hand; `rimz config set` and `rimz config unset` refuse `palette` and `palette.pins` because `palette.pins` is an array of tables. A structurally invalid row (such as setting both `model` and `tier`, an empty `profile`, an unknown `harness`, or an invalid field) is skipped while valid rows and the rest of `config.toml` load.

### Room keymap

`[keys]` applies only with `[room] style = "rimz"`, except [`[keys.sidebar]`](#sidebar-keys), which applies under both styles. A room keymap gives you normal-mode chords that work from any pane and across every mode RimZ manages (copy and scroll modes included), a prefix layer, and sticky modes. RimZ bundles four: `rimz` is sidebar-first, and `tmux`, `zellij` and `vim` are RimZ's own tables shaped like that tool's keys, with RimZ's card actions added, so a tmux, Zellij or vim user keeps their habits. The `tmux` and `zellij` tables take that tool's usual prefix (`Ctrl+b`, `Ctrl+g`) as RimZ's by default, so the prefix bindings in your own tmux or Zellij config do not fire in a room. `rimz keys` prints the resolved keys by mode in a terminal, and prefix `?` (or `rimz palette --mode keys`) opens the interactive [Keys tab](../reference/cli/palette.md#keys). The [keymap reference](../reference/keymaps.md) lists every action and every bundled table.

```toml
[room]
style = "rimz"

[keys]
keymap = "tmux"
prefix = "Ctrl+a"

[keys.bind.normal]
"Alt+x" = "card.close"
"Alt+y" = { run = "rimz message @coder 'ready for review'" }
"Alt+t" = "none"

[keys.bind.prefix]
z = "pane.zoom"
```

Every bundled keymap gives the room fixed tabs in normal mode. `Alt+0` shows the `dashboard` tab and reopens it first if you closed it. `Alt+1` through `Alt+9` show terminals 1 to 9: the first press of `Alt+3` opens a tab named `term-3` with a shell at the project root beside the sidebar, and every later press returns to that same shell, idle or running a command, until you close it. A terminal is not an agent: an agent you launch inside one takes over its tab, and the next press opens a fresh shell. [`rimz tab`](../reference/cli/tab.md) is the command behind these keys, plus `rimz tab daemons` (with no default keybinding) for the `rimzd` daemons tab. To jump to sidebar cards by number on those chords instead, bind them back, for example `"Alt+3" = "card.slot.3"` under `[keys.bind.normal]`.

The `rimz` keymap also puts its most frequent actions on single Alt chords, so they skip the prefix: `Alt+P` opens the command palette and `Alt+/` the card palette, `Alt+z` zooms the pane, `Alt+x` closes the card of the pane you pressed it in, `Alt+X` closes the tab of the pane you pressed it in with every card in it, and `Alt+T` reopens the last closed agent, beside `Alt+t` for a new tab. Case matters, so `Alt+p` stays the prefix. The prefix keys for the same actions stay bound, and `Alt+.` and `Alt+d` stay free for your shell and agents.

`keymap` is `rimz`, `tmux`, `zellij` or `vim`, and defaults to `rimz`. Each keymap has its own default prefix: `Alt+p` for `rimz`, `Ctrl+b` for `tmux`, `Ctrl+g` for `zellij`, and `Alt+w` for `vim` (not vim's `Ctrl+w`, which would capture delete-word in every pane). An unset `prefix` takes that default; a set one moves every prefix entry of whichever keymap you pick. User tables under `keys.bind` (`normal`, `prefix`, `pane`, `tab`, `resize`, `move`) override the bundled keys; `"none"` removes a binding. The configured prefix is applied last, so it wins even over an override on the same chord.

Pane, tab, resize and move modes are sticky for motions: a focus, swap, resize, tab or card step stays in the mode, and any other action returns to normal. Prefix mode runs one action and returns. Each keymap also picks a scrollback flavour: `rimz` and `vim` use vi keys, while `tmux` and `zellij` keep the multiplexer's own copy and scroll keys. Every resolved normal-mode chord (the prefix included) wins in copy and scroll modes and fills unbound keys in sticky modes; set a colliding normal key to `"none"` in `[keys.bind.normal]` to give it back to scrollback ([keymap reference](../reference/keymaps.md#scrollback)).

A key is one ASCII graphic character or one of `Left`, `Right`, `Up`, `Down`, optionally modified with `Alt` or `Ctrl`, or the bare named key `Esc` or `Enter`. Case matters: `Alt+J` and `Alt+j` are different, while `Ctrl+B` means `Ctrl+b`, since a terminal sends both as one byte. `meta`/`m` alias `Alt`, `control`/`c` alias `Ctrl`, and `-` can replace `+`. `Space` and combined modifiers are not supported. Every normal-mode key, including the prefix, needs a modifier so it cannot swallow ordinary typing in an agent's pane, and the prefix cannot be an arrow.

Ctrl chords that alias Enter, Esc, Tab, or Backspace are refused in normal and prefix modes, including the configured prefix. `rimz config set` refuses an invalid prefix or an unknown keymap rather than saving it.

A value is a named action, `"none"`, or `{ run = "rimz ..." }`. Commands use shell-style quoting to split arguments, not shell evaluation: pipes, substitutions, and redirects are literal arguments. The first word must be `rimz`; RimZ uses its own binary when running the binding. Invalid bindings warn with their dotted path and are ignored individually, leaving the rest of the file and keymap intact. An invalid prefix warns and uses the keymap's default; an invalid keymap name warns and uses `rimz`.

On tmux, reload removes the previous keymap's root and copy-mode bindings before installing the new one. RimZ style uses its own prefix, pane, tab, resize, and move tables, binds its normal-mode chords into `copy-mode` and `copy-mode-vi` so they win over copy-mode keys, and sets vi copy mode under a `vi` keymap; switching to native unbinds RimZ's copy-table keys and restores the prior copy-mode key style (switching to a `native` keymap restores the key style too). Unrelated root and copy-mode bindings and your tmux prefix table remain, but a user or stock binding overwritten by a RimZ chord needs a server restart to return. When your global tmux `prefix` or `prefix2` equals a key RimZ binds (`Ctrl+b` under the `tmux` keymap), RimZ turns that option off so the key reaches RimZ, and restores it once no RimZ key collides ([your tmux prefix](../reference/keymaps.md#your-tmux-prefix)); `Ctrl+b Ctrl+b` then sends a literal `Ctrl+b` to the pane, or nothing while the pane is in copy mode. Keys are server-global, so the most recently applied keymap wins across rooms. User commands run from the pressing room's directory; RimZ supplies the backend, not a verb-specific `--session-name` flag.

On Zellij, native style adds its two chords in normal and locked modes without clearing anything. RimZ style replaces the locked, prefix, pane, tab, resize, move, scroll, enter-search, and search bindings, including your own bindings in those modes, for each attached client, and binds the resolved normal-mode chords across all nine modes (sticky modes keep their own keys, scroll and search modes yield to global chords, and a global chord that does not switch modes returns from scroll or sticky mode to locked before acting). Reload replaces the map without editing `config.kdl`; switching back to native restores Zellij's full stock and user bindings only after you detach and attach again. User commands receive the room's project root and backend, not a verb-specific `--session-name` flag.

Bindings and commands are per-machine only. A project `[keys]` table is ignored, with a notice at room entry and in `rimz doctor`; it cannot install commands even when every repository item is granted. `rimz config set|get` supports `keys.keymap` and `keys.prefix`. Edit `keys.bind`, its mode tables, and `keys.sidebar` in `~/.rimz/config.toml`, not with `rimz config set`.

### Sidebar keys

`[keys.sidebar]` rebinds the keys you press inside the sidebar pane. It applies under both room styles, and like the rest of `[keys]` it is per-machine: a project table is ignored. Each entry maps a key sequence to an in-pane action, or to `"none"` to unbind a default, and overrides the defaults key by key. Changes apply to each sidebar with its next refreshed snapshot, without a restart.

```toml
[keys.sidebar]
"g x" = "move.bottom"            # a sequence: chords separated by spaces
"Ctrl+d" = "move.half_page_down"
"x" = "card.close"               # a second key for an action
"d d" = "none"                   # unbind a default
```

A chord is `[Ctrl+][Alt+]key`, with the room keymap's aliases: `meta`/`m` for `Alt`, `control`/`c` for `Ctrl`, and `-` in place of `+`. No modifier is required. The key is one ASCII graphic character, case-sensitive (`H` differs from `h`) except under `Ctrl`, where `Ctrl+L` means `Ctrl+l` since a terminal sends both as one byte, or one of `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`, `PageDown`, `Enter`, `Esc`, `Tab`, `Space`, or `Backspace`. Ctrl chords that alias Enter, Esc, Tab, or Backspace (`Ctrl+h`, `Ctrl+i`, `Ctrl+j`, `Ctrl+m`, `Ctrl+[`, `Ctrl+{`, `Ctrl+?`, `Ctrl+3`, `Ctrl+8`, case-insensitively) are refused, as in the room keymap.

No bound sequence may be a prefix of another, so `"g" = "move.top"` is refused while `g g` is bound; unbind the other one with `"none"` first. An invalid chord, an unknown action, a prefix conflict, or duplicate spellings of the same sequence warns with its dotted path (`keys.sidebar."g x"`) at room entry, in the sidebar, in the palette's Keys tab, and in `rimz keys`, and is ignored (keeping any shipped default for a colliding sequence) while the rest stays bound. `rimz config set` refuses `keys.sidebar`; edit it in `~/.rimz/config.toml`. Search typing keeps a fixed table that this one cannot rebind.

| action | default |
| --- | --- |
| `move.down` / `move.up` | `j` `Down` / `k` `Up` |
| `move.worktree_down` / `move.worktree_up` | `J` `}` / `K` `{` |
| `move.top` / `move.bottom` | `g g` / `G` |
| `move.screen_top` / `move.screen_middle` / `move.screen_bottom` | `H` / `M` / `L` |
| `move.half_page_down` / `move.half_page_up` | `Ctrl+d` / `Ctrl+u` |
| `move.page_down` / `move.page_up` | `Ctrl+f` `PageDown` / `Ctrl+b` `PageUp` |
| `card.focus` | `Enter` `l` |
| `card.slot.1` .. `card.slot.9` | `1` .. `9` |
| `card.last` | `Tab` |
| `card.close` | `d d` |
| `read.toggle` / `read.all` | `m` / `U` |
| `palette.commands` / `palette.new_agent` / `palette.new_agent_worktree` / `palette.repeat` | `:` / `o` / `O` / `.` |
| `pane.return` | `q` |
| `search.start` / `search.next` / `search.prev` | `/` / `n` / `N` |
| `filter.asks`, `filter.failures`, `filter.unread`, `filter.working`, `filter.paused`, `filter.done`, `filter.sleeping`, `filter.idle` | `f ?`, `f !`, `f u`, `f w`, `f p`, `f d`, `f z`, `f i` |
| `filter.needs_you` / `filter.clear` | `f n` / `F` |
| `fold.toggle` / `fold.open_all` / `fold.close_all` / `fold.inactive` | `z a` / `z R` / `z M` / `z i` |
| `width.narrower` / `width.wider` / `width.reset` | `<` / `>` / `=` |
| `view.redraw` / `view.reload` / `view.cancel` | `Ctrl+l` / `R` / `Esc` |
| `help` | `?` |
| `dashboard.prev` / `dashboard.next` | `Left` / `Right` |

tmux's default prefix swallows `Ctrl+b` before the sidebar sees it, which is why `PageUp` rides alongside it in the default.

### Multiplexer room options

RimZ applies room-scoped multiplexer settings when it creates or reattaches a session, so the room behaves the way agents need without your editing the global Zellij or tmux config. `rimz reload` also re-applies options to live tmux sessions and their current windows, and sends Zellij's live options through its presence plugin. Before tmux 3.7, a `history_limit` change affects only new panes, not existing panes' scrollback. Reload names settings waiting for the next room start or attach. These tables are the only ones this page does not list in full: `rimz config init --print` gives every key with its default, and the per-backend mapping is in [multiplexers.md](../internals/multiplexers.md).

```toml
[room]
style = "native"             # native or rimz

[mux]
default = "tmux"
status_bar = "on"             # on, compact, or off; omit to follow the room style

[zellij]
pane_frames = true            # an optional override; unset, your config.kdl wins

[tmux]
pane_border_status = "top"    # default; "bottom", "off", or "inherit"
```

`[mux] default` picks the backend, consulted after an explicit `--mux <name>`, its `--zellij` and `--tmux` shorthands, and the check for a Zellij or tmux you are already inside. Left unset, RimZ takes tmux when both are installed. If the configured backend is not installed, RimZ skips the setting and auto-detects an installed backend; room start warns. An already-open room keeps its backend until it is reset.

`[room] style` defaults to `"native"`, keeping your multiplexer navigation and RimZ's two room chords. Choose `"rimz"` for sidebar-first navigation. An omitted `[mux] status_bar` resolves to `"on"` under `native` and `"off"` under `rimz`; an explicit value always wins. These settings are per-machine, not project configuration.

`[mux] status_bar` selects the room's status bar. On tmux, `"on"` leaves your bar alone, `"compact"` keeps a clickable strip of up to 21 tabs around the current window, and `"off"` hides it. Changes apply on start, attach, or `rimz reload`. See [large rooms](./multiplexer.md#large-rooms) for the compact bar's trade-offs.

On Zellij, `"on"` and `"compact"` both keep Zellij's one-row compact bar, and `"off"` omits it. A change reaches tabs RimZ opens at once and the rest of the room at its next birth; `rimz reload` names the pending change without changing existing bars. See [large rooms](./multiplexer.md#large-rooms) for what the Zellij bar shows and when a change applies.

The two backends differ in what an unset key means.

`[zellij]` asserts four keys in every room, whatever you set them to. Their defaults are what make the room work, and changing one asserts your value instead.

| Key | Default | Why RimZ sets it |
| --- | --- | --- |
| `mouse_click_through` | `true` | One click on a card jumps to that agent. |
| `focus_follows_mouse` | `false` | Keeps that click reaching the renderer. |
| `session_serialization` | `false` | RimZ owns rebirth; a resurrected Zellij room comes back with dead panes. |
| `disable_session_metadata` | `true` | Stops Zellij's per-second metadata and `ps` loop. |

Every other key, `pane_frames` and `copy_clipboard` among them, is asserted only when you set it and otherwise falls through to your `~/.config/zellij/config.kdl` at room birth. Six behaviours have no `[zellij]` key: the room starts in locked mode, a directionless new pane splits the focused pane rather than the largest one, swap layouts are off, resizing stacks panes rather than shrinking them, every view carries RimZ's own layout in place of Zellij's built-in tab and status bars (with a one-row compact bar unless `[mux] status_bar = "off"`), and the sidebar pane is always borderless so its hit-testing stays stable whatever `pane_frames` says.

A session value here overrides `config.kdl` absolutely. Most changes apply on the next `rimz start` or reattach; start-only settings and removal of optional keys wait for a new room. Client settings apply per attach, but `mouse_mode = true` cannot override `mouse_mode false` in `config.kdl`. See [change what the room asserts](./multiplexer.md#change-what-the-room-asserts) for the start-only keys and how to apply changes.

`[tmux]` carries a RimZ default for every key except `pane_border_lines`, so other unset keys mean RimZ's value rather than yours. Changed window settings reach every open window on open, reattach, or `rimz reload`; open or reattach also refreshes defaults for future windows. `pane_border_status` accepts `"top"` (the default), `"bottom"`, `"off"`, or `"inherit"`. RimZ owns the border format in the first three modes: the sidebar has a plain border line, an agent reads its RimZ title, and other panes read their current command, with one space on either side of each label. `off` hides that row. `inherit` restores your border status and format where RimZ previously wrote them and leaves unmarked values alone, including in stacks; a tmux theme without pane titles will not label collapsed members. Removing `pane_border_lines` restores its inheritance from `~/.tmux.conf` or tmux's defaults. Clipboard and rich-key handling include server-scoped options because tmux has no per-session form for those.

Three tmux behaviours are not keys either: window titles (`set-titles` with the `set-titles-string` that carries a pane's title to the tab), and the server `terminal-features` entries for synchronized output and for hyperlinks. Two more are governed by `extended_keys` rather than standing alone: the `extkeys` terminal feature, which RimZ unsets when you turn the key off, and the three root key bindings for Shift+Enter, Alt+Enter, and RimZ's own `User240` signal, which it stops writing.

To configure your own Zellij or tmux, the theme, truecolor, copy-mode, and keybindings RimZ leaves to you and the sessions you run outside the room, see the [Zellij](./multiplexer.md#zellij) and [tmux](./multiplexer.md#tmux) baselines.

### Accounts

```toml
[accounts.claude.work]
home = "/home/you/.claude-work"

[accounts.codex.personal]
history = "standalone"

[accounts.use]
codex = "personal"

[accounts.budget]
claude = "100/day"

[accounts.usage_limit_usd]
claude = 50.0
codex = 25.0

[accounts.capacity.codex]
team_standard = { units = 160, until = "2026-12-31" }

[accounts.capacity.antigravity]
ultra = { units = 500 }
```

`[accounts.<kind>.<name>]` declares a named Claude, Codex, Pi, Antigravity, or Grok account: a separate provider home that a room launches that provider's agents into. `home` is optional, and an empty table places the home under `~/.rimz/accounts/<kind>/<name>`. `history` is `shared` unless you write `standalone`, except for Grok, where every named account is always standalone because sessions share `agent-host/` with live daemon state: a shared account keeps its credentials and per-account state in its home and shares sessions, transcripts, and settings with the provider's own home (by symlinks for Claude, Codex, and Pi, or by bubblewrap login-file binds over `~/.gemini/antigravity-cli` for Antigravity), while a standalone account keeps its own sessions and history (linking settings and configured packages for Claude, Codex, Pi, and Grok, or mounting its own directory for Antigravity). An optional `label` changes only the dashboard title's account suffix, never the account's name or selection; labels may repeat ([label rules](../reference/cli/accounts.md#kinds-names-and-homes)). `default` is reserved for the provider's own home and is never declared or labelled. `rimz accounts add` writes these entries for you, and [provider accounts](./accounts.md) walks the whole flow.

Two limits apply to the path. Two accounts of the same provider cannot share a home, and a `home` cannot contain `,` or end in a directory named `projects`, because provider home lists split on commas and Claude reads `projects` as its transcript folder.

`[accounts.use]` selects the machine default for new rooms and existing rooms following it. Each key names a provider and each value names a declared account or `default`, the provider's own home. Room pins and granted project account items take precedence. It coexists with the account declarations; a provider name directly under `[accounts]` is not a selection in the machine file. Names are checked when a room resolves that provider's account, not when the file loads, so you can still repair a missing declaration. Prefer `rimz accounts use --global`, which checks a named account's home and hooks before changing the default.

A project supplies live defaults in `.rimz/config.toml` with `[accounts]` entries such as `claude = "work"`. Each provider key is its own `account:<kind>` trust item, so a held selection refuses launches for that provider when it follows defaults until you run `rimz trust grant account:<kind>` without blocking other providers. `rimz start --account` or `rimz accounts use` pins a provider instead; `rimz accounts use --reset` removes one provider's pin or every pin in the room. The [accounts guide](./accounts.md#start-a-room-on-an-account) explains precedence and per-provider refusals.

`budget` is the enforced day or month cap from [dollar budgets](#dollar-budgets), and an entry for a provider that cannot supply real account spend refuses that provider's launches rather than quietly doing nothing. Room start warns instead. `usage_limit_usd` is a different key with no such gate: it is display-only, so any kind is valid here. Its ceiling scales the provider dashboard's `ex`/`api` bar when the provider reports neither a real cap of its own nor unlimited credit, while the provider keeps enforcing actual spend and the agents keep running. A counting `/month` budget replaces that ceiling on an API row, using UTC-calendar-month spend instead of 30-local-day spend; a `/day` cap leaves it unchanged. The account figures RimZ shows are read locally, read-only, and best-effort; `RIMZ_OAUTH_USAGE_OFFLINE=1` turns off the live fetches for one process tree without touching transcript-derived totals or any credential file.

`[accounts.capacity.<kind>]` overrides a plan's weekly capacity reported in `rimz accounts --json` (for example during a temporary promo multiplier or to size a 5x Google AI Ultra account on Antigravity). It lives in machine config only, is never read from project config or hashed for trust, and is purely observational: no launch, routing, default switch, or score reads it. Each key names a `plan_key` from that provider's built-in capacity table; `units` is a positive integer replacing the built-in weekly capacity in that provider's unit while active, and optional `until` is a calendar date (`YYYY-MM-DD`, quoted string or bare TOML date) active through the end of that day in your configured `timezone`, after which the built-in value applies without warning. An invalid entry never fails `config.toml` or changes which account runs: RimZ ignores the entry and warns at room entry and on `rimz accounts` stderr, while `rimz config set` refuses invalid entries at write time.

### Web access

```toml
[web]
enabled = true
port = 8200
share_port = 8201
interface = "127.0.0.1"
base_url = "https://devbox.example/rimz"
share_base_url = "https://watch.example/rimz"
# auth_header = "X-Authentik-Username"
# auth_users = ["alice"]
# trusted_proxies = ["172.18.0.0/16"]
font = "JetBrainsMono Nerd Font Mono"
# font_source = "/path/to/font.woff2"
style_client = true
```

`enabled` defaults to true and gates `rimz web open`, `share`, `start`, `restart`, and `rimz remote connect --web`. While enabled, a normal `rimz start` makes a best-effort start of the shared daemon that every Zellij and tmux room on the machine uses; a missing or pre-1.7.5 ttyd, or an occupied port, warns without blocking the room. With `enabled = false`, those gated commands fail before any room or daemon changes and tell you to change the config on the machine serving the room. An already-running daemon stays up until `rimz web stop`; `status`, `stop`, and all `token` operations, including revocation, remain usable while disabled. Install ttyd 1.7.5 or newer with `brew install ttyd` or an apt source carrying a current package.

`interface` is the public bind address for both daemons. `port` (8200) is the writable sign-in gate, and `share_port` (8201) is the read-only broadcast daemon, which takes no login at all. `base_url` is the URL prefix RimZ prints for `rimz web open` and `rimz web url`, and `share_base_url` the one it prints for `rimz web share`.

Three fields apply to the writable daemon alone. Its gate normally checks [named sign-in tokens](./web.md#serve-a-local-room). A non-empty `auth_header` instead hands sign-in to a proxy-injected header. `auth_users` narrows that header to an exact-match list of your identity provider's canonical usernames; both the configured entries and the incoming header value are trimmed before comparison, and the match is case-sensitive. It requires `auth_header`. `trusted_proxies` takes bare IPs or IPv4 and IPv6 CIDRs allowed to reach the gate besides loopback. An empty list accepts any peer in token mode but only loopback in trusted-header mode.

`style_client` passes the active theme and the `font` family to both browser terminals. Turning it off does not take you back to ttyd's stock page: RimZ still generates the browser page, which is what maps a `?room=` link to the right room. The built-in `JetBrainsMono Nerd Font Mono` and `CaskaydiaCove Nerd Font Mono` families download and cache verified regular and bold faces on their own; `font_source` instead names one local font file or HTTPS font URL, and an unrecognized `font` with no source passes through for the browser to resolve.

No field here runs a command, so the section stays outside project trust. The commands are in the [web guide](./web.md) and the [web reference](../reference/cli/web.md).

### Remote control

```toml
[remote_control]
claude = false
codex = false
```

These two switches opt the machine into the host each provider's official mobile app talks to: with a host up, a remotely reachable agent's ask pushes to your phone and you answer it in that app ([remote → answer asks from your phone](./remote.md#answer-asks-from-your-phone)). Both default to false. Claude's host runs in the `rimzd` daemons tab; Codex's toggle keeps its daemon up for sessions started from the phone or outside RimZ. Codex agents RimZ launches run embedded (`--no-daemon`) and do not appear in the app.

Set either one with `rimz config set`, not by editing the file, because `set` also applies the change to the rooms already running. `rimz config set remote_control.claude true` adds `claude remote-control` to every running room's `rimzd` tab at once when `claude` is on `PATH`, and `false` closes those host panes ([background-view repair](../internals/rimzd.md#repair) covers how RimZ opens or closes `rimzd`). `rimz config set remote_control.codex true` starts the Codex daemon at once and `false` stops it. Either way the running sidebars wake so the provider dashboard's flag follows the file.

A hand edit does not reach a running room the same way. A Claude host catches up on the background view's next repair pass, within about thirty seconds. A Codex edit only changes what the next room start decides, so a daemon already running keeps running.

A `codex` CLI on `PATH` adds its per-session app-server broker whatever this toggle says. When an enabled host is installed but misconfigured, such as an incompatible Claude version, room start warns and runs that host off for this run without asking or editing the file. The dashboard shows a muted `rc off`, and `rimz doctor` keeps the warning and fixes visible. When the host's account is unavailable, the remote-control warning points at the account warning instead of repeating it. Re-entering a live room warns without changing its applied policy. An enabled host whose agent is not installed at all is skipped, and `rimz doctor` reports the install fix. The live Claude enable command still refuses a blocked host. The security boundary is in [security.md](./security.md).

### Remote connect paste

```toml
[remote]
paste = true
paste_max = "1GiB"
```

These settings live on the machine you run `rimz remote connect` from, not on the host. With `paste` on, a supervised attach relays your keystrokes to `ssh` through RimZ ([what crosses the link](./remote.md#what-crosses-the-link)); `paste = false` leaves `ssh` reading the terminal itself. `paste_max` caps the total size of one upload and takes the same sizes as `gc.tmp_floor_min`; `GiB` is binary, `G` decimal. Each `rimz remote connect` reads both once at its start. An invalid `paste_max` makes `config.toml` unreadable, which [falls back to defaults](#when-a-file-is-broken) with a warning for room entry and `rimz remote connect` and refuses launches.

### Dashboard and daemons tabs

RimZ owns two background tabs with fixed panes:

- `dashboard` leads the tab order and holds the sidebar beside one live stats pane (`rimz stats --refresh --hold`). Its range and reload keys work normally, while the hint omits quit and `q` and `Ctrl-C` are ignored. Press `Alt+0` or run [`rimz tab dashboard`](../reference/cli/tab.md) to show it or reopen it after closing it.
- `rimzd` opens after the tabs that exist when it opens, so tabs you open later follow it. It holds the sidebar beside any scheduled room daemons (the Codex app-server broker and Claude remote-control host), tiled side by side. It exists only while at least one room daemon is scheduled; run [`rimz tab daemons`](../reference/cli/tab.md) to show it ([background-view repair](../internals/rimzd.md#repair)).

There is no `[daemon]` or `[[daemon.pane]]` configuration table. A leftover `[daemon]` section in `~/.rimz/config.toml` triggers the generic unknown-key warning and is ignored; run `rimz setup` to remove it cleanly.

### Agent start limits

Automated work should not fill every session slot or start a burst of agents while the machine is busy. The machine-only `[throttle]` table in `~/.rimz/config.toml` is the start throttle: it gates automated launches across rooms ([workflow](./workflows.md) `agent` and `team` steps, agent-started launches and subagents, loop-fired launches, and launches from workflow `shell` step commands) before creating a worktree, pane, run record, or agent launch record. Workflow steps hold durably on their run record; other automated starts wait up to `wait-timeout` on capacity holds (reporting hold changes on stderr) and fail naming the last hold at the bound, while an oversized cap or an unreadable pressure, memory, or free-disk source fails immediately (an unreadable open-agent count or stagger stamp waits as a `limit check` hold). Human-typed fresh launches bypass the start throttle. Relaunches (resume, restart, molt, fork), command-only layouts, re-issued launches that only reconcile a live cohort, and verify retries bypass the gate. These are example limits, not defaults:

```toml
[throttle]
max-parallel-agents = 128
max-parallel-automation = 32
stagger = "30s"
min-memory = "1GB"
```

| Key | Default | What it does |
| --- | --- | --- |
| `max-parallel-agents` | unset | Positive integer. Holds an automated launch while this many agents are open on the machine, yours included. |
| `max-parallel-automation` | unset | Positive integer. Holds an automated launch carrying the automation stamp while this many agents started by loop tasks or workflows (their RimZ-launched children and peers included) are open. |
| `stagger` | unset | Positive `s`/`m`/`h` duration. Minimum gap between the automated starts it lets through, measured from each start. |
| `cpu-pressure`, `io-pressure`, `memory-pressure` | unset | Percent from `1` to `100`. Holds an automated launch when either the 10-second or 60-second Linux pressure-stall average reaches it. |
| `min-memory` | unset | Positive size such as `8GB`. Holds an automated launch while available memory is below it. |
| `min-disk` | unset | Positive size such as `20GB`. Holds an automated launch while free disk at the launch checkout is below it. |
| `wait-timeout` | `4m` | Positive `s`/`m`/`h` duration, at most `9m`, bounding how long a held start waits across start-gate retries before failing with the last hold. |

Idle, waiting, paused, hibernated, compacting, and live agents whose last turn errored count as open; ended or dead agents, failed launches, and provider-built-in subagents do not. A launch must fit its whole agent layout under every applicable cap, counting automated starts already let through but not yet launched. A launch whose layout is larger than an applicable cap fails immediately with the key and the fix instead of waiting. Workflow agent and team steps wait whether you or a loop task started the run. A workflow run started with `rimz workflow run --skip-capacity` launches its steps past these holds, counts afterwards, and counts as automated.

Automated launches also start one at a time across the machine: each holds the start turn until the provider reports the agent, or for `10s`. This start turn is independent of `stagger`. A `--skip-capacity` workflow step passes the start turn, caps, machine stagger, and resource limits, and restarts machine stagger. Set a key with `rimz config set throttle.stagger 30s`; remove it to disable that limit. A project `[throttle]` warns and is ignored, with the skipped setting retained for the sidebar and `rimz doctor`.

A `~/.rimz/config.toml` that still sets `check` or `check-timeout` under `[throttle]` is refused with a message naming the keys: delete them, because `[middleware] launch` replaces the capacity check ([what set refuses](../reference/cli/config.md#what-set-refuses)). A held workflow step and its reason show in [`rimz workflow show`](../reference/cli/workflow.md#workflow-show).

### Launch middleware

Static config and definitions set defaults per profile and per room, while launch middleware lets you run local JavaScript over each fresh agent seat before RimZ opens a pane: inspect the resolved plan and cached account readiness, switch an account or model, hold a launch until capacity returns, or reject a launch with a message and fixes.

The machine-only `[middleware]` table in `~/.rimz/config.toml` declares an ordered list of file stems, where each `<stem>` loads `~/.rimz/middleware/<stem>.js` as an ES module whose default export takes `(req, ctx, next)` and returns a plan from `next`, `reject(...)`, or `hold(...)`:

```js
// ~/.rimz/middleware/prefer-work.js
export default function (req, ctx, next) {
  const plan = next(req)
  if (plan.kind === 'claude' && plan.ready === 'no' && plan.account === 'default') {
    const fallback = attempt(() => next({ ...req, account: 'work' }))
    if (fallback.plan && fallback.plan.ready === 'yes') {
      return note(fallback.plan, 'switched to work account')
    }
  }
  return plan
}
```

Enable it in `~/.rimz/config.toml` (entries run outermost first):

```toml
[middleware]
launch = ["prefer-work"]
```

| Key | Default | What it does |
| --- | --- | --- |
| `launch` | `[]` | Ordered list of non-empty file stems (`~/.rimz/middleware/<stem>.js`) containing no `/`, `\`, or NUL byte and not `.` or `..`. Absent table, absent key, or `[]` leaves the chain empty and loads no files. |

Set or clear the list with `rimz config set middleware.launch '["prefer-work"]'` and `rimz config set middleware.launch '[]'`, and inspect it with `rimz config get middleware.launch`. Room entry and `rimz doctor` run the same loader on every listed stem and warn on any missing or broken file before a launch hits it (`rimz doctor` reports each check under `MACHINE CONFIG`, and room entry still opens while listing the enabled chain in each warning). To disable middleware again, clear `middleware.launch` to `[]` (or remove the stem from the list); leaving the `.js` file on disk does nothing once unlisted.

A non-list value, a non-string, empty, separator- or NUL-containing, or `.`/`..` entry, or any key under `[middleware]` other than `launch` and `data` makes `config.toml` unreadable and refuses launches and strict config reads with the key and file. A project `[middleware]` table in `.rimz/config.toml` warns as a machine-only key and is ignored.

Middleware runs synchronously inside each launch, so it cannot wait on a billing API or a slow CLI. A cron line could write that answer to a file ahead of time, but nothing would tell you when the file went stale or the command started failing. A data source is that cron line with RimZ keeping the time: declare a command, and RimZ runs it on its own schedule and caches its JSON output for middleware to read, recording when it last succeeded and why it last failed.

```toml
[middleware.data.billing]
command = ["my-billing-probe", "--json"]   # argv, no shell; a pipeline is ["sh", "-c", "..."]
every = "5m"                               # how often it runs, 10s to 24h
timeout = "10s"                            # longest run before RimZ kills it, 1s to 1m
```

Each refresh runs the argv directly from your home directory with stdin from `/dev/null`, kills the command's process group when it outlives `timeout` or prints more than 256 KiB, and stores stdout, parsed as one JSON value, in `~/.rimz/cache/middleware-data/<name>.json`. A failed run (a non-zero exit, a timeout, or output that is not JSON) keeps the last good value and records the error beside it, so middleware can judge the data's age instead of losing it. Open rooms check for due sources at most every 10 seconds and start a background `rimz middleware refresh`, and the loop timer's tick starts one with no room open. Run `rimz middleware refresh` to refresh due sources at once, or add `--force` to run them whether due or not. Middleware reads a source as `ctx.data.<name>`, an object holding the cached `value`, when it was read (`readAt`), its age in milliseconds at `ctx.now` (`ageMs`), and the last `error`, without running the command ([context object](../reference/middleware.md#context-object)). `rimz doctor` lists each source with its last read under `MACHINE CONFIG` and warns when one has never run, when its last refresh failed, or when no room is open and the loop timer is not active.

`rimz config set` refuses `middleware.data` keys and names the file, so edit the `[middleware.data.<name>]` tables in `~/.rimz/config.toml` directly; a malformed row makes `config.toml` unreadable, as a malformed `launch` list does. To remove a source, delete its table: RimZ stops refreshing it and leaves `~/.rimz/cache/middleware-data/<name>.json` for you to delete.

| Key | Default | What it does |
| --- | --- | --- |
| `data.<name>.command` | required | Argv array whose first entry names a program, run without a shell. `<name>` starts with a lowercase letter and uses lowercase letters, digits, `_`, and `-`, at most 64 bytes. |
| `data.<name>.every` | `5m` | How often the source runs, from `10s` to `24h`. |
| `data.<name>.timeout` | `10s` | Longest run before RimZ kills the command's process group, from `1s` to `1m`. |

The [launch middleware reference](../reference/middleware.md) specifies the full contract: module imports, globals (`attempt`, `reject`, `hold`, `note`, `label`, `limit`, `log`), request, plan, and context fields, composition, purity, engine and label limits, output formats, and data source refresh and cache records.

### Off-box error reporting

```toml
[sentry]
dsn         = "https://examplePublicKey@o0.ingest.sentry.io/0"
environment = "production"
```

This section works only in a RimZ built with the non-default `sentry` feature, which is why the generated template leaves it out. Set a `dsn` and RimZ reports its own warnings and errors, plus the agent rate-limit and overload conditions it observes, to that Sentry project. With no `dsn` reporting stays off and RimZ makes no network calls, and in a build without the feature the block does nothing at all.

`RIMZ_SENTRY_DSN` and `RIMZ_SENTRY_ENVIRONMENT` override the file for one invocation. `environment` defaults by build profile: an installed release reports as `production`, a dev or CI build as `development`. The DSN is per-machine and never goes in committed project config, so a clone never inherits it, and each event carries only low-cardinality tags (workspace, command, build, fault class, and the agent or session when RimZ knows it), with the hostname and personal data withheld. What leaves the box is [security → off-box error reporting](./security.md#off-box-error-reporting).

## Model tiers

A concrete model names what to run; a model tier names the capability the work needs. Set an ordered list once in `~/.rimz/config.toml`, then change that list instead of editing every tiered definition. A concrete `model:` runs exactly as named, whether listed in the table or not; only `tier:` permits routing. See [choosing a model tier](#choosing-a-model-tier) for the four levels and family guidance.

These are the defaults; the generated template leaves them commented:

```toml
[tiers]
routing = "fallback"
principal = ["fable"]
senior = ["opus", "astra"]
junior = ["sol", "sonnet"]
intern = ["luna", "haiku"]
```

List order is preference. A written tier replaces that tier's whole list; `[]` empties it, and unwritten tiers retain their defaults. Entries may name any model, including models you declare under [`[models.<kind>]`](#models) (which own their name for that provider). Claude, Codex, and Antigravity skip models with no known native family; Pi and OpenCode can try them, and an unknown model is refused at launch. Each entry may belong to only one tier; a short name, a full model ID, and a trailing `[...]` variant spelling (such as `opus[1m]`, whose native family is inferred from its base) are distinct entries. Model names resolve at launch through [your model entries and the account catalog](#models). Old per-family tables are refused with the replacement list syntax; effort belongs in definitions or `[models.<kind>]`, not the tier list.

In an agent or subagent Markdown definition, replace `model:` with `tier:`. On Claude or Codex, an optional `harness:` prefers a family rather than pinning it:

```yaml
harness: codex
tier: senior
effort: high
```

On Claude or Codex, tier resolution tries the preferred family's entries first, then the remaining entries, then higher tiers with the preferred family first. It never moves down. With no preference, `tier: senior` selects Opus; the example above selects Astra. `harness: codex` with `tier: principal` selects Fable. Families whose harness base failed to load, that take no system prompt, or that cannot support the definition's tools or skills are excluded, and `rimz agents validate` warns with the reason. A family with no harness base in your home or an installed pack runs the definition on its [built-in harness base](../reference/definitions.md#harness-bases). An exclusion ahead of the chosen entry is recorded as an `unbuildable` pass with its full build error; later exclusions stay static validation information. No eligible model at or above the requested tier is an error. Pi and OpenCode keep their engine and try each tier's models in list order, including unowned names. For example, `junior = ["deepseek-v4.1-flash", "sol", "sonnet"]` picks DeepSeek on either engine, Sonnet on Claude, and Sol on Codex. A concrete definition instead fails with its path, build error and fix; a listed model also gets a `tier:` hint for allowing a move.

At launch, `routing = "fallback"` skips a tier entry only when its cached account is logged out (a logout a later failed check kept counts for 10 minutes from the check that found it), a matching usage window is exhausted with nothing left to spend, or its applicable account cap is reached. A spent subscription window does not skip an account that still has usable paid credit or a banked reset that [auto-redeem](./loops.md#auto-redeem) would spend; a spent per-model cap skips that model regardless, and so does a model the provider refuses on that account with no reset coming (it skips as `exhausted` with no reset until a turn on that model and account succeeds). Availability is judged on the engine's account, not the model's native family. Missing readings do not block a model. An explicit account (`rimz agents --account`) launches without availability fallback, keeping the provider selected by the definition and launch flags. A concrete `model:` never falls back for usage: it launches on its own family under the normal launch gates, even on a spent account. If every eligible tier entry is unavailable, RimZ retries the first buildable choice under the normal launch gates, retaining only build passes ahead of it. Set `routing = "off"` to ignore usage, not buildability. Profile listings stay usage-free; `rimz agents explain <profile>` previews the current launch choice without launching, and `rimz stats` counts launches moved by build or usage fallback.

Set an absolute `effort:` or omit it for the chosen model's default. Relative efforts such as `+1` and `-1` are refused. `tier:` and `model:` are mutually exclusive and inherit as one setting: a child setting either replaces both inherited values. The [definitions reference](../reference/definitions.md#chains-and-defaults) specifies inheritance and team roles.

Reorder a tier with `rimz config set tiers.junior '["sonnet", "sol"]'`. Inspect the result with `rimz agents profiles` or `rimz agents explain <profile>`; an upward move is marked `fallback` in listings. Override one launch with `--tier senior`, including on a concrete definition, or run an exact model with `--model opus`; the two flags conflict. A concrete CLI model builds a definition under that model's family on demand (including kinds outside the tier table) and refuses if that family cannot build the definition; a conflicting `--harness` refuses too. Pi and OpenCode definitions keep their engine under `--model`; `--harness pi` or `--harness opencode` paired with `--model` or `--tier` also runs the requested model on that engine without switching to its native family. Pair `--harness` with `--model` or `--tier` on a fresh launch to change that engine (fresh `--harness` alone refuses, and harnesses that take no per-launch model such as `droid` and `deepseek` cannot be pinned on a fresh launch); `--tier` picks a model without switching Pi or OpenCode to another engine, and under `--harness` a tier walk stays on the pinned harness. The `[tiers]` table is machine-only (a `[tiers]` table in project `.rimz/config.toml` is ignored with a warning pointing to `~/.rimz/config.toml`), and granted repository Markdown definitions can select `tier:` to route against this machine's table.

### Choosing a model tier

| Model tier | Use it for |
| --- | --- |
| `principal` | Designs without precedent, or supplying structure the request left out. |
| `senior` | Most real work: planning, orchestration, review, implementation, and debugging. |
| `junior` | Clear, bounded work that a more capable parent checks. |
| `intern` | Sweeps over a large corpus that return a target, map, or excerpt. The parent owns every conclusion. |

Prefer Claude for people and loose intent, and Codex for literal briefs. Put a reviewer on a different family from the coder whose work it reads. A Claude planner can weigh its design against a Codex designer's proposal before settling the plan.

## Models

With a stock provider CLI, running a newly released model means passing its full provider ID on every launch. In RimZ, declare that model once under `[models.<kind>]` in your per-machine `~/.rimz/config.toml`: one entry gives it a short name, maps it to its provider ID, sets its default effort and effort ceiling, and places it in a display tier, without waiting for a RimZ release. The same tables let you adjust any built-in model.

### Declare a new model

When your provider ships a new model, add one entry under `[models.<kind>]` in `~/.rimz/config.toml`:

```toml
[models.antigravity]
xenon = { id = "gemini-xenon", effort = "high" }
```

Or write the same entry from the shell:

```console
$ rimz config set models.antigravity.xenon '{ id = "gemini-xenon", effort = "high" }'
set models.antigravity.xenon = { id = "gemini-xenon", effort = "high" }  (was unset)
```

Once `xenon` is declared under `[models.antigravity]`, RimZ treats it like a built-in Antigravity model across three places:

- In a Markdown definition (`~/.rimz/agents/xenon-rev.md`), write `model: xenon` with no `harness:` line. RimZ infers `antigravity` from `[models.antigravity]`, defaults effort to `high`, and passes `--model gemini-xenon` to `agy` at launch.

```yaml
---
description: Review a diff with Xenon.
model: xenon
---

Check this change for regressions.
```

- To run an existing definition on Xenon for one launch, pass `--model xenon` (for example `rimz agents reviewer --model xenon`). RimZ rebuilds it onto Antigravity with `xenon`'s provider ID, and with its default effort when neither the definition nor its harness base sets one. A bare `rimz agents antigravity --model xenon` passes the ID and leaves effort to `agy`, as it does for a built-in model.
- In `[tiers]`, list `xenon` beside built-ins so `tier: junior` definitions try `xenon` on Antigravity first and fall back to `sol` on Codex:

```console
$ rimz config set tiers.junior '["xenon", "sol"]'
set tiers.junior = ["xenon", "sol"]  (was ["sol", "sonnet"], the default)
```

To remove the model later, unset the whole entry:

```console
$ rimz config unset models.antigravity.xenon
unset models.antigravity.xenon  (was { id = "gemini-xenon", effort = "high" }; no default)
```

### Adjust a built-in

To change one property of a built-in model, write only the field you want to override; every field you leave out keeps RimZ's built-in value, except that an `id` naming another model RimZ knows brings that model's default effort and ceiling. For example, place Antigravity's `argon` under `principal` in the palette, or pin Codex's `sol` to a specific release ID:

```toml
[models.antigravity]
argon = { tier = "principal" }

[models.codex]
sol = { id = "gpt-6.1-sol" }
```

Or set each field directly:

```console
$ rimz config set models.antigravity.argon.tier principal
set models.antigravity.argon.tier = "principal"  (was "senior", the default)
$ rimz config set models.codex.sol.id gpt-6.1-sol
set models.codex.sol.id = "gpt-6.1-sol"  (was unset)
```

Unset a single field to return it to RimZ's default (when that was the only field set on the entry, RimZ removes the entry from `config.toml` too), or unset the model name to clear every override on it:

```console
$ rimz config unset models.codex.sol.id
unset models.codex.sol.id  (was "gpt-6.1-sol"; no default)
$ rimz config unset models.antigravity.argon.tier
unset models.antigravity.argon.tier  (was "principal"; default "senior")
```

### See every model and copy a line

`rimz config get models` prints every built-in and added model across every kind that has any, formatted as valid `[models.<kind>]` TOML you can copy straight into `~/.rimz/config.toml` and edit. Narrow the listing to one kind (`rimz config get models.antigravity`), one model (`rimz config get models.codex.sol`), or one field (`rimz config get models.codex.sol.tier`), or pass `--json` for the same merged entries without comments.

With `xenon` added and `argon` moved to `principal`:

```console
$ rimz config get models.antigravity
helium                        = { id = "gemini-helium", tier = "junior", effort = "high", max-effort = "xhigh" }
hydrogen                      = { id = "gemini-4-hydrogen", tier = "junior", effort = "high", max-effort = "xhigh" }
neon                          = { id = "gemini-4-neon", tier = "senior", effort = "high", max-effort = "xhigh" }
carbon                        = { id = "gemini-4-carbon", tier = "senior", effort = "high", max-effort = "high" }
argon                         = { id = "gemini-4-argon", tier = "principal", effort = "high", max-effort = "high" }  # yours: tier
flash                         = { id = "gemini-3.8-flash", tier = "intern", effort = "high", max-effort = "high" }
gemini-pro-orchestrator-neon  = { effort = false }
gemini-pro-orchestrator       = { effort = false }
gemini-pro-orchestrator-argon = { effort = false }
xenon                         = { id = "gemini-xenon", effort = "high" }  # yours
```

Inspecting a single Codex built-in before and after pinning its `id`:

```console
$ rimz config get models.codex.sol
sol = { tier = "junior", effort = "xhigh" }  # follows the newest sol
$ rimz config set models.codex.sol.id gpt-6.1-sol
set models.codex.sol.id = "gpt-6.1-sol"  (was unset)
$ rimz config get models.codex.sol
sol = { id = "gpt-6.1-sol", tier = "junior", effort = "xhigh" }  # yours: id
```

Trailing comments tell you where each line came from: `# yours` marks a model you added, `# yours: <fields>` lists the fields you overrode on a built-in, and `# follows the newest <name>` marks a Codex built-in with no pinned `id`. Pasting any line (comment included) into `~/.rimz/config.toml` under its `[models.<kind>]` header loads cleanly.

### Rules worth knowing

| Field | What it sets | What leaving it out keeps |
| --- | --- | --- |
| `id` | Provider model ID passed to the CLI at launch. A trailing `[...]` qualifier on the name carries over (`xenon[1m]`), unless the ID already ends with it. Cannot be a name that has its own `id`, or a built-in short name that stands for an ID (such as `sol` or `argon`). | On a built-in, RimZ's built-in ID (or automatic family tracking for Codex built-ins). On an added model, the entry name itself. |
| `tier` | Display-only tier group (`intern`, `junior`, `senior`, or `principal`) for the palette and `rimz config get models`. | The `[tiers]` routing tier when listed, else the built-in display tier (for an added model, that of the built-in its `id` names), else untiered. |
| `effort` | Default reasoning effort when a definition and harness base leave `effort` unset, or `false` when the model takes no effort. A level above the model's built-in ceiling runs at that ceiling. | The default of the built-in `id` names, else of the built-in with this name, then the kind's default effort (capped by the model's ceiling), or none on kinds without a kind-wide default (such as Antigravity outside its built-in roster). |
| `max-effort` | Highest effort level the model accepts. `effort: max` lowers to this ceiling with a launch warning, and a `--model` or `--tier` switch clamps an inherited profile effort above it (an explicit `--effort` is not clamped). | The ceiling of the model `id` names, else of the built-in with this name, else the kind's own effort levels uncapped. |

Set `effort = false` on a model that rejects `--effort` on an effort-capable kind (as Antigravity's Orchestrator IDs do by default). At launch, any written effort (`max` included) warns and launches without an effort flag. Combining `effort = false` with `max-effort`, or writing an `effort` level above `max-effort` in the same entry, is refused, and setting `max-effort` on a built-in that takes no effort by default, or on a variant of a model set to `effort = false`, requires setting `effort` to a level as well. Under a kind that takes no effort (such as Amp, Kimi, or Droid), an `effort` level or `max-effort` is refused too.

An entry for one `[...]` variant changes only the fields it writes. `"opus[1m]" = { tier = "principal" }` keeps the `id`, `effort`, and `max-effort` that `opus` has, and a variant's `effort` above the `max-effort` it inherits runs at that ceiling.

A launch that names a built-in by its ID (`gemini-4-argon` for `argon`) uses the built-in's entry too, unless that entry's `id` points somewhere else.

`tier` only groups models for display and never adds a model to automatic `tier:` routing, `rimz agents explain`, or fallback walks; `[tiers]` lists control routing. Setting a `tier` under `[models.<kind>]` that disagrees with the `[tiers]` row holding that model's name is refused when config loads.

Codex's built-in names (`astra`, `sol`, `luna`, and `terra`) follow the newest eligible model in that family from your account's catalog on fresh launches whenever `id` is left out. Setting `id` pins that name over the account catalog and stops automatic upgrades until you unset it. A RimZ-recorded launch resolves its requested name again on restart, resume, or fork so a changed `id` applies; legacy sessions without a launch record may keep their observed model (use `--model` to override). Pi and OpenCode instead keep their native session's model on plain resume or restart, and Pi does so on fork too.

Table headers use the kind's own name: `[models.antigravity]` works and `[models.agy]` is refused. `inherit` and the four tier names are refused as model names. Declaring a name under two single-provider kinds, placing a name another single-provider kind owns under a different single-provider kind, or keying a built-in by its fixed ID instead of its short name is refused. A name and its `[...]` variants belong to one provider, so `"zeon[x]"` claims `zeon` for it too. Pi and OpenCode accept any model name: an entry under `[models.pi]` or `[models.opencode]` for a name owned by another provider applies only on that engine without changing the name's native owner, a new name declared under only one of `pi` or `opencode` implies that engine without `harness:`, and a new name declared under both implies neither and requires `harness:` in a definition. For a model name containing dots (such as `"deepseek-v4.1-flash" = { tier = "junior" }` under `[models.opencode]`), edit `~/.rimz/config.toml` directly because `rimz config set` splits keys on `.`.

`[models]` belongs only in per-machine `~/.rimz/config.toml`; a `[models]` table in project `.rimz/config.toml` is ignored with a warning pointing to `~/.rimz/config.toml`. If a later RimZ release ships a built-in with the same name as your entry, the fields you wrote keep winning and any fields you left out pick up the built-in's defaults. Because `[models]` stays on your machine, a shared repository or pack Markdown definition using a personal model name fails to load on machines without that entry when it omits `harness:` (`model '<name>' names no runtime`), or passes the unknown name straight to the provider when it sets `harness:`; use `tier:` or a built-in name in shared definitions.

## Agent definitions and launch preferences

Reusable agents and teams are Markdown files with YAML frontmatter, one per definition. The `[agents]` tables in `config.toml` hold this machine's launch preferences alongside them: isolation, placement, command shortcuts, worktree defaults, and the two launch limits.

### Agent isolation

A stock agent CLI uses the host's temporary directory and sees every skill installed for that provider. To give a room's agents one shared temporary directory, and to choose which user-level skills a profile may invoke on its own, turn on the Linux bubblewrap mount view:

```sh
rimz config set agents.isolation scoped
```

That probes bubblewrap and then writes `isolation = "scoped"` under `[agents]` in `config.toml`. The default is `host`, and `rimz config set agents.isolation host` restores it without disturbing any profile `skills` list. For a profile that needs host access, such as a system administrator using `sudo`, set `isolation: host` in its Markdown definition. A recorded `--isolation` flag wins over the profile default, which wins over machine policy. Restart re-reads the profile; panes already open keep what they started with. Off Linux there is no scoped view, so a `config.toml` or profile shared from a Linux machine that asks for `scoped` runs on the host instead, silently. Only `rimz doctor`'s SANDBOX section names those settings, as uncounted information. An explicit `--isolation scoped` still refuses.

`rimz config set agents.isolation sandbox` instead adds each provider's own sandbox flag to later launches, without a mount view: `sandbox.enabled: true` for Claude Code, `--sandbox workspace-write` for Codex when the launch selects no sandbox mode of its own, and `--sandbox` for Antigravity, whose Yolo mode overrides that sandbox and warns that it is not in effect. A provider without a sandbox switch warns and launches without one. Saving the setting checks nothing. The [security guide](./security.md#provider-sandbox-isolation) lists the flags and links each provider's documentation.

To try one launch another way, pass `--isolation host`, `--isolation scoped`, or `--isolation sandbox` to `rimz agents`, `rimz teams`, or `rimz subagents`. That agent keeps the choice through restart and resume. Children inherit a recorded override; under a `sandbox` parent, a child stays in `sandbox` (an explicit `host` or `scoped` override refuses, and a looser default clamps to `sandbox` with a note), while under a `host` or `scoped` parent the child's own resolution stands. Codex keeps its own sandbox and network choices at every level, apart from the `sandbox` level's default above. RimZ adds only room-directory writes where the selected permissions support them. Auto escalates other access to Guardian, Ask to you ([permission modes](../reference/agent-support.md#permission-modes)).

Every launched agent carries three variables, so a script or skill inside the pane can read them instead of guessing: `RIMZ_ISOLATION` is `host`, `scoped`, or `sandbox`, `TMPDIR` names the agent's temp directory, which its subagents share (`/tmp` in the scoped view, a host path otherwise; Claude's sandboxed commands use Claude's own temp directory), and `RIMZ_SHARED` names the directory the whole room shares for files agents hand each other (the same host path at every level). A process that outlives the agent's command, such as a language server, a notification handler, or a room started from the pane, gets your own `TMPDIR` back; a `rimz shell` command is the agent's own work and keeps the agent's. What the scoped view does and does not hide is [security → scoped isolation](./security.md#scoped-isolation).

### Agent hibernation

Many idle agents can fill a machine's RAM. RimZ hibernates eligible idle agents by default on every platform. On Linux with systemd user scopes, delegated cgroup v2 controls, and swap, it first freezes the provider's systemd user scope and asks the kernel to reclaim its memory to swap in steps, then unloads long-idle agents in place while the thin exec wrapper holds the pane. On swapless Linux and macOS, RimZ skips swap freezing and unloads long-idle agents directly. To change the thresholds, edit `~/.rimz/config.toml`:

```toml
[agents.hibernate]
after = "30m"
deep_after = "120m"
unload_after = "6h"
```

The defaults are `enabled = true`, `after = "30m"`, `deep_after = "120m"`, and `unload_after = "6h"`. Both `after` and `deep_after` accept CLI duration syntax up to 24 hours, and `deep_after` must be at least `after`. `unload_after` accepts `"off"` or a duration from `0s` through `30d`, with no ordering rule against `after` and `deep_after`: all three read the same rest clock and the deepest due stage wins, so setting `unload_after` below `after` unloads without freezing first. After `after`, on a swap-capable Linux host, RimZ freezes the scope and asks the kernel to reclaim half its anonymous memory; every 30 minutes it lowers the resident target, reaching zero at `deep_after` (a final shorter interval is allowed, and equal durations request full reclaim at the freeze; reclaim is best-effort). After `unload_after`, RimZ stops the provider process (thawing a swap-frozen scope first) while the exec wrapper keeps the pane alive and resumes the exact session ID on the next wake or keypress.

When swap hibernation is available on Linux, newly launched providers receive scopes at every isolation level; already-open providers without a scope do not swap-freeze, though wrapper-hosted sessions can still unload. Set `unload_after = "off"` to switch off automatic unloading while keeping manual `rimz agents hibernate <target> --unload` available; set `enabled = false` to switch off every stage, manual and automatic alike. Navigating to a hibernating pane or clicking its card wakes it after about a second, or sooner when you type or click in it (any keypress in an unloaded pane wakes and resumes it); passing through does not wake it. A look without a new turn lets it hibernate again about 10 seconds after you leave; messages, answers, [idle compaction](#idle-compaction) (for swap-frozen panes; idle compaction skips unloaded panes), and commands naming a pane wake it at once and restart the full grace period. `rimz agents show` reports the stage, time, and cumulative reclaimed memory, plus any wake error until a later successful wake.

Swap freezing on Linux needs systemd's user manager, delegated memory controls, and swap visible in `/proc/meminfo`. In LXC, give the container a swap allowance too: an unlimited visible cgroup setting alone does not prove swap is available. Where swap freezing cannot work, including off Linux, RimZ skips the swap stage while automatic unloading remains active; `rimz doctor` reports both stages and lists fixes for missing swap prerequisites. On Linux, an explicit `enabled = true` adds one warning at `rimz start` when swap is unavailable (noting whether automatic unloading still applies or is off), and never prevents startup. Off Linux, unavailable swap support is uncounted information in doctor only. Swap durations (`after`, `deep_after`) and `unload_after` validate independently: an invalid duration warns at `rimz start` and skips only the affected stage instead of substituting defaults. After fixing a schedule or capability, run `rimz start` again to refresh admission. See [the sidebar lifecycle](./sidebar.md#the-agent-lifecycle) for eligibility and waking.

### Agent profiles, commands, and teams

Four directories hold definitions under `~/.rimz/` (and, once each item is granted, under a repository's `.rimz/`): `agents/` for the profiles you launch directly, `subagents/` for supervised children, `teams/` for rosters and their pipelines, and `traits/` for prompt fragments several definitions share. One file is one definition, named after it, and deleting the file removes the definition; agents already running keep the launch they started with.

Every Markdown definition (home, pack, or granted repository) and team seat on a provider that takes a system prompt runs on a [harness base](../reference/definitions.md#harness-bases): yours in `~/.rimz/agents/`, named after the kind or one of its aliases, such as `agents/claude.md` or `agents/agy.md`, else an installed pack's, else the built-in one RimZ ships, which carries a house prompt and lists no tools, so a launch on it keeps the provider's own tools and native delegation (a launched subagent loses native delegation, and a launched subagent or a team seat other than its leader loses the question tool on every base); a kind takes one base, and repositories cannot declare harness bases. On the built-in base, a profile with no prompt of its own, launched with no prompt flag and outside a staged team, keeps the provider's own prompt (Antigravity, whose tools ride its prompt, takes the built-in one), while your own base always sends its body. That includes Claude, Codex, OpenCode, Pi, OMP, Qwen, MiniMax, whose prompt appends to its own, Antigravity, whose resumed conversation keeps the prompt and tools it started with, and Grok. A provider without a system prompt takes neither a base nor a craft and cannot fill a team seat; a bodyless standalone profile needs no base. A base can also set any profile key for every definition on its kind, below what the definition and its parents set; its `fast`, `code-mode`, `effort`, `auto-compact`, and `env` sit below any value a profile, role, or launch flag writes, and come from the kind the launch finally runs on. A failed base fails the definitions that depend on it ([validation and failures](../reference/definitions.md#validation-and-failures)). [`rimz agents validate`](../reference/cli/agents.md) checks the machine Markdown set and names what is wrong, `rimz doctor` checks granted repository definitions, and the [definition reference](../reference/definitions.md) owns every frontmatter key, inheritance rule, and error.

#### Profiles

A profile is a named agent preset, loaded from `agents/<name>.md` for one you launch directly or `subagents/<name>.md` for a supervised child, in your home, an installed pack, or a repository's `.rimz/` (each gated by its own `agent:<name>` or `subagent:<name>` trust item). A profile selects its provider runtime with `harness:` and a parent profile with `extends:`. A direct profile's `extends:` chain stays inside `agents/`; a child profile's `extends:` accepts another child profile or a direct profile from `agents/` (checking `subagents/` first, and dropping `subagents`, `idle-compact`, and `keep-warm`). A field the child sets explicitly replaces the inherited one. Parent craft bodies come before the child's; `description` and `traits` are local to each file, and `model-reminder` is inherited. Where profiles live and how you use one are the [agents guide](./fleet.md#profiles-shape-an-agent-for-one-job); every field, default, model alias, and composition rule (including combining `harness:` and `extends:`) is in the [definition reference](../reference/definitions.md#chains-and-defaults).

`capabilities: [bash, read, write, rimz-lsp, rimz-shell]` says what a profile may do in words every provider shares, so one profile runs the same on Claude, Codex, Pi, Antigravity, or Grok. RimZ turns the words into each provider's tool names at load ([capabilities to tools](../reference/definitions.md#capabilities-to-tools)) and hands each RimZ capability over as RimZ's MCP tools where the launch serves them, else as its skill where it has one; `rimz` grants all twelve; a role seat of a staged team is also served the board tools and a launch with an answer schema is also served `submit`, neither of which any list names. Beside it, `skills:` lists every other skill, RimZ skills such as `rimz-reflect` included, and `mcps:` lists only your own servers. A definition writes `capabilities:` or the provider-named `tools:` list, not both; the nearest definition in the chain that writes either decides.

`subagents: [explorer, designer]` on a direct definition limits which children RimZ will delegate to; drop the native `Agent` tool at the same time. Omitting the field leaves delegation unrestricted, `[]` permits none and withholds the `rimz-subagents` skill and the `subagent` MCP tool, and a child definition cannot set it at all. The launch reminder names the available children when the [skill policy](#skills) permits `rimz-subagents` or the launch serves the `subagent` MCP tool, which does the same job. When that catalog has a launchable entry, RimZ switches off the provider's native delegation tool where supported, except on a launch on the [built-in harness base](../reference/definitions.md#harness-bases), a bare kind launch with no base of yours included. A profile that writes `capabilities:` keeps native delegation by leaving `rimz-subagents` out of that list, and one whose `tools:` names `Agent` beside a blanket RimZ grant keeps it with a warning ([native tools and RimZ capabilities](../reference/definitions.md#native-tools-and-rimz-capabilities)). Without one, an explicit skills list without `rimz-subagents` keeps native delegation only on a launch that is not served the tool either: on Claude, Codex, Antigravity, OpenCode, Pi, and Grok that takes an explicit `mcps` list naming none of `rimz-subagents`, `rimz`, or `*`, since an absent `mcps` serves the tool, or `rimz-mcp-server = false` ([RimZ tools over MCP](#rimz-tools-over-mcp)). A catalog with no launchable children keeps native delegation too; a home or pack harness base counts as a launchable child, and a built-in one does not. The reminder also names the selected model for solo agents and subagents by default; `model-reminder: false` removes only that model line. Team members never show model names, regardless of this setting.

`auto-compact` sets the effective auto-compaction ceiling (provider-native on Claude and Codex, RimZ-enforced on Antigravity, Pi, and Grok), a token count from `100k` through `1M`, never a percentage. Profiles without a value take their harness base's, then the machine [`auto_compact`](#auto-compaction-ceiling) default on the kinds that support it ([provider support](../reference/agent-support.md#auto-compaction-window)). A role's `flip-compact` is a different field, covered under [hand-off compaction](#hand-off-compaction).

`fast: on` launches the profile in the provider's fast mode, which serves turns sooner at a higher price; reach for it on a profile whose turns you sit and wait on. Claude, Codex, Amp, and Pi support it (Pi only on supported OpenAI models); on any other kind the launch warns, names the alternative such as a fast model ID on Kimi, and runs without it. `fast: off` renders the provider's off switch where it has one (Claude and Codex), so a fast mode saved inside the provider stays off for that launch; Pi and Amp need none and stay quiet, and Droid warns. `fast: auto` adds nothing, so a fast mode you set inside the provider still applies, and it stops an inherited or harness-base value. Leaving `fast` out takes the harness base's value, or adds nothing when the base sets none. The exact switch each provider receives is in [provider support](../reference/agent-support.md#fast-mode).

`code-mode: on` launches Claude, Codex, OpenCode, or Pi in the provider's own code mode, for a profile you want working through the provider's code tool; on any other kind the launch warns and runs without it. `code-mode: off` renders the provider's off switch, so a code mode exported in your environment, set in a granted project `[[agents]]` `env` or a home definition's `env`, saved in Codex's `config.toml`, or set in an inherited `OPENCODE_CONFIG_CONTENT` stays off, except on a Codex model whose catalog sets its own tool mode ([provider support](../reference/agent-support.md#code-mode)); `auto` renders nothing and stops an inherited or harness-base value. It is a profile and harness-base setting only, with no role override or launch flag. A fresh launch or molt reads code mode from the current profile and records an on or off value on the launch record, so resume, rebirth, restart, fork, and subagent resume replay it even if the profile changes (and bare fallback preserves it if the profile goes missing). A session whose launch record carries no code-mode value (launched as `auto`, or before it was recorded) follows the current profile on each relaunch without writing a value onto its record. What each provider receives is in [provider support](../reference/agent-support.md#code-mode).

`env` on a home definition (`~/.rimz/agents/*.md`, harness bases such as `~/.rimz/agents/claude.md` included, or `~/.rimz/subagents/*.md`) sets environment variables on the agents RimZ starts, and leaves sessions you start outside RimZ alone. To set one on every RimZ-started Claude, add it to the frontmatter of `~/.rimz/agents/claude.md`:

```yaml
env:
  CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG: 1
```

Values are strings or plain decimal integers; quote anything else. Only home definitions take `env`: pack definitions, repository Markdown definitions, and workflow-embedded definitions refuse written `env:` (while `env:` inherited from a home parent or harness base still merges at launch). Through `extends:` the keys merge one by one with the child winning, and the harness base of the kind the launch finally runs on sits underneath, so a Claude base's `env` never follows a profile onto Codex with `--harness`. Definition `env` overrides granted project `[[agents]]` `env` and your shell startup files, while RimZ's own pins, adapter built-ins, and account homes still win ([env application](../internals/harness/trust.md#env-application)). A new launch or relaunch reads the current files, so an edit applies on the next resume, while a retried startup keeps the env it began with. `rimz agents explain` redacts the values, and a launch started from inside that agent does not inherit them unless its own definition sets them. The [definition reference](../reference/definitions.md#agent-and-subagent-keys) owns the value and tier rules.

On the command line, `--model`, `--effort`, `--budget`, and `--system-prompt-file` override the resolved profile, and repeated `--append-system-prompt-file` values replace its fragment list for that launch while leaving the team layer intact. `--harness <HARNESS>` pins a registered harness (name, alias, or launch variant) for the launched profile while keeping the seat identity, pairs with `--model` or `--tier` on a fresh launch, and refuses harnesses that take no per-launch model (such as `droid` and `deepseek`); the merge rules are in the [launch reference](../reference/cli/agents.md#shared-launch-params). Markdown definitions accept no raw `args` and no prompt-path keys: tools generate the arguments, and bodies supply the prompt.

For OpenCode 2.2.5's mini interface, select the `opencode-mini` runtime. A machine-wide `agents/deepseek-flash-mini.md` can use the same `agents/opencode.md` base as the full interface:

```yaml
---
description: DeepSeek with OpenCode mini.
harness: opencode-mini
model: deepseek-v4.1-flash
mode: yolo
---
```

Launch it with `rimz agents deepseek-flash-mini`. `rimz agents opencode-mini` also works without a mini profile, and `--harness opencode-mini` paired with `--model` or `--tier` moves another profile onto mini while retaining its job. Restart, resume, and team seats keep the interface; on resume, `--harness opencode` switches back to the full interface (on a fresh launch, pair it with `--model` or `--tier`). A tier changes the model, not the OpenCode engine or interface. There is no `opencode-mini.md` harness base and no `opencode-mini-yolo` or `opencode-mini-fast` shorthand; use launch flags instead. Yolo works through RimZ's OpenCode integration instead of mini's unsupported `--auto`; refresh the integration with `rimz hooks install opencode` when upgrading.

#### Customizing a pack item

Copying a shipped profile into your home tree lets you edit it, but freezes every setting and prompt you copied. To keep following the pack while changing only a few fields, create an inheriting override instead:

```sh
rimz packs customize crew:coder --type agents
```

RimZ writes `agents/coder.md` under your agents home, with the shipped description, `extends: crew:coder`, and an empty body. Add the fields you want to replace; any prompt you add follows the shipped craft. In a terminal it opens your configured editor, otherwise it prints the path to edit. Existing files are never replaced. Subagents work the same way in their own tree.

To pin profiles to a model without an editor, name each one and set the field: `rimz packs customize crew:brainstormer crew:writer --set model=fable` writes both overrides with `model: fable`, which replaces an inherited `tier:`. RimZ has no machine-config table from profiles to models; the `[tiers]` table routes only profiles that keep `tier:`.

Use `rimz packs diff crew:coder --type agents` to inspect your layer, and `rimz agents validate` to check it. To return to the shipped item, run `rimz packs reset crew:coder --type agents`; it removes your override without asking. Teams, traits, harness bases, skills, and workflows require `customize --copy`, which copies their shipped bytes rather than inheriting. A skill or workflow includes its whole directory. The [packs reference](../reference/cli/packs.md#customize-an-item) covers refusals and editor selection.

#### Moving a home crew into a pack

If you already keep your crew as home Markdown files, linking a pack with the same names leaves those home files in charge. That protects your edits, but also prevents identical copies from following future pack changes. Put the crew in a separate checkout with a [pack manifest](../reference/cli/packs.md#manifest), then link it and remove only unchanged home copies:

```sh
rimz packs install /path/to/rimz-crew
rimz packs reset crew --identical
rimz agents validate
```

Use the pack name declared by that checkout, `crew` here. Install prints a cleanup hint when it finds identical overrides, but removes none itself. The reset compares bytes, including every regular file of a skill, and deletes only exact home copies in their own tree. Differing overrides stay and get a `diff` command, so inspect and merge those deliberately. If your home `agents/` or `skills/` directory is itself a symlink into the checkout, its entries are the shipped files rather than copies: reset keeps each one with that reason and deletes nothing through the link, so replace the link with a real directory yourself. There is no migration marker: a second run removes nothing more unless your files have changed. The checkout stays separate from the agents home, and later linked edits load immediately.

#### Skills

Two separate things share the word. `~/.rimz/skills/` is a library you fill, shared across providers, a repository's `.agents/skills/` holds its project skills, and [packs](../reference/cli/packs.md) can supply skills beneath both; a profile's `skills:` list decides which skills that agent may invoke on its own.

**The library.** Put a directory containing `SKILL.md` in `~/.rimz/skills/` to share it without a copy. The order is the provider's own skills, then the project skills of the repository you launch in, then your library, then installed pack skills. That is the order RimZ resolves a listed name in and builds a scoped skill view in. On the host the provider picks the copy it loads: RimZ links library skills into the provider's own skill root, which Claude, Amp, OMP, and Qoder rank above a repository's skills, so there a linked library skill wins over a project skill of the same name, and Codex lists both copies. RimZ-owned links left in the provider root do not gain provider priority. Two packs supplying one name conflict unless your library overrides it or one is excluded; a provider-owned copy still wins for that provider. Files and directories without `SKILL.md` in the library or packs do not enter this chain.

Each host launch links the winning library and pack skills into the provider's [declared skill root](../reference/agent-support.md#config-homes-and-skills), including a named Claude account home on its first host launch. Your own directories and links are never replaced, and a collision is reported at launch. A pack link points through `packs/<entry>/`, not directly at the linked or owned Git checkout. A link is RimZ-owned when its target lies under the home library or packs directory, even if it dangles. If the provider root overlaps either directory, RimZ writes no links; a library already at that root is read natively.

Delete a skill and its stale link goes at the next host launch for that root. `rimz packs install`, `update`, `remove`, `exclude`, `include`, `customize`, and `reset` also prune obsolete owned links across provider and declared account homes, adding none; new links wait for a host launch. `rimz uninstall` removes owned links but keeps your library and `packs/` in every mode. A scoped launch merges the same chain through the skill view instead of creating links.

**Project skills.** A skill directory checked into `<repo>/.agents/skills/` reaches every agent launched in that repository, with nothing to install. The repository is the Git checkout enclosing the launch directory, so a linked worktree serves its own copy, not the main checkout's. Most providers read that folder themselves. Claude reads only `<repo>/.claude/skills/` (in a linked worktree without one, the main checkout's), Kiro only `.kiro/skills/`, Qoder only `.qoder/skills/`, and Hermes only for a repository listed in its own `skills.trusted_project_dirs`. In scoped mode RimZ merges `.agents/skills/` into those agents' skill view, above your library. On the host it cannot: RimZ writes nothing under the repository and links no project skill into a provider root, so a profile that lists a skill found only in `.agents/skills/` [refuses to launch](./troubleshooting.md#a-launch-refuses-a-skill-that-is-only-in-agentsskills) on those agents. A `rimz-*` directory in a project folder is ignored: RimZ's own skills come only from your provider root, library, and packs. No project trust gates project skills; [security](./security.md#project-skills) has what that means.

**The list.** In scoped mode, `skills: [merge, review]` in a Markdown profile keeps those two model-callable and turns every other skill RimZ can prepare into one you invoke by name. `skills: []` makes all of them user-invoked, except a project skill the agent reads from its own folder, which RimZ cannot rewrite and names in a launch warning; it does not hide the view. Entries are bare directory names, never paths. A child list replaces its parent's, unless every entry starts with `+`, which [adds to it](../reference/definitions.md#chains-and-defaults); omitting the field inherits, and once a parent sets a list no child can go back to unconfigured behaviour. With no list anywhere in the chain, invocation behaviour is the provider's own, except that a [launched subagent](./subagents.md#children-cannot-delegate) withholds `rimz-subagents`, `rimz-agents`, and `rimz-teams`, and a profile with `subagents: []` withholds `rimz-subagents`, wherever skill restrictions are supported, and a launch that hands over [RimZ's MCP tools](#rimz-tools-over-mcp) withholds the `rimz-*` skill of each capability it serves, with or without a list (on Antigravity and Pi only in scoped mode, since neither has a per-launch skill switch on the host, and never on OpenCode or Grok, which cannot mark skills user-only).

The tools and skills lists together decide which RimZ skills the [launch reminder](../internals/harness/fleet.md#launch-reminders) names, in every isolation level. On Claude, Codex, Pi, Antigravity, or Grok, an explicit `tools:` list without `Skill` makes no skill callable, regardless of the skills list; a Grok list that is empty, or whose every name RimZ drops as unverified, counts as no list. Otherwise, no skills list makes every skill callable for the reminder; a list makes only its exact names callable, without checking installation. Either way, a `rimz-*` skill the launch withholds because it serves its MCP tools is not callable. The Subagents catalog requires callable `rimz-subagents` or the [MCP `subagent` tool](#rimz-tools-over-mcp), and the Environment language-server bullet requires callable `rimz-lsp` or the [MCP `lsp` tool](#rimz-tools-over-mcp). At launch, RimZ rewrites each `rimz(x)` and each capability `skill(rimz-x)` in the composed prompt directly to `mcp(<tool>)` or `skill(rimz-x)` for this launch's reach; the reminder carries no capabilities list. Every child instead gets a fixed assignment-and-report paragraph in place of the delegation catalog. A Skills paragraph tells the agent to invoke a skill whose description matches the work when tools permit skills and the skills list is either absent or names any `rimz-*` skill; `skills: []` and lists containing only other skills omit it. Without a callable replacement skill or the MCP tool that does its job (`subagent`, `lsp`), RimZ leaves native delegation and LSP tools as the tools list renders them; children still have native delegation disabled.

For an enforced list, three rules decide whether it loads. It requires the `Skill` tool, which a `capabilities` list adds, except on a Pi or Grok definition that leaves out `tools` (or a Grok one whose list counts as none). Every listed name must resolve: `rimz agents validate` looks in the provider's own skills, the project skills of its current directory, your library, and packs, and a missing name lists the searched paths and the fix. Loading config has no repository to look in, so it leaves a name no root holds to the launch, which refuses it with the roots it searched; a broken entry of that name, such as a dangling link in your library, still fails at load, even where a project copy would win. RimZ's own link and a broken link in the provider root are no broken entry, since discovery skips both. A conflicted pack name fails with the conflict. And listing a skill cannot lift a restriction its author set, so a skill already marked user-only is refused with two fixes: drop it from `skills:`, or remove the marker. Host providers without a skill switch warn, refuse only a listed name kept solely in a project folder they do not read, and skip marker checks.

On Claude, a list also lets the agent invoke those skills without a permission prompt, in host and scoped mode, even when `allow-routine-rimz` is off. Names containing `*` receive no permission rule. Claude's managed policy and explicit ask/deny rules still apply.

When one role needs recurring permission, such as a fixer running Git commands, put `allowed-tools: ["Bash(git *)"]` in its Markdown definition or team role. This pre-approves calls on Claude, Antigravity, and Grok; `tools` still decides which tools exist. See the [standing-grant implications and removal steps](./security.md#what-can-run-a-command) and the [definition syntax](../reference/definitions.md#tools-to-provider-arguments).

On the host, Claude keeps unlisted skills user-only through `--settings skillOverrides`; Codex hides them through `-c skills.config`, including from explicit `$skill` invocation. Other providers warn and run unrestricted, except that a listed skill found only in a project folder the provider does not read refuses the launch. Neither switch has a wildcard, so skills installed after launch stay callable until restart. Your Codex `config.toml` skill restrictions remain in effect. In scoped mode, Amp, OpenCode, Kiro, Hermes, Grok, Muse, MiniMax, DeepSeek, and plugins refuse a list outright; remove the field to launch them. Changing a granted repository profile's skill list marks that item `changed` until you grant it again. The provider-by-provider table is [agent support](../reference/agent-support.md), and the exact merge rules and limits are in [sandbox internals](../internals/sandbox.md#host-mode).

An unlisted skill RimZ cannot prepare for the user-only view, because its source is unreadable or its metadata will not rewrite, is left out of that agent's launch and the pane says so at startup. The installed skill is untouched and every other skill stays available. The rewriter takes block mappings and block sequences with no anchors, aliases, or tags; inline lists and mappings work as values when they open and close on one line, quoted values stay on one line, and a multiline description needs a block scalar. Listing the skill binds it exactly as installed and skips the rewrite altogether ([the startup warning](./troubleshooting.md#an-agent-pane-says-starting-without-skill-)).

#### Commands

```toml
[agents.commands]
vim = "nvim -p"
```

An `[agents.commands]` entry is a bare string, split into words and run as a plain command pane. These are launch shortcuts, not agents: they take no profile field and answer to no `@` handle. Because they resolve first, an entry can deliberately shadow a binary on `PATH` or even a kind name like `claude`, which is how you set a local default for the word.

#### Teams

A team lives in `teams/<name>.md` (in your home, an installed pack, or a repository's `.rimz/teams/`, which requires a granted `team:<name>` item). Its frontmatter declares the roles, the stages the work passes through, the leader, and an optional layout; its body is the pipeline every seat shares. Each role picks a direct definition with `profile:` and becomes the profile `<team>.<role>`. Every stage you declare names exactly one role that owns it, and the final `Done` stage is implicit, never declared. A seat's prompt composes in one order: the harness base, then each profile in the role's `extends:` chain, then the role's own craft, then the built-in consensus and its Board writes section, then the [consensus pieces](../reference/definitions.md#consensus-pieces) the team lists, then the team body.

Launch every seat with `rimz teams <name>`, or one seat with `rimz agents <team>.<role>`. The optional layout uses the same grammar as an [inline spec](#inline-specs-and-cell-resolution) and must place every role once. The built-in roleless `peer` team stays available unless a definition of that name replaces it. Designing a team is the [teams guide](./teams.md#define-your-own-team); every key and rule is the [definition reference](../reference/definitions.md#teams-and-seats).

A staged team's seats coordinate through the board and stage notes in `.rimz/team/`, a link to an archived run in room state. Every launch or resume excludes the link from Git. The [teams guide](./teams.md#hand-off-with-one-command) owns the run lifecycle.

#### Inline specs and cell resolution

An inline spec such as `rimz agents "claude,codex+term"` names the cells to launch and how to arrange them: commas split columns, plus signs tile rows, and slashes stack rows with one expanded member on either backend. Each cell resolves in this order, first match winning:

1. `[agents.commands]`,
2. direct profiles from `agents/`, including granted repository `.rimz/agents/` overrides (a held repository override refuses the launch rather than falling through),
3. the built-in `term`,
4. a registered agent runtime (a kind or `opencode-mini`),
5. an adapter-supported `<kind>-<mode>` cell (`claude-auto`, `codex-ask`, `codex-yolo`, and so on; the [agents reference](../reference/cli/agents.md#permission-mode-cells) lists which kinds have which),
6. a `<base>-fast` cell over a profile, kind, or `<kind>-<mode>` cell, launched in the provider's fast mode ([fast cells](../reference/cli/agents.md#fast-cells)); a base whose kind has no fast switch warns and launches without it, never reaching step 7,
7. an executable of that name on `PATH`.

`rimz subagents` uses the same order with one change: step 2 reads child profiles from `subagents/`. A positional profile that exists only in the other namespace fails the launch and names the namespace to move or copy it to.

Profiles and roles become addressable handles, so validation refuses a name that collides with a reserved command or another address, along with a filename, frontmatter, or chain that does not check out ([validation failures](../reference/definitions.md#validation-and-failures)).

#### Placement

```toml
[agents]
placement = "auto"   # "auto" | "pane" | "tab"
```

`placement` decides where a launch lands when you pass neither `--new-pane` nor `--new-tab`. `auto`, the default, runs a one-cell launch with no worktree in the current pane, and opens a new tab for a worktree, a named channel, or more than one cell. `pane` splits a new pane for that same one-cell case and opens a tab otherwise. `tab` always opens a tab. The flags are in [agents → channel, worktree, and placement](../reference/cli/agents.md#channel-worktree-and-placement).

#### Agent launch chains

```toml
[agents]
max-chain-length = 3
```

An agent that runs `rimz agents` or `rimz teams` launches independent top-level peers, not children. `max-chain-length` caps how many of those launches can chain from one human-started root, and defaults to three. A launch past the limit fails before it creates a pane, a worktree, or a provisional agent, and tells the calling agent not to retry. [`rimz agents fork`](../reference/cli/agents.md#fork) is not a launch: the fork takes the chain position of the agent it copies, so a fork of an agent at the limit cannot launch peers either, and a fork is never refused by the limit. `rimz agents molt` replaces the calling agent at the same generation, so repeated molts do not consume the limit.

Workflow runs chain the same way: an agent or a running workflow can start another workflow run, and that run's agents can start more. `max-workflow-depth` caps how deep those runs can nest, and defaults to three.

```toml
[agents]
max-workflow-depth = 3
```

A run started by hand, or by a loop task, is at depth 0; a run started by one of a run's `shell` step commands, by an agent launched from its `agent`, `team`, or `shell` steps, or by an agent that agent launched sits one deeper, while a script's own `workflow` call runs inside its run and adds none. A start past the limit fails before it creates a worktree or a run, whoever started the chain. `rimz config set agents.max-workflow-depth <N>` takes a whole number from 1 to 255. A value written by hand outside that range makes `config.toml` unreadable, which [falls back to defaults](#when-a-file-is-broken) with a warning (so workflow depth checks read the default of three, while agent and team launches refuse). The [workflow reference](../reference/cli/workflow.md#starters-and-depth) spells out who a run's starter is.

#### Startup relaunches

```toml
[agents]
startup-relaunches = 3
startup-relaunch-wait = "3s"
```

An agent CLI sometimes dies while it starts, on a provider error that is gone a few seconds later. When a freshly launched agent's CLI exits with an error before its session opens, RimZ says so in the pane, waits `startup-relaunch-wait`, and launches it again in the same pane under the same name, up to `startup-relaunches` times. Ctrl-C during the wait cancels the relaunch. A configuration refusal (exit 78) is never automatically relaunched; fix the reported cause first. RimZ never reads the error text, so other repeatable CLI failures are launched four times before the failure is reported. Resumed sessions, forks, and provider session pickers are never automatically relaunched; [picker exits](../reference/cli/agents.md#resume-a-provider-session) have their own hint rule. `startup-relaunches = 0` turns only the relaunch off; the wait takes a whole number of `s`, `m`, `h`, or `d` from `"0s"` (relaunch at once) through `"24h"`. While relaunches are on, a wait outside that range stops fresh launches through `rimz agents`, `rimz teams`, and `rimz subagents` before any pane opens, with the key and the fix. Each relaunch is a `Launch retry` in [`rimz stats`](./insight.md).

#### Delayed auto-approve

```toml
[agents]
auto-approve-delay = "5m"
```

When you launch an eligible agent (Claude Code or Antigravity) in `auto-approve` mode (`--auto-approve`, `claude-auto-approve`, `antigravity-auto-approve`, or `mode: auto-approve` in a profile), RimZ launches it in Auto mode and keeps hooks neutral so any escalated native permission prompt still appears on screen and routes attention to `?`. RimZ approves only prompts the provider raised in granted Auto mode (`permission_mode = "auto"` on Claude Code, `cycle_mode = "auto"` on Antigravity): if the provider falls back to Manual/Default or reports any other or missing mode, the prompt stays manual. On Antigravity, RimZ presses only a prompt in the agent's own pane; a subagent's prompt, or one raised while a subagent runs, waits for you ([Antigravity permission asks](../internals/agents/adapter_antigravity.md#permission-asks-and-delayed-auto-approve)). Once `auto-approve-delay` has elapsed since the latest of the prompt's open time, when the room's sidebar host started observing, a client arriving at or leaving the agent's own pane at or after the prompt opened, and the last multiplexer input from a client viewing that pane (or an unplaced viewer such as a tmux read-only share or a Zellij client without a pane), the room host dispatches RimZ to press the adapter's once-allow action at most once unless a fresh focus jump is in flight to that pane. A client that merely stays on the pane without input does not hold the press, so a prompt you watch without touching anything for the full delay is pressed in front of you. Questions, diff reviews, plan approvals, and raised asks always wait for you. Each attempted press records an `Auto-approve` assist in [`rimz stats`](./insight.md), and when a press is confirmed it records a RimZ-origin transcript answer.

`auto-approve-delay` defaults to `"5m"` and takes a whole number with `s`, `m`, `h`, or `d` of at least `"3m"`, with no upper bound. It is a machine setting in `~/.rimz/config.toml` only: no profile, team, frontmatter, or project config key can override it, and `[agents] auto-approve-delay` in `<repo>/.rimz/config.toml` is ignored with a warning pointing to `~/.rimz/config.toml`. The 3-minute floor keeps RimZ behind Claude's own safeguard: Claude denies an untouched safety-check prompt (such as a recursive delete of your home) by itself 2 minutes after it opens and sends no hook when it does, so RimZ learns the prompt closed only at the agent's next `Stop` or `PreToolUse`, and the floor leaves a minute for that to arrive. Pressing a key into that dialog without answering removes Claude's countdown, so RimZ sends its once-allow key once the delay elapses after that input (and any later arrival, leave, or input on the pane), wherever the dialog was left. A prompt with no countdown, such as a Claude `permissions.ask` rule match or an escalated Antigravity prompt, is confirmed once the delay elapses. Run without `auto-approve` when an ask rule must wait for you.

`rimz config set agents.auto-approve-delay` refuses a value under `3m` or one it cannot read as a duration. If you write one into `~/.rimz/config.toml` by hand, or if `~/.rimz/config.toml` cannot be read or parsed (including a non-string value such as `auto-approve-delay = 180` or a syntax error elsewhere in the file), room entry warns and still opens, and RimZ presses nothing until you fix it: it never falls back to `"5m"`, so every prompt stays in the pane for you. An edit takes effect within a few seconds with no restart, including for prompts already open.

Delayed auto-approve uses multiplexer client arrivals, leaves, and per-client input clocks on every platform. Arriving at or leaving the agent's own pane at or after the prompt opens restarts the delay from that transition, and at press time a client viewing the pane (or an unplaced viewer) holds and restarts the delay from its latest input instant when that input is newer than `auto-approve-delay`, while a fresh focus jump or a viewer change the host has not yet observed restarts from the sample time (when multiple holds apply, the latest instant wins). A client that merely stays on the pane without input does not hold or restart the clock, so watching a prompt without touching anything for the full delay lets RimZ press it in front of you. What counts as input is the multiplexer's own client clock: on tmux, `client_activity` advances at client creation, resume from suspend or lock, keys (including from a read-only share), terminal bracketed paste, terminal focus-in and focus-out reports (RimZ enables `focus-events` by default), mouse clicks and drags, and bare mouse motion when a pane app or tmux option turns on any-event tracking; on Zellij, the presence plugin records non-motion, non-CLI user actions about a second behind input. Before a Zellij client has any counted action, it has no input clock, so arrivals at and leaves from the pane govern its delay. Only the agent's own pane counts: marking its card read (`m`, `U`, or dwelling in the sidebar's tab) or visiting the pane of a subagent it is waiting on does not restart the clock. Delayed presses are dispatched by the room's sidebar host, so no press is dispatched while a room has no sidebar host (an already-spawned helper has no host-liveness gate). When a sidebar host starts or returns while a prompt is already open, that prompt's delay clock starts at observation rather than from when the prompt originally opened. RimZ learns arrivals, leaves, and input clocks from the multiplexer's own client data, so activity counts in a tab with no sidebar and with the sidebar closed, as long as a sidebar somewhere in the room keeps its host running. Unreadable client views or a hook still waiting to be applied fail closed and retry without restarting the delay clock. Granted repository Markdown definitions can set `mode: auto-approve`, and granted project loop tasks in `.rimz/config.toml` can request `--auto-approve` or `<kind>-auto-approve`.

#### Environment at launch

Agents receive their launch cwd and the kind of shell their commands run under (`zsh`, `bash`) by default, so they can start with their environment in view. A worktree launch also learns its base branch, when recorded, and where the primary checkout is. Current git state is left out of the launch text: it can change between launch and the agent's first turn. To omit these optional environment bullets for your machine, set this in `~/.rimz/config.toml`:

```toml
[agents]
env-reminder = false
```

Claude and Codex agents get the facts that change instead with the prompt. The first prompt of each conversation, and each stage notice a team member receives, carries the current branch, the short status, and the last five commits, and for a team member the team's memory files as they are at that moment. The text you typed is recorded unchanged. This travels through RimZ's hooks, so a Claude or Codex agent whose account has no RimZ hooks installed, or whose Codex hooks are not yet trusted, is treated like the other agents: they keep the memory-file list in their launch text and read git themselves. To put the list back at launch for Claude and Codex as well and send nothing with the prompt:

```toml
[agents]
runtime-env = false
```

Both `runtime-env` and `env-reminder` are machine settings; a project's `.rimz/config.toml` cannot change either, and a project `[agents] env-reminder` key is ignored with a warning pointing to `~/.rimz/config.toml`. With `env-reminder` off, team members still receive cwd and their memory-file listing, and a shared language server still appears when the launch has the [MCP `lsp` tool](#rimz-tools-over-mcp) or the [skill policy](#skills) makes `rimz-lsp` callable. `rimz agents explain <spec> --prompt` shows the reminder before launching. See [launch reminders](../internals/harness/fleet.md#launch-reminders) for the full reminder.

To inject process environment variables into an agent at launch, use `env` in a home Markdown definition ([Profiles](#profiles), including harness bases such as `~/.rimz/agents/claude.md` for every RimZ-started launch of a kind) for per-machine settings, or `[[agents]]` `env` in `<repo>/.rimz/config.toml` ([Project config](#project-config)) for shared trust-gated project settings. Home definition `env` layers above project `[[agents]]` `env` and below RimZ's own pins and account homes.

#### Agent shell

Agents launch through your login shell, so its startup files set their PATH and environment. The commands a model writes usually assume bash, though: under zsh, an unquoted `$files` stays one word and an unset list behaves differently, so runs fail or get redone. To run every agent under one shell while your own shell panes keep yours, set this in `~/.rimz/config.toml`:

```toml
[agents]
shell = "bash"
```

Each launch then runs its wrapper under that shell and sets `SHELL` and `CLAUDE_CODE_SHELL` to the resolved path, so a provider that picks its tool shell from either uses it too. Claude Code honours them only for bash or zsh: under fish its tools fall back to zsh or bash ([Claude's tool shell](../externals/agent-adapter/claude-reference.md#tool-shell)). Use the name or full path of an installed bash, zsh, fish, or sh-family shell. A bare name is looked up once on the starting process's PATH when a new room session is born, and the room saves the hit without following symlinks. When a scheduled loop run starts the room, it instead clears any saved lookup so each launch uses its own PATH; `rimz loop fire` still saves it. Live re-entry and reload keep the room's choice. A full path pins that shell, and changing to a full path reaches the next launch without a restart. If the room has no saved lookup for the current name, or the saved path is no longer a file, each launch looks the name up on its own PATH instead. Relative paths containing a slash, missing binaries, `false` or `nologin`, and csh and tcsh refuse every launch with the fix rather than quietly falling back to your shell. Room start warns and records a configuration problem instead of refusing the room; a failed lookup saves nothing. Remove the line to go back to your login shell.

Bash runs as an interactive non-login shell (`bash -i -c`), so it reads `~/.bashrc`, not `~/.bash_profile`: put the PATH entries that find your provider CLIs in `~/.bashrc`. A supervised run (`rimz agents -p`) looks the provider up under the configured shell before it starts, so an entry only `~/.bash_profile` sets fails there, naming the provider.

This key is machine-only: project config cannot override it, so a repository cannot choose which shell runs its agents. `rimz agents explain claude --prompt` shows the wrapper, the two keys, and the `- shell:` line before launching.

#### Routine RimZ commands

Claude, Codex, Antigravity, and Grok can otherwise pause for permission just to coordinate with another agent. RimZ defaults `allow-routine-rimz` to `true`. For Claude, it adds curated command permissions and the launch's scratch/shared directories through `--settings`, plus auto-mode context describing those commands and directories. Your Claude settings are preserved; RimZ does not edit `~/.claude/settings.json`. For Antigravity, it adds `command(<prefix>)` rules for the same curated prefixes into the launch's one `--settings` document without editing `~/.gemini/antigravity-cli/settings.json`, removing the permission prompt and letting sandbox-bypassing calls run outside agy's terminal sandbox without asking (without excluding default calls from that sandbox). For Grok, it adds `--allow Bash(<prefix>:*)` arguments for the same curated prefixes on the launch command line without editing `~/.grok/config.toml`. For Codex, `rimz hooks install` writes the same command prefixes into `$CODEX_HOME/rules/rimz.rules` (`~/.codex/rules/rimz.rules` by default); matching commands run unsandboxed without Guardian review. The file is shared by named accounts, including standalone accounts. See [permission modes](./fleet.md#set-a-permission-mode) for what this covers.

The switch also lets Claude, Codex, Antigravity, OpenCode, and Grok agents call the [RimZ MCP tools](#rimz-tools-over-mcp) without asking: Claude through a `mcp__rimz__*` permission in its `--settings`, Codex through the server's `default_tools_approval_mode`, Antigravity through `mcp(rimz_tools/*)` in the launch's `--settings` whenever the launch serves RimZ's MCP server, OpenCode through an allow per served tool (`rimz_<tool>`) in the `permissions` of the launch's inline config, and Grok through `--allow MCPTool(rimz__*)`. Every command those tools stand for is already on the curated list.

The curated commands include `rimz packs list`, `rimz packs show`, and `rimz packs diff`, not pack mutations or the bare `rimz packs` spelling. They also include `rimz notes add` and `rimz notes list`, so a sandboxed agent can save a note to `~/.rimz/notes/` outside the room directories its sandbox may write. The [complete prefix list](../reference/agent-support.md#permission-modes) is shared by Claude, Codex, Antigravity, and Grok.

The switch also covers your installed `rimz-*` skills in Claude's skill directory, the RimZ library, or packs, in that precedence order with owned links skipped. Only exact directory names with a `SKILL.md` receive rules, never a wildcard grant. Turning it off does not remove the permissions from a profile's own `skills:` list.

To opt out, set this in `~/.rimz/config.toml`:

```toml
[agents]
allow-routine-rimz = false
```

This key is machine-only: project config cannot override it. It applies to every RimZ-launched Claude, Antigravity, OpenCode, and Grok agent, including subagents, restarts, resumes, and Claude or Grok forks, under host, scoped, or sandbox isolation and in every permission mode. For Codex, switching it off removes the managed rules file at the next `rimz start` consent or `rimz hooks install`; `rimz hooks uninstall` removes it too. Your own unmarked file is left alone during preview and install, never replaced or removed; your own rules still apply. For Antigravity, RimZ saves no permission rule in `~/.gemini/antigravity-cli/settings.json`; `rimz start` consent or `rimz hooks install antigravity` strips any leftover saved `mcp(rimz_tools/*)` rule from the default account, and `rimz accounts add antigravity <name>` strips it for each named account whose settings hold the rule. OpenCode receives only the allows for RimZ's MCP tools, and other providers receive no routine permission rules. `rimz agents explain claude`, `rimz agents explain antigravity`, and `rimz agents explain grok` show the launch settings without starting an agent; `rimz hooks install --dry-run codex` previews Codex's file changes.

#### RimZ tools over MCP

The `rimz-*` skills teach an agent RimZ commands it runs through its shell, and a model can get their flags, quoting, or exit codes wrong. So every Claude, Codex, Antigravity, OpenCode, Pi, and Grok launch also starts `rimz mcp serve`, a small MCP server that offers the language-server queries, waits, listing, awaiting, and ending what the agent started, the agent's own stop, compaction and tuning, and notes as typed tools. Each tool call does what the matching `rimz` command does, as that agent, and answers with data the agent can read field by field, except `lsp`, which answers the text `rimz lsp` prints, `blackboard_record`, which answers one line naming the section and the role it recorded, and `guide`, which hands the agent a longer usage guide (the `rimz watch` condition grammar) only when it asks, so the text is not in its context on every turn. On Antigravity the server is an entry of the rimz plugin that `rimz hooks install antigravity` writes, on Pi the installed `rimz.ts` extension registers it, and on Grok `rimz hooks install grok` writes `[mcp_servers.rimz]` in `config.toml`; each launch tells the server what to serve through its environment. The [`rimz mcp` reference](../reference/cli/mcp.md) lists the tools, the arguments RimZ adds to each launch, and the cases it does not handle.

A profile that writes `capabilities:` chooses RimZ's capabilities in that list ([capabilities to tools](../reference/definitions.md#capabilities-to-tools)), and its `mcps:` list then names only your own servers. Otherwise a profile's `mcps:` list narrows it: `mcps: [rimz-lsp, github]` keeps only the language-server tools and your own `github` server, and `mcps: []` turns MCP off for that agent, except that a role seat of a staged team is still handed RimZ's server with the board tools and a launch with an answer schema is still handed it with `submit`. On Codex the list switches off only the servers your `config.toml` and the selected profile file define. On Pi and Grok it leaves your own servers alone: they load every server they configure, and a list without `'*'` warns at launch. A list holding `'*'` keeps every server, which is the way to mark one without narrowing the rest: `mcps: ['*', 'rimz:always']` loads RimZ's tools into the agent's context up front, and `:deferred` leaves a server's tools behind the provider's tool search until the agent looks for them. Quote `'*'` in a Markdown definition, and write a mark with no space after the colon. `rimz mcp tools` prints what each tool costs in context, and the [`rimz mcp` reference](../reference/cli/mcp.md#the-mcps-profile-key) says which marks each provider applies; the agent launches without a mark its provider cannot apply, and `rimz agents explain <profile> --mcps` says which and why. To keep the server out of every launch, set this in `~/.rimz/config.toml`:

```toml
[agents]
rimz-mcp-server = false
```

When a launch serves a capability's tools, the model is not offered the skill of the same name (`rimz-lsp`, `rimz-shell`, `rimz-watch`, `rimz-subagents`, `rimz-agents`, `rimz-teams`, `rimz-workflow`, `rimz-loop`, `rimz-message`, `rimz-ask`, `rimz-notes`, `rimz-control`), so the same commands are not described to it twice. The skill is withheld the way an unlisted skill is, even when the profile's `skills:` list names it: on host Claude and in scoped mode you can still invoke it yourself, while on host Codex it is disabled, your own `$rimz-shell` included. Host Antigravity and host Pi have no per-launch skill switch, so there the model keeps the skill beside the tools, and OpenCode and Grok, which cannot mark a skill user-only, keep it on the host and in scoped mode. A launch keeps its provider's own question picker beside `rimz-ask` on launch, resume, and fork (where its `tools:` or `capabilities:` list does not omit it). Only a launched subagent or a team seat other than its leader loses the question tool on every base, since neither reaches you: Claude denies `AskUserQuestion`, Codex switches off its blocking `request_user_input`, a fresh Antigravity agent file leaves out `ask_question`, and Grok merges `AskQuestion` into `--disallowed-tools`. A launch that serves no RimZ tools (`rimz-mcp-server` off, `mcps: []` off a staged team's role seat and with no answer schema, a profile's Codex `-c` override that switches the `rimz` server off, or a provider other than Claude, Codex, Antigravity, OpenCode, Pi, and Grok) keeps every skill.
This key is machine-only: project config cannot override it. With it off, a profile's `mcps:` list still filters your own servers, except on Pi and Grok. `rimz agents explain claude --mcps` shows, without starting an agent, the servers a launch gets, the skills it hides, the tools and their load modes, then the full text of RimZ's tools as the agent reads it.

That text (the server's instructions, each tool's description, and each guide) is Markdown built into `rimz`, and you can try your own wording without a rebuild: a file at the same path under `~/.rimz/mcps/` replaces the built-in one. `~/.rimz/mcps/rimz-shell/shell.md` replaces the description of `shell` for every agent launched afterwards, while an agent already running keeps the text it started with, unless its provider restarts the server inside the session ([details](../reference/cli/mcp.md#replace-the-wording)). `rimz agents explain claude --mcps` marks each part that comes from your file with its path. A file RimZ cannot use (empty, over a provider's size limit, or at a path RimZ has no file for) never stops a launch or removes a tool: the agent gets the built-in text, and its pane shows a warning naming the file before the agent starts. The [`rimz mcp` reference](../reference/cli/mcp.md#replace-the-wording) lists every path and limit.

#### Subagent launches

```toml
[agents.subagents]
timeout = "30m"
warn = ["10m", "5m"]
grace = "5m"
linger = "10m"
```

This table holds the defaults for [`rimz subagents`](../reference/cli/subagents.md), the agent-only doorway and the one launch path that creates a parented child. To give a child time to report instead of losing its work, supported providers receive warnings before the 30-minute work deadline. RimZ asks the child to stop at that deadline and allows five more minutes for reporting, then stops it with its result so far as a partial response. Each launch can override `timeout`, `warn`, and `grace`, and a subagent definition's `timeout:` replaces the timeout for its children; the [deadline reference](../reference/cli/subagents.md#configure-the-deadline-ladder) covers delivery support and how to disable warnings or grace. `linger` (default `10m`, at least `1m`) keeps a finished interactive child's pane open while it rests unfocused after its report is queued or joined, and is read from `config.toml` when the wrapper checks. A subagent cannot launch agents or subagents of its own.

A child's own preset is Markdown, in `subagents/<name>.md`. This table holds only the doorway defaults.

### Worktrees

```toml
[agents.worktree]
dir = "../{repo}-worktrees"
# base = "head"
```

`rimz worktree` and `rimz agents --worktree` create their Git worktrees under `dir`. A relative path resolves from the main checkout's root, and `{repo}` expands to that root's basename.

`base` is the ref a new branch starts from. Unset, [team launches](../reference/cli/teams.md#launch-a-team) branch from the remote default branch fetched at launch, while `rimz worktree new` and non-team agent launches use the main checkout's `HEAD`, unless the launch passes `--from-trunk`, which takes the team default. Explicit `head` selects that local `HEAD` for every launch without fetching. `fresh` selects the remote-tracking ref of the repository's default branch (`origin/HEAD`, then `main`, then `master`): team launches and `--from-trunk` launches fetch it first, other commands use the last-fetched tip. Any other string is handed to Git as a ref without fetching. These settings read the main repository, even when you launch from one of its linked worktrees, so `head` means the main checkout's branch, not the branch under your cursor.

For machine-specific setup that needs a command rather than a file copy, two optional keys live under `[agents.worktree.hooks]`:

| Key | Default | Value |
| --- | --- | --- |
| `created` | unset | A `sh -c` command to prepare each fresh tree after seeding. |
| `removed` | unset | A `sh -c` command to clean up after each tree is removed. |

Empty or whitespace-only commands are refused; remove a key to disable it. Both are settable and gettable with `rimz config set|get agents.worktree.hooks.created` or `agents.worktree.hooks.removed`. The [hook workflow](./worktrees.md#prepare-the-tree-with-a-hook) covers ordering, failures, and the script environment.

Seeding files into a new worktree and sharing directories by symlink are repo-level concerns that ride on committed files; they are in the [worktrees guide](./worktrees.md).

### Team signal bindings

A role's `signals` array declares which events wake it. The workflow is [teams → send events to the responsible role](./teams.md#send-events-to-the-responsible-role); this is the field. Inside a role mapping in `teams/forge.md`:

```yaml
signals:
  - signal: ci.failed
    match: {branch: feat-x}
    prompt: Read the failed job and repair it.
```

Each entry is either a bare selector string or a mapping that must carry a `signal` selector, and the role containing it is the receiver. A selector is an exact name or a family such as `ci.*`. Optional `match` is a map of string values that must all equal a top-level field of the event payload, except that `"*"` accepts any value when the field is present. Optional `prompt` is appended verbatim after the event evidence RimZ delivers. An `agent.*` binding additionally requires `match.handle` or `match.session` naming another agent, not a wildcard. A binding that does not check out fails team preparation and stays visible in `rimz teams show`.

Scope comes from where the member is working. CI and PR bindings default to that member's worktree, and team signals default to its cohort. Launching from a fresh root checkout with implicit CI or PR scope is refused before anything happens, because nothing would narrow the match: launch with `-w <worktree>`, work from a linked worktree, or give an explicit branch or path in `match`. To give one role project-wide coverage, use `match: {branch: "*"}` for every checkout RimZ watches and every branch a task holds, or `match: {team: "*"}` for every cohort. Quote the wildcard in YAML. The [loop reference](../reference/cli/loop.md#signals) owns the matching rules. `rimz teams show` keeps the declarations and the live registrations in separate lists, and a registration disappears when the session ends, is lost, or is stopped.

A team definition file in `.rimz/teams/<name>.md` is hashed whole as a `team:<name>` trust item, so changing any role's signal bindings, selectors, matches, or prompts moves that team item to `changed` until you run `rimz trust grant team:<name>` (or `rimz trust grant`).

## loop.toml: scheduled tasks

### Loop tasks

```toml
default-timeout = "2h"   # the timeout `rimz loop add` writes on a shell task when --timeout is absent

[tasks.morning]
kind = "agent"
target = "claude"
args = ["summarize what landed on main since yesterday"]
root = "/home/you/code/app"
cron = "0 7 * * 1-5"     # five-field cron in the configured timezone: 07:00 on weekdays

[tasks.watchdog]
kind = "shell"
args = ["sh", "-c", "cargo test 2>&1 | tail -n 50"]
root = "/home/you/code/app"
timeout = "20m"
cron = "*/15 * * * *"
max-strikes = 3
```

Loop tasks live in `~/.rimz/loop.toml` under `[tasks.<name>]`. Shared project tasks take the same shape in `<repo>/.rimz/config.toml`, where each row is its own `task:<name>` trust item and needs both `rimz trust grant task:<name>` (or `rimz trust grant`) and a machine-local `rimz loop enable <name>` before it runs unattended. The scheduling model (the triggers, the commands, the strikes) is the [loops guide](./loops.md); this section is the field shape, and [`rimz loop add`](../reference/cli/loop.md#add-a-task) writes every field for you.

`default-timeout` is the cap `rimz loop add` writes to a new shell task when you pass no `--timeout`; a workflow, agent, or team task takes no `timeout`, since its launch bounds itself. It takes a positive `s`, `m`, `h`, or `d` duration, defaults to `2h`, and `rimz config set loop.default-timeout 3h` writes it; `0s` is refused. Changing it changes later adds, never a stored task.

A task is one trigger and one launch:

- `kind` says what each fire launches: `shell` (the default when `args` is present and `kind` is not), `workflow`, `agent`, or `team`. A shell task's `args` is the argv each fire runs, word for word with no shell, and `timeout`, which it requires, caps it: exit `0` ends the fire `completed`; any other exit, a signal, or the timeout ends it `failed`. A workflow, agent or team task names its workflow, profile or team in `target`, and its `args` are the arguments each fire passes to `rimz workflow run`, `rimz agents` or `rimz teams launch`; such a task refuses `timeout`. `worktree` names the RimZ-owned worktree every fire runs or launches in, created from the configured base when it is missing, as `rimz loop add -w <name>` stores it. What each kind's fire does is in [what a task launches](../reference/cli/loop.md#what-a-task-launches).
- The trigger is `cron`, `fire-at` (an RFC 3339 instant such as `2026-06-01T07:00:00Z`, fired once, as `rimz loop add --at` stores it), or `when` with `for`; `repeat = true` keeps a `when` task after it fires. An interval is a `cron` expression (`*/15 * * * *` for every 15 minutes). A task that sets `every`, or `signal` or `match` (which only a team's [signal bindings](#team-signal-bindings) store), is refused. `provider` and `account` name whose usage windows a `window.*` condition reads, and pick no login.
- `root` is the project whose room hosts the task, and `each-worktree = true` evaluates the trigger and fires in each RimZ-owned worktree. `label` is a short description.
- `overlap` chooses what a busy repeating clock or condition task keeps: `skip` (default), `coalesce`, `queue`, `replace` (stops the active run or launch and starts the newest trigger once nothing it launched is alive), or `allow` (an agent task launches at every trigger beside what earlier fires left alive). `overlap-limit` bounds a queue, defaults to `10`, and must be at least `1`. Both are refused for one-shots. See [overlapping triggers](../reference/cli/loop.md#overlapping-triggers).
- `once-per-checkout = true` makes scheduled fires succeed at most once per checkout: a fire that did not fail (a command that exited `0`, a workflow run that ended done, an agent or team that launched, a `-p` launch whatever its run does after) is remembered until `rimz loop remove` clears the memory, and a failed or canceled one is not ([launch memory](../reference/cli/loop.md#launch-memory)). It defaults to `false`; `rimz loop add --once-per-checkout` writes it, and refuses it on a one-shot.
- `max-strikes` disables the task after that many consecutive failed fires. It defaults to `3`, and `0` turns the strike gate off. `rimz loop enable` clears the counter, which is machine-local.

A task takes no other key. A task holding one refuses alone, naming the key and the fix for its store: delete and re-add with `rimz loop add` for machine or state rows, or edit `.rimz/config.toml` or rewrite with `rimz loop add --project` for project rows ([where tasks are stored](../reference/cli/loop.md#where-tasks-are-stored)); the other tasks in the file load and fire, `rimz loop list` shows the refused one as `✗ invalid`, and `rimz loop show <name>` prints the reason. A task an older RimZ wrote with a `command` key is refused the same way: rewrite it with `rimz loop add` (with `--project` for a project task) and the kind flag it launches, and run `rimz trust grant task:<name>` (or `rimz trust grant`) for a project task whose edited row moves that item to `changed`.

Four rules apply when you edit the file by hand:

- `cron` resolves in the top-level [`timezone`](#sidebar-rendering), falling back to the system zone when it is unset.
- A machine task carries a `root` that must be absolute after expanding `~` or `~/` against `HOME`. `rimz loop add` writes an absolute path. A missing, empty, or relative root skips the task at load with a warning until you set an absolute root or remove the task with `rimz loop remove <NAME>`; a relative root is never resolved against the reading process's directory.
- A project task runs at the project root implicitly (or in `worktree`, or across RimZ-owned worktrees with `each-worktree = true`) and must repeat (`cron`, or `repeat = true` beside `when`), because a repository cannot delete its own one-shot row. It accepts `when` with `repeat = true`, `for`, and `each-worktree`. Machine-state keys (`root`, `dir`, `deadline`, `wait`, `wait-meta`, `watch`, `expires`, `loop-task`, `booked-by`, `booked-tier`) on a project row are stripped and ignored with a warning rather than failing the row or the file, while a row with a one-off or invalid trigger refuses alone without blocking sibling tasks.
- `rimz loop add --project` writes the task into `.rimz/config.toml`. `rimz loop remove` and `rimz loop rename` reach a project task too. How trust and `rimz loop enable` gate a project task, and which task wins a name clash, are in [project tasks](../reference/cli/loop.md#project-tasks).

Tasks that fire once, and the shells and watches agents arm with `rimz shell` and `rimz watch`, never land in `loop.toml`. They belong to the room, and [where tasks are stored](../reference/cli/loop.md#where-tasks-are-stored) names their file.

## theme.toml: appearance and pets

The sidebar's palette, glyphs, animations, color depth, color stops, and pets all live in `theme.toml`, and the [theming guide](./theme.md) documents them in full. Three settings are worth naming here because they change what the sidebar does rather than how it looks.

### Pets

```toml
[theme.pets]
enabled = false
pet = "rocky"
glyphs = "auto"
# cell_aspect = 2.5
voice = true
```

An opt-in animated companion in the provider dashboard. Answering yes to the pet question in `rimz setup` writes `enabled = true` with the default `rocky`. Picking one and feeding it a sprite sheet is the [pets guide](./pets.md).

| Key | What it does |
| --- | --- |
| `enabled` | Turns the dashboard pet on. |
| `pet` | Selects a built-in, HTTPS, local-sheet, or petdex pet. |
| `glyphs` | Chooses `auto`, `pixel`, or `sextant` rendering. `[theme.display] pixel = "off"` overrides a pixel choice. |
| `cell_aspect` | Overrides the terminal's cell height-to-width ratio for sextant correction. Set it for a tall or short font under Zellij: `rimz config set theme.pets.cell_aspect 2.5`. |
| `voice` | Toggles the canned captions a pet shows when its action changes. |

### Sidebar bands

The agent card's context meter and the provider budget bar interpolate across color stops you can tune, in `[theme.display.context_meter]` and `[theme.display.budget_bar]`. The context meter defaults to the effective auto-compaction point when known, including provider-capped native points (Codex's own point when RimZ sets none, OpenCode's predicted default point) and RimZ-enforced ceilings such as Antigravity's recorded line; `scale = "window"` restores a window-scaled meter while keeping the published-capacity label ([meter settings](./theme.md#meter-color-stops)). `[theme.display] pixel` is the master kitty-graphics switch for pets, context meters, provider budget bars, and provider logos, `auto` or `off`. The model, the terminal requirements, the fallbacks, and the shipped numbers are in [theme → display](./theme.md#display).

### Provider dashboard

Which providers appear on the dashboard, in what order, and with what brand styling comes from `[theme.display] provider_tabs`, `provider_list`, and `max_provider_blocks`, plus `[theme.providers.<kind>]`. The layout is in [theme → display](./theme.md#display) and the styling fields in [theme → provider styling](./theme.md#provider-styling).

## Project config

`<repo>/.rimz/config.toml` is committed, and it declares the workspace settings a team shares: each granted `env:<kind>` item injects its `[[agents]]` `env` table into that agent's process at launch (below home definition `env` and above shell startup files), each granted `lsp:<name>` loads its `[lsp.servers.<name>]` row, each granted `account:<provider>` applies its `[accounts]` entry, and each granted `task:<name>` loads its `[tasks.<name>]` row for `rimz loop`. Shared repository agent profiles, subagent profiles, teams, and traits live beside it as Markdown files under `<repo>/.rimz/{agents,subagents,teams,traits}/*.md`, using the same Markdown format as `~/.rimz/` ([repository tier](../reference/definitions.md#repository-tier)).

```toml
[[agents]]
name = "claude"
env = { CLAUDE_CODE_DISABLE_AGENT_VIEW = "1" }

[accounts]
claude = "work"

[tasks.morning-triage]
kind = "agent"
target = "codex"
args = ["triage yesterday's failing CI runs and open one issue per distinct cause"]
cron = "0 8 * * *"
```

Removed project keys (`[[hooks]]`, top-level `[env]`, `[[agents]] launch_command`, `[agents] env-reminder`, `[layout]`, `[agents] git-reminder`, and `[agents] max-launch-depth`) are ignored with a warning and create no trust item. RimZ's own [`.rimz/config.toml`](../../.rimz/config.toml) is a working example of project tasks; its repository sync task assumes push rights on the remote.

A key no project reader reads is ignored, and room entry, `rimz trust status` and `rimz trust grant`, and `rimz doctor` warn about it by its dotted path in every state, while the room still opens (`rimz loop list` and `rimz loop show` also warn on ignored machine-state keys on repository task rows). A key only the per-machine config reads, such as `[tiers]`, `[models]`, `[lsp]` memory-policy keys, `[throttle]`, `[middleware]`, `[keys]`, `[accounts.capacity.*]`, or `[agents] placement`, gets a warning that says to set it in `~/.rimz/config.toml`; removed keys name their removal or replacement, task-row machine-state keys (`root`, `dir`, `wait`, `wait-meta`, `deadline`, `expires`, `watch`, `loop-task`, `booked-by`, `booked-tier`) are stripped with a warning, and `[agents.profiles.<name>]` gets one that says to declare repository profiles as `.rimz/agents/<name>.md`. Retired `[profiles.<name>]`, `[subagents.profiles.<name>]`, and `[agents.teams.<name>]` rows in `.rimz/config.toml` are not loaded: an unclaimed row refuses by name with its `.rimz/<dir>/<name>.md` destination, while a row superseded by a matching `.rimz/` Markdown file prints a superseded unread-key notice ([migrating repository TOML rows](../reference/definitions.md#migrating-repository-toml-rows)). Refused repository task rows report their name and reason in `rimz trust status` and `rimz trust grant`, `rimz doctor`, and `rimz loop list` and `rimz loop show`, and the closed-room loop timer records a `loop_project_tasks_failed` diagnostic warning visible in `rimz doctor`. Unreadable repository definition and workflow files also warn in room entry, `rimz trust status` and `rimz trust grant`, and `rimz doctor`. Two other cases stay on their own reports: a key inside a value of the wrong type in a retained table (such as `[lsp.servers.rust] extensions = 123`), which the launch load reports once that item is granted, and an unknown key inside a task row, which refuses that task row alone.

Because `.rimz/config.toml`, `.rimz/{agents,subagents,teams,traits}/*.md`, and claiming workflow folders under `.rimz/workflows/<name>/` (non-dot UTF-8 folders holding `workflow.js` or `workflow.toml`) can name commands to run or shape launches, each entry is an independent trust item (`<kind>:<name>`) hashed whole: every task row, language server row, per-kind agent env set, per-provider account selection, repository Markdown definition file, and claiming workflow folder. A clone holds every item as `new` until you run `rimz trust grant` (for all pending items) or `rimz trust grant <kind>:<name>` (for one item), even when a repository ships only `.rimz/{agents,subagents,teams,traits}/` or `.rimz/workflows/` with no `.rimz/config.toml`. A held (`new`, `changed`, or `unreadable`) repository item refuses any launch, task run, or workflow start that names or statically reaches it, printing `rimz trust grant <kind>:<name>` without stepping aside for a same-named home or pack definition, workflow, or task (a held language server warns and stays inert while machine servers keep running, refusing when named directly in `rimz lsp --server`). `rimz loop list` shows each held project task as `⊘ needs trust`, `rimz loop show` prints its hold state with review and grant commands, and `rimz trust` prints each item's effective privilege plus a diff for every `changed` item so you grant knowing what you are approving.

Granted repository Markdown definitions under `.rimz/{agents,subagents,teams,traits}/` follow one-way naming: repository profiles, subagent profiles, teams, and repository workflows resolve repository definitions ahead of home and pack definitions (and may extend home or pack definitions, including self-name `extends:` to layer on top of a same-named home or pack definition, or bind home and pack profiles on team roles), while home and pack definitions and machine workflows stay isolated from repository names. Once granted, repository Markdown definitions accept the same frontmatter keys as home definitions (`isolation`, `mode: auto-approve`, `mode: yolo`, `allowed-tools`, `tier:`, `subagents:`, and `model: inherit` under `.rimz/subagents/`), with two limits: written `env:` is refused (inherited home `env:` still merges), and a repository cannot declare a harness base (`.rimz/agents/<kind>.md` refuses). Symlinks under `.rimz/` must stay inside canonical `.rimz/`, and workflow entry symlinks (`workflow.js`, `workflow.toml`) must stay inside their workflow folder; escaping or dangling definition, workflow-folder, or workflow-entry symlinks are refused with a warning without reading their targets, and non-entry escaping symlinks inside a claimed workflow folder are recorded by link target without reading and refused at load and run. Each repository item isolates read failures to its own scope so one broken or unreadable definition file, workflow folder, or `.rimz/config.toml` never prevents home or pack items or unaffected repository items from working, and room-entry warnings, `rimz trust`, and `rimz doctor` report every broken or unreadable file by its `.rimz/` path. The threat model is [security and trust](./security.md), and per-item hashing, static reach, and launch-time enforcement are in [trust.md](../internals/harness/trust.md).

### Expected packs

A teammate cloning your project may not have the packs its workflow uses. Declare them in project config so the next `rimz start` or `rimz attach` tells them what is missing:

```toml
[packs]
expect = ["crew/crew", "skills/essentials", "github:acme/tools/lint"]
```

Each entry names one pack: `crew/<pack>`, `skills/<pack>`, or `github:<owner>/<repo>/<pack>`. Bare source names, URLs, and refs are not accepted. Any installed pack with that name satisfies the expectation, whether linked or Git-installed, even if its items are excluded.

Room entry prints one warning per missing pack with its `rimz packs install <spelling>` command, and keeps the warning for `rimz doctor`. Review and run the install yourself; RimZ installs nothing automatically. Remove an entry when the project no longer expects that pack. Malformed entries warn and are skipped; an `expect` value that is not an array of strings is skipped as a whole, with a warning, without preventing the room from opening.

Expectations are not trust items and read even when every item in the repository is held, because they run no commands. Editing them never changes any item's digest or invalidates any grant.

## Moving from the XDG roots

Earlier releases split RimZ across four XDG directories. RimZ reads only `~/.rimz/` now and does not move the old roots for you. `rimz doctor` lists all four old roots when present: config, state, data, and cache. Its fix says to move the contents of the first three into the home and delete the obsolete cache. `rimz start` and `rimz attach` warn and open the room when a config, state, or data root exists but `~/.rimz/config.toml` does not; they write no template and run no first-run setup. Launches and worktree creation refuse until the move is completed, rather than falling back to built-in defaults. A leftover cache alone blocks neither command. Setting `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`, or `XDG_CACHE_HOME` no longer moves any RimZ file; `RIMZ_HOME` does.

| Old location | New location |
| --- | --- |
| `~/.config/rimz/config.toml`, `theme.toml`, `loop.toml`, `remote.toml` | `~/.rimz/` |
| `~/.config/rimz/agents/`, `subagents/`, `teams/`, `traits/`, `skills/`, `agents.d/` | `~/.rimz/` |
| `~/.config/rimz/projects/` | `~/.rimz/trust/` |
| `~/.local/state/rimz/workspaces/ws_<24hex>/` | `~/.rimz/ws/<basename>-<hex>/` |
| `$XDG_RUNTIME_DIR/rimz/ws_<24hex>/` | `$XDG_RUNTIME_DIR/rimz/ws/<basename>-<hex>/` |
| `~/.local/state/rimz/shared/` | `~/.rimz/cache/providers/` |
| `~/.local/state/rimz/*.log.jsonl` | `~/.rimz/logs/` |
| the loop arming and strike files in `~/.local/state/rimz/` | not carried over: RimZ reads neither, so strike counts start at zero and a project task you had enabled needs `rimz loop enable <name>` again |
| `~/.local/state/rimz/web-*.json` and the Zellij web config | `~/.rimz/web/` |
| `~/.local/state/rimz/builds/` | `~/.rimz/builds/` |
| `~/.local/share/rimz/accounts/` | `~/.rimz/accounts/` |
| `~/.cache/rimz/` | `~/.rimz/cache/` |

Stop every running room first, because a live room keeps writing to the old roots. Then move the machine config and the named provider accounts, which are the two things you would miss:

```sh
mkdir -p ~/.rimz
mv ~/.config/rimz/* ~/.rimz/
mv ~/.local/share/rimz/accounts ~/.rimz/accounts
```

A room's state is keyed by directory name now, so it carries over only if you move it to the name RimZ expects. To keep one, run `rimz paths` in that project and move its old directory into place:

```sh
cd ~/src/myrepo
id=$(rimz paths --json | jq -r .workspace_id)
mkdir -p ~/.rimz/ws
mv ~/.local/state/rimz/workspaces/"$id" "$(rimz paths --json | jq -r .state_dir)"
```

A project you skip starts with fresh room state at its next `rimz start`. Remove the old roots once you are done, so `rimz doctor` stops listing them:

```sh
rm -rf ~/.config/rimz ~/.local/state/rimz ~/.local/share/rimz ~/.cache/rimz
```

## See also

- [Set up your machine](./setup.md): the guided first pass, which writes most of these files for you.
- [Theming](./theme.md): everything in `theme.toml`, from the palette to the color stops.
- [Loops and schedules](./loops.md): what a `loop.toml` task actually does when it fires.
- [Security and trust](./security.md): the two places config can run a command, and what leaves the box.
- [Zellij and tmux](./multiplexer.md): configuring your own multiplexer, outside the room RimZ manages.
- [Config CLI reference](../reference/cli/config.md): every `rimz config` form, the value grammar, and what `set` refuses.
- [Definition reference](../reference/definitions.md): every frontmatter key for profiles, subagents, teams, and traits.
- [Launch middleware reference](../reference/middleware.md): module loading, globals, request, plan, and context shapes, composition, purity, limits, and results.
