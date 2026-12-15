# Provider accounts

You may use more than one Claude, Codex, Pi, Antigravity, or Grok account: a work subscription and a personal one, or a second seat you move to when the first hits its weekly limit. Claude, Codex, Pi, and Grok already support this. Claude reads its credentials, settings, and transcripts from `CLAUDE_CONFIG_DIR` (default `~/.claude`), Codex from `CODEX_HOME` (default `~/.codex`), Pi from `PI_CODING_AGENT_DIR` (default `~/.pi/agent`), and Grok from `GROK_HOME` (default `~/.grok`), so `CLAUDE_CONFIG_DIR=~/.claude-work claude` is a second, fully separate account: its own credentials, its own limits, its own transcripts.

That works for one terminal. A fleet needs each agent, child, and restart to keep the correct home too: every recorded session stays on its own account across restarts, resumes, forks, and room rebirth, and a resumed conversation never crosses outside its history pool, which a standalone account keeps in its own home. RimZ records an account on each agent. For future fresh launches, a room either pins an account or follows the project and machine defaults live. Declare each home once, then choose whether this room should stay on one account or follow your defaults, without moving running or recorded sessions.

```sh
rimz accounts add claude work          # declare the home, link it, install hooks
rimz start --account claude@work       # a room whose new Claude launches run under `work`
rimz reset --account claude@default    # rebuild the room on Claude's own home
```

## Redeem a reset credit by hand

Claude limit resets and Codex reset credits can refill your allowance before its free reset. To choose the moment yourself, preview the account first:

```sh
rimz accounts redeem codex --dry-run
rimz accounts redeem codex work
rimz accounts redeem claude --dry-run
rimz accounts redeem claude work
```

Without a name, RimZ uses the account a launch here would use. It shows that login, the credit count and expiry, the usage windows, and what spending one credit changes, then asks before spending. A Codex redemption restarts the window's clock: just before a free reset, you give that reset up for little extra capacity. The preview warns when it is near, but leaves the choice to you. Claude keeps its usual reset time; if its banked credits are not usable yet, the preview explains the hold and spends nothing. RimZ also redeems on its own at the level [auto-redeem](./loops.md#auto-redeem) sets, by default only a Codex or Claude credit about to expire. `--yes` skips confirmation for scripts; [the reference](../reference/cli/accounts.md#redeem) lists the outcome exit codes and how to check an uncertain claim. Spending a credit cannot be undone.

## Declare an account

`rimz accounts add <kind> <name>` declares a named account for `claude`, `codex`, `pi`, `antigravity`, or `grok`:

```console
$ rimz accounts add claude work
✓ claude account work created at ~/.rimz/accounts/claude/work
  shares sessions, history, and settings with ~/.claude
  RimZ hooks installed

Finish setup: log in when claude starts.
  CLAUDE_CONFIG_DIR=/home/me/.rimz/accounts/claude/work claude
```

What it does on your machine:

1. Writes `[accounts.claude.work]` to the per-machine config, `~/.rimz/config.toml`.
2. Creates the home directory, `~/.rimz/accounts/<kind>/<name>`.
3. Links the account home to the provider's own home, as `default` resolves it: every top-level entry of either home except the provider's credentials, its per-install state, and its lock and temp files. The receipt summarizes what is shared rather than listing every linked file.
4. Installs the RimZ reporting hooks through the links into the shared config, so the provider's own home gains the hooks too.
5. Prints the account home, what it shares, and whether setup needs finishing. In a project with a running room, the setup command launches the provider in that room under the new account. Otherwise, it runs the provider directly with the account's home set. Log in when the provider opens; for Codex, also run `/hooks` and trust the RimZ hooks. A rerun asks only for hook trust if still needed, and omits the setup section when nothing remains.

For Pi, run the printed setup command and type `/login` inside Pi to log into each backing provider you need.

`--home <path>` adopts a directory you already keep, such as `~/.claude-work`, instead of creating one under `~/.rimz/accounts/`.

When both homes sit under your home, the links are relative (`../../../../.claude/settings.json`), so synced dotfiles and a moved or renamed home keep working, as does a `~/.rimz` that is itself a symlink into a dotfiles checkout. Homes outside your home get absolute links. The [reference](../reference/cli/accounts.md#add) has the exact rule.

When account names distinguish seats but you want the dashboard to show their shared purpose, give them the same display label:

```sh
rimz accounts add codex team-1 --label work
rimz accounts add codex team-2 --label work
```

Either seat now titles its dashboard block `Codex · work`. `rimz accounts` keeps the real names and adds a `LABEL` column; `show` adds a label row without changing the identity in its header. A rerun with `--label` changes that field, without it leaves the label alone, and `--label ''` removes it. Labels never select an account: keep using `team-1` and `team-2` in commands. The [reference](../reference/cli/accounts.md#kinds-names-and-homes) lists the value rules and warnings.

RimZ writes no credentials. Run the printed login command once so the provider stores its own credentials in the new home. The credentials and per-install state stay per account: Claude's `.credentials.json`, `.claude.json`, `.oauth_refresh.lock`, `.last-update-result.json`, `mcp-needs-auth-cache.json`, and `rm-guard`, with its organization's `policy-limits.json` and `remote-settings.json` and their signature and stamp files, and Codex's `auth.json`, `app-server-control`, `app-server-daemon`, `packages`, `models_cache.json`, and `mention_usage.json`. So do each provider's lock and temp files, names such as `.sqlite-maintenance.lock` or `settings.json.tmp.123`; if an account still holds a link at one of those names, the next `add` or launch removes the link, leaves its target, and says so. Everything else is a link, so the account writes its sessions and transcripts into the provider's own home and reads the same settings, skills, and plugins. A change through any linked account applies to all of them, including permissions, `env`, and hook commands. A shared Codex account also launches with `CODEX_SQLITE_HOME` set to the provider's own home, unless you export that variable yourself, so its databases sit beside the sessions they index. Codex trusts hooks per account path, so run `/hooks` once in each account even though the config is shared. Claude keeps per-project trust and its MCP server list in `.claude.json`, so those stay with each account too.

Pi keeps `auth.json`, `models-store.json`, `mcp-auth.json`, and legacy `oauth.json` private, along with `mcp.log`, `crashes.json`, `pi-debug.log`, `pi-tui-debug.log`, and `pi-tui-crash.log`; dotted suffixes such as `oauth.json.migrated` and `mcp.log.1` stay private too. Its preferences and packages stay shared. Pi's shared `settings.json` holds its installation `deviceId`, so every account presents the same installation: Pi's `openai` (ChatGPT) login sends that id when you log in.

Grok named accounts are always standalone because Grok stores session history inside `agent-host/` beside live daemon state. Each named Grok account links only its shared user configuration (`config.toml`, `hooks-paths`, `trusted_folders.toml`, `keybindings.toml`, `sandbox.toml`, `hooks/`, `skills/`, `commands/`, and `rules/`) into `~/.grok`, while keeping `auth.json`, `mcp_credentials.json`, `agent-host`, `daemon`, `managed_config.toml`, `requirements.toml`, `worktrees.db`, and per-install caches private to its own home, with its own sessions, spend, and optional per-account budget. Named Grok launches and readers also ignore an exported `GROK_AUTH_PATH` so the named account resolves its own `auth.json` (`default` keeps honoring `GROK_AUTH_PATH`, and `XAI_API_KEY` and `GROK_CODE_XAI_API_KEY` stay shared fallbacks).

To keep an account's sessions and transcripts in its own home, declare it with `--history standalone`. A standalone account links only its settings: Codex shares `config.toml`, `AGENTS.md`, and `rules/`; Claude shares `settings.json`, `settings.local.json`, `CLAUDE.md`, `skills/`, `plugins/`, `agents/`, `commands/`, and `output-styles/`. Pi shares `settings.json`, `models.json`, `mcp.json`, `keybindings.json`, `trust.json`, `AGENTS.md`, `CLAUDE.md`, `SYSTEM.md`, `APPEND_SYSTEM.md`, `extensions/`, `skills/`, `prompts/`, `themes/`, `npm/`, and `git/`, but keeps `sessions/` local. Codex's rules directory includes its own “don't ask again” amendments, so those permissions are shared even when history is standalone. `rimz accounts add claude work --history standalone` on an account you already declared removes the other links and leaves what they pointed at in the provider's own home; `--history shared` links them again.

An exported `PI_CODING_AGENT_SESSION_DIR`, or a `sessionDir` in Pi's shared `settings.json`, pins every account's sessions to that directory regardless of history mode. RimZ follows the environment override but does not read `sessionDir` for spend discovery.

Rerunning `add` also migrates accounts you already declared: it leaves the config entry alone unless `--history` or `--label` updates a field, creates the home if missing, brings the links up to date, and refreshes hooks. Every agent launch on a named account brings them up to date the same way, so an entry the provider creates later is linked by the next launch. No file or directory contents are deleted. An entry only the account has, such as the transcripts of an account you used before it was shared, moves into the provider's own home. An entry both homes have stays where the provider's own home keeps it, and the account's copy moves aside to `<account home>/.rimz-aside/<UTC timestamp>/<name>`; the two are not merged, except Codex hook-trust entries. `add` prints every move. A launch warns when it moves aside one of the settings entries listed above, or a session directory, and for entries that cannot move across filesystems. Routine removed links and other moved-aside entries stay off the launch console and the agent card's warnings; `rimz doctor --audit` shows what changed and where the copies went. If one of those other entries is set aside again for the same account, doctor marks it for investigation. Merge what you need out of `.rimz-aside` by hand: sessions in there cannot be resumed, and live spend is left out of `rimz stats`, the spend totals, and today's budget count until you move them. Already recorded closed days remain in spend history, and moving transcripts aside does not start an automatic spend rebuild. A rebuild of such a day, by `rimz stats --rebuild` or after restored or synced usage reaches it, follows the remaining transcripts, so a partial day may fall while a day with none keeps its saved figure. A link whose text matches what RimZ writes stays in place. A link reaching the same existing file or directory by other text is rewritten in place, without setting anything aside or waiting for other agents or a daemon. If a Claude release saves settings by replacing a link, the next `add` or launch moves the copy aside, relinks it, and says so. A session whose directory was set aside is no longer where the provider looks for it, so its first relaunch fails once at the provider; the launch warning names where the directory went, and the relaunch after that starts fresh.

Moving a directory out from under an agent that is writing into it would split its session, so RimZ refuses to set a directory aside, or to remove the link to one after a switch to standalone, while any other agent runs on the account. The refusal names the fix: end those agents, or set the account's `history` back. A Codex remote-control daemon on the account blocks the same way only while it holds a conversation; an idle daemon does not, and keeps running. Close the conversations in the remote client and rerun about a minute later, once the daemon has unloaded them (Codex before 0.154.0 keeps a closed conversation loaded for thirty minutes), or turn the daemon off with `rimz config set remote_control.codex false`, rerun, then turn it back on. A daemon that does not report its conversations, or has conversations saved for restoration on its next start, blocks too, and the same toggle is its fix. A daemon that was running when a switch went through may keep writing history the old mode's way until it restarts, so after changing `history` on such an account, turn remote control off and back on the same way. A switch made with `rimz accounts add --history` that is refused leaves the account's mode as it was. An account home on another filesystem cannot have its entries moved; they stay in the account home with a warning. Its history then stays local too: no other account can resume it, and it is left out of the pool's spend totals and daily budget.

The account named `default` is the provider's own home and is never declared. It is whatever the provider CLI resolves for itself: `~/.claude`, `~/.codex`, `~/.pi/agent`, or `~/.grok`, unless you export `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, or `GROK_HOME` in the shell you start the room from. An export pointing at a declared account's home is ignored for `default`, including inside that account's pane. When that variable points at any declared named account's home, `add` refuses before writing anything, including on a rerun inside a room. Unset it for the command, for example `env -u CODEX_HOME rimz accounts add codex work`. Select named accounts with `rimz accounts use` instead of exporting their homes in your login shell. `rimz accounts add` refuses to declare the provider's own home, including a `--home` symlink to it, and `rimz doctor` flags an exported-home conflict.

`rimz accounts` (or `rimz accounts list`) answers whose quota a launch from here will burn, how much each account has left, and whether it is set up to launch. Providers with multiple accounts or quota readings get their own tables; this is the Claude table from a run outside a room:

```console
$ rimz accounts
Claude · v2.1.304 · $2,861.64 spent in 7d (shared by default, hooloovoo, rimio)
   NAME       PLAN        5h LEFT              7d LEFT             Fable LEFT           EXTRA LEFT  RESET CREDITS  AGENTS
   default    Claude Max   92% · 2h03m · 0.1x  89% · 2d12h · 0.2x  100% · 2d12h · 0.0x  off         -              -
●  hooloovoo  Claude Max   92% · 2h03m · 0.1x  89% · 2d12h · 0.2x  100% · 2d12h · 0.0x  off         -              -
   rimio      Claude Max  100% · 4h13m · 0.0x  98% · 5d21h · 0.1x  100% · 5d21h · 0.0x  off         -              -
```

For providers with multiple accounts, `●` marks the account a launch from where you stand uses: a room's pin, else the granted project `account:<provider>` selection, else the machine's, else the provider's own home. It applies outside a room too. `○` marks the machine default when that is a different row. A footer names the deciding layer, such as `● next launch from here (machine default)`, and adds `○ new rooms` only when that marker appears. Single-account providers need neither a choice marker nor a legend.

`PLAN` shows the plan when healthy, or the first applicable installation, setup, subscription, or login problem. A row might read `hooks untrusted` even while its quota is known; `Needs you` names the fix. When a check fails after an earlier one answered, the row keeps that answer and adds `· check failed <age> ago`; `probe failed` means no check has answered yet. Codex and Hermes agent launches from your own shell still open their trust prompts ([launch checks](../reference/cli/agents.md#the-account-check-at-launch)). Windows read what's left, time to reset, then pace. `1.0x` lasts exactly to reset; above it, the account runs dry early at that average rate. Healthy single-account providers without readings share `Other providers`; unchecked logins appear below it as `Not checked, launches proceed`. `Needs you` collects repairs even for accounts without tables. `--all` adds unhealthy and uninstalled single-account providers to `Other providers` instead of the unchecked line. The [reference](../reference/cli/accounts.md#list) explains every cell and the precedence.

When you need the home, probe age, or a closer reading of one account, use `show`:

```console
$ rimz accounts show claude@hooloovoo
● Claude · claude@hooloovoo — Claude Max · logged in · new rooms
  probed:  2m ago
  home:    ~/.rimz/accounts/claude/hooloovoo
  version: v2.1.304
  5h:      92% left · resets in 2h03m · pace 0.1x · read 26m ago
  7d:      89% left · resets in 2d12h · pace 0.2x · read 28m ago
  Fable:   100% left · resets in 2d12h · pace 0.0x · read 28m ago
  extra:   off
  agents:  0

● next launch from here (machine default)
```

Without `@name`, `rimz accounts show claude` prints all Claude accounts. Queries probe login and refresh due usage into the sidebar's caches; they neither switch accounts nor touch running agents. `--refresh` bypasses the TTLs. Use `--json` on the overview or detail command for the same [account row contract](../reference/cli/accounts.md#json-output).

Antigravity accounts work differently, because `agy` has no variable that moves its data directory. `rimz accounts add antigravity work` creates a directory under `~/.rimz/accounts/antigravity/work` (defaulting to `shared` history), and each launch runs `agy` inside a bubblewrap mount with `HOME` unchanged. That needs Linux and a working `bwrap`. When the system SSH config (`/etc/ssh/ssh_config`) includes other files, the mount view also binds a user-owned launch snapshot of it and those files, so SSH and git over SSH keep working inside the user namespace. A `shared` account runs on `~/.gemini/antigravity-cli` (sharing conversations, history, and `settings.json`, including saved permission rules) with only its own `antigravity-oauth-token` (and `installation_id` when both directories hold one) bound over the default directory's files; RimZ keeps an empty `antigravity-oauth-token` placeholder in the account directory until you sign in so a new shared pane starts signed out instead of reading the default login. Because a shared pane overlays single files onto `~/.gemini/antigravity-cli`, avoid running `/logout` on `default` or replacing `~/.gemini/antigravity-cli/antigravity-oauth-token` on the host while shared-account panes are running: unlinking the default token detaches the file mount in running shared panes, which can then read or overwrite the default login until restarted. A `standalone` account (`--history standalone`) mounts its whole directory over `~/.gemini/antigravity-cli` and keeps its own login, settings, sessions, and history; redeclaring an existing standalone account without `--history` keeps it standalone, and switching it with `--history shared` sets its old conversations and settings aside under `<account home>/.rimz-aside/<UTC timestamp>/` without merging or deleting them. On a machine where agy keeps its login in the OS keyring, every directory shares that login, so RimZ refuses to launch the named account rather than run it on the wrong one. It also refuses when an account with no saved login cannot be confirmed as signed out, for example when agy's check times out.

## Start a room on an account

To keep a room on one account per provider across restarts and changes to your defaults, pin it at start:

```sh
rimz start --account claude@work --account codex@personal
```

To set the machine default without repeating the flag, run `rimz accounts use --global codex personal` once. It checks the account's home and hooks, then writes the machine's `[accounts.use]` selection while keeping the account declarations and comments. New rooms and existing rooms following that default use it on their next launch; pinned rooms keep their account, and running agents stay where they are. The receipt says `new launches only` and counts the running agents staying on the prior account in rooms following that default. Reverse it with `rimz accounts use --global codex default`.

A room keeps its pins across starts. Without a pin, each launch follows the granted project `account:<provider>` item in `[accounts]`, then the machine's `[accounts.use]`, then `default`. Without `--account`, start writes no pin. Older rooms keep recorded named accounts as pins; their recorded `default` accounts follow live defaults unless you explicitly pin `default`. On re-entry from outside the room, `--account` can pin a provider that was following defaults, or repeat its existing pin; a different pin refuses and names `rimz accounts use` as the fix. The project selection lives in `<repo>/.rimz/config.toml`:

```toml
[accounts]
claude = "work"
```

Each entry is its own `account:<provider>` trust item, so a repository you cloned cannot quietly move your agents onto another account. A held (`new`, `changed`, or `unreadable`) `account:<provider>` item refuses launches only for that unpinned provider and prints `rimz trust grant account:<provider>`; other providers and pinned providers are unaffected. An unreadable machine `config.toml` refuses every launch regardless of provider or account pin ([when a file is broken](./configuration.md#when-a-file-is-broken)). Room start warns and records configuration problems for the sidebar and `rimz doctor`, without silently selecting another account for a later launch.

An explicit `rimz start --account` still refuses an account it cannot use, naming the fix:

```console
$ rimz start --account claude@personal
error: unknown claude account `personal`; configured: default, work; run `rimz accounts add claude personal`
$ rimz start --account claude@work
error: RimZ hooks are missing for claude account `work` at `/home/me/.rimz/accounts/claude/work`; run `rimz accounts add claude work`
```

Interactive launches check the account they launch under, `default` included: a fresh agent or team, a restart, a resume, and a fork refuse, naming the fix, when that account's home or hooks are not usable. Watched Codex and Hermes launches can instead open their hook-trust prompts, as described in [launch checks](../reference/cli/agents.md#the-account-check-at-launch). Supervised launches (`rimz subagents`, `rimz agents -p`) check named accounts too. A broken account of another provider never stops a launch; that account refuses when something launches under it. Without an explicit `--account`, the room opens with warnings and the refusal waits for the command that uses the account.

RimZ sets `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, or `GROK_HOME` on each provider process from that agent's account. A fresh launch takes the room's current account for its provider: human launches, loop tasks, and the peers an agent launches alike. A loop task's launch takes `--account` like any other launch; the task's own `--account` only names whose usage windows its conditions read ([loops](./loops.md#wait-for-room-in-a-usage-window)). There are two exceptions. A `rimz subagents` child runs on its parent's account when both are the same provider, and on the room's current account for its own provider otherwise. For a one-off switch, `rimz agents opus --account work` (also with `-p`) uses that account for one fresh launch without changing the room or falling back to another provider for availability. A restart, resume, fork, same-kind molt, subagent follow-up, or rebirth reopens each recorded session on its own account, even after the room switches; an agent launched with `--account` keeps that account on every later reopen ([switching](#change-a-rooms-account)). To move an existing session onto another account in its history pool without changing the room, pass `--account work` on `rimz agents restart @coder`, `rimz agents resume @coder` (for one closed root session, team seat, or ended launched subagent), or single-provider `rimz agents <spec> --continue` (which also starts any fresh refills on that account); the session keeps that new account on later reopens ([resume](../reference/cli/agents.md#resume-agents), [restart](../reference/cli/agents.md#restart)). `rimz agents explain @coder` prints the account that agent runs under, as `claude@work`. Every other provider has only `default` and launches as it always has.

## What the account changes

The sidebar's provider dashboard shows one block per provider, for the account the room launches under: the plan, the 5-hour and 7-day limit bars, and the credits all come from that account's home. A named account titles its block with its display label when valid (`Codex · work`), otherwise its name (`Codex · team-1`); `default` shows only the product. After pinning, unpinning, or changing a default the room follows, the block shows the new account from the next refresh on. Agents still running on the old account keep running and keep their own cards, but the dashboard does not show that account. Right after a switch to an account no room has read yet, the provider has no block until RimZ reads that account, and an account that was never logged in shows none. `rimz accounts` compares accounts across providers, one table row each ([reading the numbers](./insight.md#per-account-the-provider-dashboard)).

An account can stay logged in while its subscription no longer allows access. The [dashboard](./sidebar.md#the-provider-dashboard) and `rimz accounts` show a lapse. The overview's `PLAN` reads `lapsed` unless an installation or setup problem takes precedence. Without a setup problem, the problem line reads `plan lapsed: no Claude access` for Claude; otherwise it keeps the setup repair. The lapse problem names the account's product, so a delegated Pi login reads `no Pi access`. This is separate from a logged-out account or missing hooks, and does not change launch setup checks. API-key and Claude Console accounts never show a plan lapse: running out of API credit fails the agent's turn with Claude's own message instead.

A plan can also leave out one model while the account works on others. When a request on that model stops on a limit and the account's next usage read shows room left, RimZ remembers that the provider refuses that model on that account, until a turn on it succeeds. While it does, every agent resting on that model and account shows `failed` with the provider's sentence, RimZ types none of its messages into them and sends them no keep-warm ping, and a [model tier](./configuration.md#model-tiers) launch skips that model. RimZ never switches the model itself: switch it in the agent's pane (Claude's `/model`), or restart the agent on another account.

A day or month cap in the per-machine config's `[accounts.budget]` table follows the history: `default` and the shared accounts of a provider spend against one cap, and each standalone account has its own:

```toml
[accounts.budget]
claude = "100/day"
```

With `work` shared, a room on `work` parks when `default` and the shared accounts have spent $100 between them today. Declare `work` with `history = "standalone"` and it parks on its own $100, whatever `default` has spent. A raise or clear made while `work` was standalone stays with that account and does not follow it into the shared cap: once `work` is shared again, the next `rimz gc` drops it. The caps and what lifts a park are in [budgets](./budget.md#cap-the-room-and-the-account).

Set `budget = "300/month"` inside `[accounts.claude.work]` or `[accounts.codex.work]` to override that account's kind cap. It requires `history = "standalone"`; `/day` works there too. A month runs from 00:00 UTC on the 1st and counts API-key billing only. A shared pool containing a subscription is exempt as a whole, so isolate an API-key account from subscription history. RimZ cannot see unshared spend from other machines; the provider console's spending cap remains the hard backstop.

`rimz stats` and the spend totals read the provider's own home and every standalone account home, plus recorded closed days in `accounts/.history/`, so your spend history covers all of them whichever room you are standing in. Homes sharing the accounts folder share those recorded days too. `default` and the shared accounts of a provider are one history, so they are one spend figure: a shared account's dashboard block shows that shared spend beside the account's own plan, limits, and credits.

## Change a room's account

When you want future launches to stay on one account without interrupting running work, pin it from a shell inside the room:

```sh
rimz accounts use claude work
```

The command checks the selected home's hooks, then pins only that provider's account in the room record, even when the room already follows that account. It leaves machine and project configuration alone and reports how many running agents keep the prior account. Reverse it with `rimz accounts use --reset claude` to remove that provider's pin, or bare `rimz accounts use --reset` to unpin every pinned provider in the room at once and follow the project and machine defaults live again. Reset checks each affected provider's inherited account before writing, so a refusal leaves every pin intact. `rimz accounts use claude default` instead pins the provider's own home; `default` is an account, not a reset. Its output confirms the switch immediately; sidebar account information follows on the next refresh. Outside a room the command refuses and names `--global`, which changes the machine default instead.

New launches normally use the room's current account for their provider, including peers launched by existing agents, fresh team members, and fresh refills in a no-flag resumed team or lane. `rimz agents --account <name>` selects an account for that one fresh launch, and that session keeps the chosen account on every later reopen. A `rimz subagents` child of the same provider as its parent stays on its parent's account, so the work an agent delegates does not move when the room switches. A launch in a loop task's command picks its account as the same command does from your shell: the room's current account, unless the command passes `--account`. Resuming, restarting, forking, same-kind molting, or recovering a recorded session reopens it on its own recorded account, even after the room switches, whether that account is `default`, shared, or standalone. Only an explicit `--account` moves a session: `rimz agents restart @coder --account <name>`, `rimz agents resume @coder --account <name>`, and single-provider `rimz agents <spec> --continue --account <name>` (which also puts any fresh refills on that account) move onto another account in the session's history pool without changing the room, and each moved session keeps that account afterward. Other resume forms (`rimz agents <kind> --resume`, lane-scoped `rimz agents resume [lane]`, `rimz teams resume`, and `rimz teams restart`) refuse or omit `--account`. `default` and every shared account of a provider read one history, so `--account` can move a conversation between them. A standalone account keeps its history in its own home, so `--account` refuses to resume a conversation across that boundary, in either direction, naming both accounts. Removing an account declaration leaves its recorded sessions unable to reopen until you add the account back (`rimz accounts add`); crash recovery skips them as `account unavailable`. A running [remote-control host](./remote.md#answer-asks-from-your-phone) keeps its account until its next spawn.

Inside a room that is already running, `rimz start --account` refuses and points at `rimz accounts use`. `rimz reset --account` remains available when you want to tear down and rebuild the room instead.

A changed project or machine default changes future fresh launches in unpinned rooms without affecting existing recorded sessions, which keep reopening on their own declared accounts.

## Remove an account

```sh
rimz accounts remove claude work
```

This removes the `[accounts.claude.work]` declaration and clears the machine selection if it names that account. The home, its credentials, and its transcripts stay on disk; `rimz accounts add claude work --home <that home>` brings the account back. A room pinned to a removed account needs it added again, unpinned with `rimz accounts use --reset claude`, or pinned to another account. Rooms following the machine default move with the cleared entry; a project that still names the removed account needs its selection changed too.

If a live room pins the account, `remove` warns and names it. Add the account back, unpin it, or pin another account in that room. The warning checks room pins, not every running agent's account; an older session still needs its own account declared to reopen.

`rimz uninstall` keeps account homes too: it removes RimZ's hooks from every declared account's home and leaves `~/.rimz/accounts/` in place, whichever flags you pass it.

## See also

- [Accounts CLI](../reference/cli/accounts.md): overview columns, account details with `show`, mutation flags, and the JSON shape.
- [Configuration](./configuration.md#accounts): the `[accounts]` tables in the per-machine and project config.
- [Budgets](./budget.md): day or month account caps and how a park lifts.
