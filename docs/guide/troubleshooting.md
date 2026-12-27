# Troubleshooting

Diagnosing a room by hand means `ps`, `tmux ls`, a provider log, and a guess about which of them is lying. RimZ keeps the room's truth in one durable store, and `rimz doctor` reads it along with the machine around it in a single pass, collecting what needs your attention into a closing fix block. Run it first. The rest of this page is the symptom catalogue: what went wrong, the command that fixes it, and the guide that owns the full story.

## Start with `rimz doctor`

`rimz doctor` probes the machine, the room, and RimZ's own state: the multiplexer and whether its version clears the floor, per-machine config parsing, scoped-view support, per-agent hook status, provider accounts, scheduled loop tasks, project trust, terminal color depth, workspace and store health, the live agents, messages that failed to land, and recent incidents. Under `HOOKS`, an informational prompt-cache fallback line names installed kinds using the fallback in their static settings/defaults chain for any sign-in mode; it does not count as a finding, and an agent's own cache writes can override it. JSON always includes `prompt_cache_fallback` with its configured value (`off`, `infinite`, or a duration) and sorted kinds. A normal run changes no RimZ state and starts, stops, or moves no room agents. It may briefly start configured language servers to check startup, then terminate those probes; a server may write its own files. Only `--clear` writes a history watermark and `--output` writes the report to the named file.

```sh
rimz doctor
```

The report reads top to bottom, machine setup first and live room state last. If a bare-name `agents.shell` selected the wrong shell, the informational row in `MULTIPLEXER` shows the room's saved path and other copies you can pin with `rimz config set agents.shell <path>` ([doctor rows](../reference/cli/getting-started.md#diagnose-with-doctor)). This capture excerpt comes from `rimz doctor --audit`, which adds disk figures under `STORAGE` and a per-folder breakdown when a room exists. It uses a fresh home with hibernation disabled and legacy directories still present; the `HOOKS` rows reflect the providers on that machine at capture time, and the machine-dependent `TEMP UNITS` section is omitted:

```console
RimZ doctor
  version: 0.4.3+g430c3ca5e4a4.dirty
  user:    marvin (uid 1000)
  binary:  /tmp/rimz-doctor-storage.S9M3a44k/rimz

WORKSPACE
  id:              ws_225df3094012a213addf6b7d
  project root:    /home/me/project
  root class:      directory
  worktree root:   /home/me/project
  worktree branch: <detached>
  session:         project-225d
  sock headroom:   ✓ OK (69/108 bytes for /run/user/1000/rimz/ws/project-225d/sock)

MULTIPLEXER
  backend:    tmux
  version:    tmux 3.8
  tmux floor: ✓ OK (>= 3.5.0 required)
  tmux popup: ✓ supported
  binary:     /home/me/bin/tmux — tmux 3.8
  log:        server logging off (start tmux with `-v` to enable)
  socket:     /run/user/1000/rimz/tmux/server
  room:       absent
  presence:   not applicable — this workspace room is absent on tmux
  ttyd web:   ✓ ttyd version 1.7.7 (/home/me/bin/ttyd)
    ✓ duplicate sessions: none

TERMINAL
  depth:   ✓ truecolor (mode auto)
  signals: truecolor-advertised=true COLORTERM=truecolor TERM=xterm-256color terminfo-truecolor=false

HOME
  home: ~/.rimz (RIMZ_HOME)
    ! legacy roots ~/.config/rimz, ~/.local/state/rimz are still on disk and not read

MACHINE CONFIG
  config files: ✓ all present files parse

SANDBOX
  mode:    host
  bwrap:   /home/me/bin/bwrap
  version: bubblewrap 0.11.0
  probe:   ▸ passed

HIBERNATE
  enabled: false
  active:  skipped: disabled

HOOKS
  no agent reports to RimZ yet
   AGENT   STATUS
✗  claude  not installed
✗  muse    blocked
    · not found on this machine: amp, antigravity, codex, copilot, droid, grok, hermes, kimi, kiro, minimax, omp, opencode, pi, qoder, qwen
      RimZ offers their hooks as soon as one appears

FOLDER TRUST
   AGENT   LOGIN    STATUS
!  claude  default  undecided

ACCOUNTS
   KIND    NAME     HOME  STATUS  DEFAULT FOR
✓  claude  default  -     ready   new rooms
✓  codex   default  -     ready   new rooms
✓  pi      default  -     ready   new rooms

LOOP TASKS
  none configured

LSP
    · no shared language servers

REMOTE CONTROL
  remote control: off

STORAGE
  rimz on disk: 67 B
   AREA     SIZE  PATH
·  home     67 B  ~/.rimz
·  runtime     -  /run/user/1000/rimz
  room: ~/.rimz/ws/project-225d (not created)

PROTOCOLS
  event:   rimz.event.v2
  sidebar: rimz.plugin.v6

TRUST
  trust: · no project config

AGENTS
  none observed

MESSAGES
  no open messages

DIAGNOSTICS
  no recent records (/home/me/.rimz/ws/ws-225df3094012a213addf6b7d/audit/diag.log.jsonl)

✗ 2 problems in HOOKS  ·  ! 2 warnings in HOME, FOLDER TRUST
  ✗ HOOKS: claude not installed
      fix: run `rimz hooks install claude` to wire claude agents
  ✗ HOOKS: muse blocked
      fix: install failed for muse: Muse Code 1.4.9 or later is required (found unavailable or unparseable); update Muse to 1.4.9 or later
  ! HOME: legacy roots ~/.config/rimz, ~/.local/state/rimz are still on disk and not read
      fix: move what you still need from ~/.config/rimz, ~/.local/state/rimz into ~/.rimz by hand, then delete them (docs/guide/configuration.md#moving-from-the-xdg-roots)
  ! FOLDER TRUST: claude@default folder trust is undecided
      fix: run `rimz trust grant --harness claude` in `/home/me/project`, or answer claude's folder-trust prompt once there
```

Most symptoms below show up as a named doctor row, with the next action collected in the closing block, so the report doubles as the fix list.

For low disk space, read `TEMP UNITS` after `STORAGE`: it shows free space against the configured floor and counts of reclaimable scratch units and units still in use. A normal run skips file-tree size walks; `rimz doctor --audit` adds disk use in `STORAGE` and byte totals in `TEMP UNITS`. A warning normally offers `rimz gc --tmp-floor` to reclaim ended agents' units early. With `gc.auto = false`, an `eviction` row names the pause, and the warning instead offers `rimz config set gc.auto true` to resume pressure eviction, plus `rimz gc --all` to remove units already past the grace when such units exist. A problem means no reclaimable units remain, so stop or restart the agents holding the largest directories. `rimz agents show @handle` prints the directory path. While paused, their units stay until eviction resumes, or a hand `rimz gc --all` removes them once past the grace. The [garbage-collection settings](./configuration.md#garbage-collection) control the floor and grace.

If a room folder grows to hundreds of thousands of files or directories, an editor's file watcher can stay busy and scans can slow down. Run `rimz doctor --audit` and read `STORAGE`: its per-folder entry counts show where the growth is, and a warning's closing fix names the folder and its largest subfolder. The check deletes nothing. See the [storage warning rule](../reference/cli/getting-started.md#diagnose-with-doctor) for which folders need manual attention.

If agent state stays stale or messages wait behind queued hooks, look for a drain-lag warning in DIAGNOSTICS. It shows the episode's worst sampled delay and peak backlog size. The warning clears after 15 minutes without another lag report; `rimz doctor --clear` dismisses the retained history immediately without deleting the evidence.

### Reading the report

Start at the closing block, not at the longest table. Rows have two tiers:

- `!` warnings and `✗` problems need attention. Each counts once. Findings in the same section that share a fix are collected into one closing entry naming their count and subjects, with the fix printed once.
- `▸` context and `·` neutral background facts do not count. `✓` means the check is healthy.

The closing headline counts findings and names their sections, followed by all problems and then all warnings with their fixes. Work down that list. If nothing counts, the report ends with `✓ everything checked is healthy`, even when context rows remain. `--audit` adds rows without changing that verdict, except that its `STORAGE` warnings on unswept folders count. Agents waiting for an answer belong in the sidebar, and ended sessions are history, not doctor findings.

A spent account with a future reset is context, not another warning to clear. Its row names agents paused or failed on that limit, without counting them again under `AGENTS`. An account with no credits and no reset warns instead. Account readings come from the cache and show their age; doctor does not refresh provider usage. Agent rows use the same status as their cards.

Under `AGENTS`, `372k lowered to 244k: gpt-6-sol runs a 272k window` means Codex caps the launch's compaction count below what RimZ requested. The warning appears even for a healthy agent. Follow the closing fix: set `model_context_window` in that account's named `config.toml` when its window can grow (or its maximum is unknown), or, when the session already uses the model's maximum capacity, lower the `auto-compact` that sets the launch's count to the effective count or less: the team role's, the profile's own, its harness base's, else `[harness] auto_compact`.

Under `AGENTS`, `the RimZ mod never reported` means a live Claude session never loaded the small mod RimZ installs beside its hooks. Its subagent rows then lack descriptions, per-child cost, token usage while running, and early model and effort, and their elapsed time counts from when RimZ first saw the child instead of from Claude's start time (the mod is the only feed RimZ uses for per-child enrichment, since Claude deprecated `subagentStatusLine` in favor of mods); rows still nest from `SubagentStart` and `SubagentStop` hooks and pick up their model from the child transcript at stop. Run `rimz hooks install claude` for the default home, or `rimz accounts add claude <name>` for a named account, then restart the agent: a session that started before the install never loads it. When the warning stays after a restart, an organization policy or a `CLAUDE_CODE_PLUGIN_DIRS` set in the environment Claude starts in is keeping the mod out. The three managed settings RimZ reads show on the row instead of this warning ([a managed setting keeps the mod from loading](#rimz-start-warns-that-a-managed-setting-keeps-the-rimz-mod-from-loading)).

Under `AGENTS`, `the RimZ mod sent no readings` or `the RimZ mod sent no turn report` means the mod did report from a live Claude session, but the session finished a turn without sending that signal: readings are the context, rate-limit and cost figures every report carries, and a turn report is a tool-call or turn-end report whose session transcript RimZ could read. Each missing signal is its own warning. The usual cause is a session still running an older mod: run the same install command as above, then restart the agent. A warning that stays after the restart means the mod cannot read the session's usage, or RimZ cannot read its transcript.

An installed integration whose RimZ-owned files differ from what this RimZ build installs warns as `out of date` under `HOOKS`, or `integration out of date` on a named account's `ACCOUNTS` row. The closing fix names the files and the command to update them: `rimz hooks install <kind>` for the default home, or `rimz accounts add <kind> <name>` for a named home. Files shared with the default home are reported only under `HOOKS`. Disabled or untrusted hooks take priority over an update warning; fix those first, then run doctor again.

`MESSAGES` keeps past delivery failures in one context line grouped by status. Follow `rimz message list --all --system` to inspect them; stuck deliveries still earn a finding and fix. `DIAGNOSTICS` separates incidents still needing investigation from ones RimZ handled and closed itself. Only investigative warnings and problems count; settled incidents are context, not a to-do list. `--audit` expands those settled incidents with their times and summaries, and lists each routine multiplexer-log group with its span.

Account-link upkeep normally needs no action and stays off the launch console. `rimz doctor --audit` names removed links and files moved into the account's `.rimz-aside/` directory. If the same provider-state name keeps being set aside for one account, doctor marks it for investigation, even when those moves came from different rooms. Settings entries and session directories moved aside still warn at launch; see [accounts](./accounts.md#declare-an-account).

Plain doctor output keeps disk-floor breaches, unreadable capped agent counts, loop tasks that need attention, and running or crashed machine-wide language servers visible, summarizing the rest. A `disk floor` warning names the write path: free space there or lower `[throttle] min-disk` in `~/.rimz/config.toml`. An `agent count` warning appears when either machine cap is set and names the unreadable workspace: repair or remove it, or unset `[throttle] max-parallel-agents` and `max-parallel-automation` in that file. These two readings are fresh, not held-start records; they take no throttle ticket or queue lock and write no repairs. Disk readings include granted project tasks from every known room and each `each-worktree` checkout, even though the task table lists machine and instance tasks; agent counts cover all known rooms. Memory-pressure dormancy is neutral: the next query can restart the server. For room memory and next-query behavior, use `rimz lsp list` and `rimz lsp status`; `list --all` expands only that room. When reporting a bug, widen doctor's sections, include retained message-failure rows and observed agent sessions, and omit multiplexer log text:

```sh
rimz doctor --audit --no-log-text --output doctor.txt
```

Use `rimz doctor --json` for structured evidence. The [doctor reference](../reference/cli/getting-started.md#diagnose-with-doctor) lists the sections and flags.

The `MULTIPLEXER` section's `log` row names the server log, how far back the scan reached, and who writes into it. The Zellij log covers every Zellij session your user owns, so an issue it reports can come from a session that is not this room; the tmux log is scoped to RimZ's own server. Check that scope before attributing an issue to the room.

## A room or agent won't start

### Zellij or tmux is missing or too old

RimZ needs Zellij 0.44.2 or newer, or tmux 3.5 or newer ([install one](./installation.md#install-zellij-or-tmux)); pixel graphics add tmux 3.6 (or Zellij 0.45 for meters, budget bars, and logos). The `MULTIPLEXER` section reports the backend RimZ resolved and its version against the floor, as `tmux floor: ✓ OK (>= 3.5.0 required)` or `TOO OLD`. Install or upgrade the multiplexer when the row flags it.

RimZ refuses to open a room on either backend below its floor and names the upgrade, and the same check runs when you attach to a room that already exists, so upgrading the multiplexer is the way back in. An unrecognised tmux version, including a development build, also refuses: install a supported release build, or start a new room with `--mux zellij`. When both backends are installed and RimZ resolved the one you did not want, pick explicitly with `--zellij`, `--tmux`, or `--mux <name>`.

### RimZ won't nest a room inside the current session

A RimZ room is its own Zellij or tmux session, so it cannot nest inside a session of that same backend you are already attached to. Run bare `rimz` (or `rimz start`) from inside one and it reports whether this directory's room is your current room, is running elsewhere, or is not running. In the last case:

```
This directory's room isn't running, and zellij can't start one inside this session.
Detach and run `rimz` here, or run it from another terminal.
```

If you're already in this directory's room, there is nothing to do. Otherwise detach and run `rimz` here, or open a fresh terminal outside the backend and run `rimz` there. The [CLI reference](../reference/cli/getting-started.md#attach-or-print) shows all three reports.

### `tmux ls` does not list my RimZ room

RimZ's tmux rooms run on a second tmux server, on a socket under the runtime root, which is what keeps the server-wide options RimZ sets out of your own sessions. Your `tmux ls`, `tmux attach`, and `tmux kill-server` therefore never see a room. Address that server with `-S`:

```sh
tmux -S "${XDG_RUNTIME_DIR:-/tmp/rimz-$(id -u)}/rimz/tmux/server" ls
```

`rimz attach` is the shorter way in. Zellij has no such split: a room is an ordinary session in `zellij ls`. [Your tmux rooms run on their own server](./multiplexer.md#your-tmux-rooms-run-on-their-own-server) explains why.

### RimZ says the workspace path does not exist

`rimz start -- /path/to/project` only creates a room for a directory that already exists. Correct a typo or create the directory first, then run the command again. Remote path targets follow the same rule before attach; `rimz remote list` shows a saved alias so you can correct its target.

### The room warns about a provider account

`rimz start` warns about selected accounts that cannot launch, records the warnings for the sidebar and `rimz doctor`, and opens the room. With remote control on for that provider, a second warning turns its remote control off for the run and points at the account warning. An explicit `--account` request still refuses if that account cannot work. The fixes are in [start a room on an account](./accounts.md#start-a-room-on-an-account): declare a missing account, install its hooks, or clear a selection of an account you removed.

`repository item account:<kind> is held (<state>); run \`rimz trust grant account:<kind>\`` (or an unreadable project config refusal) means that provider's `[accounts]` entry in `.rimz/config.toml` sits behind the per-item trust gate, because choosing which provider account your agents run under is part of the configuration you grant. The room opens and other providers keep launching, while launches of that provider following defaults refuse. Run `rimz trust`, inspect the item's privilege and diff, then `rimz trust grant account:<kind>` (or `rimz trust grant`).

An unreadable machine `config.toml` refuses every launch regardless of provider or account pin, rather than falling back to defaults or the wrong account. Correct the file; `rimz config get` shows the strict error ([when a file is broken](./configuration.md#when-a-file-is-broken)). An invalid deciding `[accounts.use]` selection names its source and the commands to declare or clear it, and refuses only launches on that provider; start warns about them all. See [account selection](./accounts.md#start-a-room-on-an-account).

### Scoped isolation is unavailable

The `SANDBOX` section reports the mode in effect, the bubblewrap path and version, the probe result, and any required fix. Off Linux, the probe row says only that scoped isolation needs Linux, with no fix; a separate uncounted informational row names configured `scoped` settings that silently run on the host. Scoped mode needs Linux and the `bubblewrap` package (`bwrap` on `PATH`). A failed probe usually means unprivileged user namespaces are disabled (`kernel.unprivileged_userns_clone` or `user.max_user_namespaces`) or an AppArmor or LSM policy blocks them.

On Linux, follow the probe's error for your host, or switch to host isolation, which needs no bubblewrap except for named Antigravity accounts:

```sh
rimz config set agents.isolation host
```

The switch affects new launches, not existing panes. Profile `skills` lists can stay: host Claude and Codex enforce them through provider switches; other providers warn and run unrestricted, except that a listed skill found only in a project folder the provider does not read refuses the launch. [Scoped isolation](./security.md#scoped-isolation) covers the limits of each mode.

### A Rust build in a scoped pane fails through sccache

A Cargo build that uses sccache as its `rustc-wrapper` fails in a scoped pane with `error writing dependencies ... No such file or directory` or `exit status: 254`. The sccache server is shared by every pane and normally compiles in the view of whichever process started it, where the scoped pane's `/tmp` paths do not exist. RimZ sets `SCCACHE_CLIENT_SIDE=1` in scoped panes so each build compiles in its own pane and still shares one cache, but sccache only honors it from version 0.17, and ignores it while `SCCACHE_LOG` is set or distributed compilation is configured. Unset `SCCACHE_LOG` before you rebuild, even when debugging this failure.

Upgrade sccache, then stop the old server so the next build starts a new one:

```sh
cargo install sccache --locked
sccache --stop-server
```

To keep host shells from compiling inside a server that a scoped pane started, also set `client_side_mode = true` in your sccache config file. [Scoped isolation](./security.md#scoped-isolation) covers what a scoped pane sees.

### Zellij refuses a client right after it starts

Zellij before 0.46 has a race that can report a running room as missing and refuse a new client. When the client exits with a nonzero code within two seconds and the room is still running, `rimz start` and `rimz attach` print a notice and attach again, at most twice. If both retries fail, run `rimz attach` again. Zellij 0.46 and newer remove this race; upgrade when available. A room started before the upgrade keeps its old Zellij server, and the race with it, until [`rimz reset`](#rebuild-a-wedged-room-with-rimz-reset) rebuilds it. RimZ decides whether to attach again from the installed `zellij --version`, so that room also loses the retry. See [multiplexer setup](./multiplexer.md).

A "lost connection" drop exits with the same zero code as an explicit detach, so RimZ cannot tell them apart and does not attach again in either case. After a drop, run `rimz attach` again. Signal exits are not retried either.

### Zellij is live but not responding

Zellij can still list a room after that room has stopped answering pane queries. Attaching then opens an alternate screen that cannot draw, so RimZ refuses before attach and leaves every pane untouched. `rimz doctor` confirms it with a `live but not responding` session-health verdict. If it does not recover, rebuild the room:

```sh
rimz reset
```

Reset is destructive and asks before replacing the wedged room; [rebuild a wedged room](#rebuild-a-wedged-room-with-rimz-reset) has the exact lifecycle and the non-interactive flags.

### An agent pane says "starting without skill …"

The agent is starting, but RimZ left one skill out of this launch because it could not prepare that skill's user-only copy for the profile's `skills` list in scoped mode. The warning names the skill, its source path, and whether RimZ could not read it or could not rewrite its metadata. Nothing in the installed skill changed, and every other skill is still available.

Fix the source the warning names: make the file readable, or bring its frontmatter into the YAML shape RimZ's rewriter accepts ([skills](./configuration.md#skills)). The alternative is to add the skill's bare name to that profile's `skills` list, which binds it exactly as installed with no rewriting, and makes it model-callable where its author's restrictions allow.

### A launch refuses a skill that is only in `.agents/skills`

The profile's `skills` list names a skill the repository keeps in `<repo>/.agents/skills/`, and the agent runs on the host but does not read that folder: Claude reads `.claude/skills/`, Kiro `.kiro/skills/`, Qoder `.qoder/skills/`, and Hermes reads project skills only for a repository in its `skills.trusted_project_dirs`. RimZ writes nothing into the repository, so it refuses rather than launch an agent without its listed skill. The error names the profile whose list holds the skill (and its team role), the skill, the folder, and the fixes. Link the skill into the agent's own folder, which RimZ then finds there. In a linked worktree, creating `.claude/skills` makes Claude stop reading the main checkout's `.claude/skills` there; link the skill into the main checkout's `.claude/skills` instead to keep both. For a skill named `review` on Claude, from the repository root (Kiro and Qoder take `.kiro/skills` and `.qoder/skills` in its place):

```sh
mkdir -p .claude/skills
ln -s ../../.agents/skills/review .claude/skills/review
```

Or launch with `--isolation scoped` (not on Kiro or Hermes, which have no user-only marker for the view), where RimZ merges `.agents/skills/` into the agent's skill view, or drop the name from `skills`. On Hermes the provider-side alternative is to drop the name and add the repository root to `skills.trusted_project_dirs` in `$HERMES_HOME/config.yaml`, so Hermes reads the folder itself. [Project skills](./configuration.md#skills) has the model.

## An agent isn't reporting

### An agent shows as a plain process row

An agent with working reporting hooks or supported local-session discovery can get an idle card before a session binds. The hooks are a handful of lines RimZ adds to the agent's own config file; through them the agent reports its turns, prompts, and blocking questions to the sidebar. When RimZ knows that hooks are missing or blocked, or that the pane runs an unsupported reporting mode, it keeps a process row with that reason and a fix. Integrations whose reporting RimZ cannot inspect stay ordinary process rows rather than guessing a cause. A bound session takes precedence. For missing hooks, preview the lines, then install them:

```sh
rimz hooks install --dry-run    # per-agent summary plus a unified diff; writes nothing
rimz hooks install              # wire every detected agent that has an installer
rimz hooks install claude       # wire one agent by name
```

The install is additive, so your existing hooks stay, and `rimz doctor` reports per-agent hook status afterward. Restart the agent so it picks up the new hooks. A restart, resume, or fork refuses until the hooks are installed. For Codex or Hermes hooks awaiting trust, run a solo launch, restart, resume, or fork from your own shell instead, or run the standalone command a refused team or unattended start prints: choose **Trust all and continue** in Codex's pane, or answer `y` to each RimZ hook prompt in Hermes. Unattended starts and team commands refuse and name the command to run. See [the account check at launch](../reference/cli/agents.md#the-account-check-at-launch). To back the change out, `rimz hooks uninstall [AGENT]` removes exactly what RimZ added and restores any statusline it wrapped.

Four agents have a wrinkle beyond the install, and [agent support](../reference/agent-support.md) carries the rest of the per-agent detail. Kiro needs CLI 2.31.0 or later, and `rimz hooks install kiro` names the installed version when it refuses. Grok needs Build 2.0.0 or later (upgrade with `grok update` when launch or `rimz hooks install grok` refuses an older version), and snapshots its hook registry for a running TUI, so after a reinstall reload the registry through Grok's Hooks UI or start a new session; a session still holding the old snapshot keeps calling the command RimZ replaced. When an administrator has set Grok's `allow_managed_hooks_only` policy, Grok runs only hooks from its system policy files, so `rimz hooks install grok` and every Grok launch refuse and name the policy file; the fix is for the administrator to add `rimz hooks feed --source grok` as command hooks in `/etc/grok/managed_config.toml` or `/etc/grok/requirements.toml`. Copilot reads its model and token figures from a local telemetry file, so an OTLP exporter configured in your environment routes them to your own pipeline and leaves that card carrying lifecycle alone; pin `COPILOT_OTEL_EXPORTER_TYPE=file` and an explicit `COPILOT_OTEL_FILE_EXPORTER_PATH` when you want both. Copilot also refuses to launch when its settings disable hooks, or when an explicit ask launch would inherit automatic permission approval; follow the error's named-file fix to enable hooks or restore manual permissions. Hermes needs 0.22.2 or later, and runs a RimZ hook only after you approve it: launch `rimz agents hermes` once in a terminal and answer `y` to each `Allow this hook to run? [y/N]` prompt. Until then `rimz doctor` lists the unapproved events.

### A card went quiet after a config edit

If a card stops updating after you hand-edited an agent's config, the RimZ-managed hook block was probably disturbed. Run `rimz doctor`: an installed integration whose RimZ-owned content changed is reported as out of date; missing required hooks are reported as not installed. Follow its closing fix for the affected home. Use `rimz hooks install --dry-run <kind>` to preview the default home's diff before installing. Some agents gate hooks behind their own trust prompt; when one reports installed-but-untrusted hooks, doctor prints the exact fix instead.

### `rimz start` warns that a managed setting keeps the RimZ mod from loading

An administrator's Claude managed settings (`managed-settings.json` or a `managed-settings.d/` file under `/etc/claude-code`, `/Library/Application Support/ClaudeCode` or `C:\Program Files\ClaudeCode`) set `allowManagedModsOnly`, `allowManagedHooksOnly` or `disableAllHooks`. The warning names the key and the file (with several set, a key that also turns hooks off), and `rimz doctor` lists it as a skipped setting. The room opens and RimZ installs no mod. Under `allowManagedModsOnly` it reads Claude sessions from their reporting hooks and transcripts instead, so context, cost and fast mode arrive at the next hook, an Esc, a failed turn or a refused tool shows a moment later, at the sidebar's next transcript read, and `rimz doctor` shows the policy on that login's Claude rows. `allowManagedHooksOnly` and `disableAllHooks` also turn off RimZ's reporting hooks, so Claude sessions send RimZ no hook events, get no card readings and no doctor row, and the warning says so. Nothing on your side lifts the policy: ask the administrator to remove the key, then run `rimz hooks install claude` (or `rimz accounts add claude <name>` for a named account) to write the mod again, and restart the agent.

### MiniMax Code has hooks installed but no updates

MiniMax can disable the `rimz@local` plugin while its installed files remain intact. RimZ cannot detect that setting. Run `mcode plugin enable rimz@local` with the same data-directory environment as the agent. If the files are missing or changed, run `rimz hooks install minimax` first. Logged-out MiniMax emits no reporting hooks; sign in with `/login` and retry your prompt. See [MiniMax support](../reference/agent-support.md#minimax-code) for the remaining card limits.

### Codex sessions drop with a WebSocket reset about hourly

`WebSocket protocol error: Connection reset without closing handshake` can mean Codex's own updater is running a different release from the managed install. `rimz doctor` reports that state in its `REMOTE CONTROL` section, as `Codex remote-control updater version skew`, and prints the two process paths that disagree.

The updater clears the skew by itself. Its next successful hourly pass restarts the shared app-server, then replaces the updater binary, and that pass disconnects every daemon-backed Codex session one time. You either wait for it or choose the moment: run the managed-binary `codex app-server daemon bootstrap --remote-control` command doctor prints while no valuable Codex turns are running, then resume the sessions it drops. A `codex remote-control stop` and `start` pair restarts only the app-server and clears nothing.

### Zellij pane discovery stopped

On Zellij, RimZ loads a small presence plugin so the sidebar learns which panes exist and where. Its six-permission grant is seeded before load, including `InterceptInput` for input timestamps rather than action contents. `rimz doctor` names the seeded grant. Revoking it in Zellij's plugin manager stops pane discovery and new input timestamps until restored. Run `rimz reload` to re-seed the complete grant and load the current plugin; room start and reattach seed it again too. The plugin ships no pane content anywhere; [the Zellij presence plugin](./security.md#the-zellij-presence-plugin) has the full model.

Doctor's `presence plugin` row says what each loaded plugin is doing for the sidebar: writing pane topology, superseded by another writer, or loaded and idle. When wakes are failing it names the cause the plugin host itself reported, drawn from the same window as the counts beside it. A stale writer, a second loaded plugin, and an outdated build all point at the same fix:

```sh
rimz reload
```

## The sidebar looks wrong

### The sidebar pane is gone

Closing the sidebar pane costs you nothing durable: every agent keeps working, and a card that needed you is still unread and still ranked when the column returns.

```sh
rimz sidebar repair    # remount a missing, duplicate, wedged, or mis-docked sidebar
```

`rimz reload` also does it for a window or tab that has no sidebar at all: it mounts one there, and its room line says `1 sidebar mounted`. It closes, replaces and moves nothing, so a wedged or mis-docked sidebar still needs `rimz sidebar repair`. On a Zellij room with no attached client the mount waits, and the closing block says `sidebar mount waits for an attached client` with `fix: rimz attach --root PATH`. `rimz reload --repair` upgrades and repairs before reporting the resulting room state. A second sidebar in one window or tab needs no command: RimZ closes the extra one on its own about 10 to 20 seconds after it appears, and keeps the other sidebar and every working pane.

On Zellij, a silent or stale presence-plugin warning does not stop repair: it uses Zellij's live pane list. Run `rimz doctor`, then reattach or restart to reload the plugin. A detached session defers pane changes until you attach; a busy repair asks you to re-run after the other pass finishes. The command exits 1 if repair is incomplete, even when other rooms were repaired successfully ([repair results](../reference/cli/maintenance.md#repair-sidebars)).

### The "sidebar degraded" alert

`⚠ sidebar degraded 8s: snapshot failed: …` on the footer line means two consecutive renders could not read a fresh snapshot, usually because the binary moved on disk or the durable state directory vanished mid-write. Nothing is lost: the durable store stays the source of truth, and the cards keep showing the last good read.

Run `rimz doctor` for the `fetch_failure` and `health_alert` details, then fix the underlying cause (reinstall or repoint the binary, or confirm the state directory exists). The alarm clears on the next good read, `R` reloads the tab, and `Esc` dismisses the alarm while you inspect.

### The "drainer down" notice

`⚠ drainer down 40s: coder` (or `3 cards` when several agents are affected) means an agent's hook updates have not reached the room for at least 10 seconds, so its card may be stale. The agent keeps running, and the sidebar's dashboard, footer, and search stay usable.

Run `rimz doctor` for the outage and reconnect error: the incident stays Investigate with Warn impact even after recovery. After reconnect the chip stays for about 3 seconds and then clears; `Esc` cannot dismiss it. Reconnect attempts never print into the agent's pane. A gap closed under 10 seconds raises no chip and records a Contained diagnostic (`rimz doctor` summarizes settled incidents as one `handled and closed themselves` line; `rimz doctor --audit` lists each one).

### The "drain behind" notice

`⚠ drain 3m behind` means hook updates reach the room but wait to be applied: the oldest waiting update arrived 3 minutes ago, and cards show what the last applied update said until the drainer catches up. Heavy room-wide hook traffic from many active agents at once, or a slow apply step, is the usual cause, and the chip clears by itself once the oldest waiting update is under 30 seconds old.

`⚠ drain 3m stuck` means two readings at least 5 seconds apart applied zero frames: run `rimz doctor` for the worst lag and pending backlog. `Esc` does not dismiss this chip.

### Starts held

`⚠ start held: low disk` or `start held: limit check` (`N starts held: …` for several) means automated starts in this room are waiting on something you must fix: free disk is under `[throttle] min-disk`, or the limit check cannot read the open-agent count or launch stagger stamp. `⚠ start held: capacity check` appears only for a held step record an older RimZ wrote; no start raises it, and the held step replaces it on its next admission retry.

Run `rimz doctor` and check `LOOP TASKS` for unreadable open-agent counts and loop-task disk-floor holds. Two cases do not appear in `LOOP TASKS`: a workflow step held because its own checkout is under `[throttle] min-disk`, and a `limit check` hold caused by an unreadable stagger stamp (`~/.rimz/loops/start-stamps.json`). Run `rimz workflow list` and `rimz workflow show <run>` to see each held step's exact reason and checkout path, then free disk space on that checkout or repair or remove `~/.rimz/loops/start-stamps.json`. Self-clearing holds add no chip; inspect them with `rimz loop show <name>` or `rimz workflow list`. The chip clears on the next fold after the holds clear.

### Settings skipped

`⚠ 1 setting skipped` (or `N settings skipped`) means the room opened as if some settings were absent because they could not be used.

Run `rimz doctor` and check `MULTIPLEXER` for each skipped setting, its warning, and its fix, then start or attach again. `Esc` dismisses the chip for this view once no higher layer remains, without changing what `rimz doctor` reports.

### Panes stale

`⚠ 1 pane stale 8s` (or `N panes stale 8s`) means a read of the multiplexer's panes came back partial, so RimZ kept showing those panes from the last good read.

It clears on the next good read (or when the carried pane closes). If it stays, run `rimz doctor` (settled carries appear under the `handled and closed themselves` line in the default view; `rimz doctor --audit` lists each one, and an expired carry is listed directly) and `rimz sidebar repair`.

### Pane updates held

`⚠ pane updates held` means RimZ held back an update that would have emptied the rows, dropped a pane frame, or demoted an agent card to a process row, keeping the last good rows instead.

It clears on the next good read. If it stays, run `rimz doctor` (settled holds appear under the `handled and closed themselves` line in the default view; `rimz doctor --audit` lists each one).

### A sidebar key failed

`⚠ close failed`, `commands failed`, `new agent failed`, `repeat failed`, `reopen failed`, or `focus failed` means a command started by a sidebar key (`dd`, `:`, `o`/`O`, `.`, or reopen) exited nonzero (or `dd` wrote a refusal to stderr), or a focus jump failed or was refused because the agent left its pane.

Run `rimz doctor` and check `DIAGNOSTICS` (`sidebar_key_failed`) for the target and error. The chip clears on the next key or `Esc`.

### A paste upload failed

`⚠ upload failed` means a paste or file drop sent through `rimz remote connect` did not land, most often because the total size is over `paste_max`.

Run `rimz doctor` and check `DIAGNOSTICS` (`upload_failed`) for the reason, or raise `[remote] paste_max` in your configuration. The chip clears after eight seconds.

### Colors, glyphs, or pets don't render

Two upgrades need terminal support beyond color:

```sh
rimz config set theme.style modern        # truecolor plus Nerd Font icons
rimz config set theme.pets.enabled true   # an animated companion on the dashboard
```

`modern` needs a Nerd Font installed in the terminal. Pets render as crisp pixels only in Ghostty, kitty, and a browser tab served by RimZ, and inside tmux that also needs tmux 3.6 or newer with `allow-passthrough on`. In a tmux room every attached client has to qualify, so one plain terminal attaching drops the room to cell art within ten seconds. In a Zellij room (0.45 or newer) with a kitty-capable terminal, context meters, budget bars, and provider logos render as pixels while pets stay on cell art. When the probe finds host-terminal support, `rimz doctor`'s `zellij kitty graphics` row reports that the sidebar draws meters, budget bars, and logos as pixels and pets as cells, or that it draws cells when `[theme.display] pixel = "off"`.

The full appearance model is [theming](./theme.md), and the per-terminal pet notes are in the [pets guide](./pets.md#crisp-pixels-and-cell-art).

### A pane looks stale after upgrading RimZ

Upgrading the RimZ binary does not upgrade the sidebars already drawing: each one keeps the build it started with, and `rimz doctor`'s `PROTOCOLS` section warns when more than one build is writing the workspace. Reconcile the running sidebars onto the new build:

```sh
rimz reload             # re-exec sidebars in place; mount one only where a window has none
rimz sidebar repair     # repair missing, duplicate, mis-docked, or wedged sidebars
rimz reload --repair    # run those two independent operations in order
rimz doctor --clear     # dismiss diagnostics, incidents, and log records from before the upgrade
```

`rimz reload` is the pane-preserving fix: it re-execs each sidebar in place, mounts a sidebar only where a window or tab has none (docking it narrows that window's or tab's work panes), and closes or replaces no pane, it runs from anywhere, and it leaves stopped sessions stopped. `rimz start` and `rimz attach` print the same warning when a live room still runs a different sidebar build. A sidebar that misses the command's reporting window is `settling, retries on its own` from the durable room record, so run `rimz sidebar repair` only for structural damage RimZ does not fix on its own (it closes a duplicate sidebar by itself); a replacement mounts and proves a current-build heartbeat before the old pane closes.

Reload exits 1 after the full report when its closing block names anything that needs you; settling and pending settings do not fail it. With `--repair`, an incomplete structural repair appears in that block; the preceding build upgrade stays committed ([repair results](../reference/cli/maintenance.md#repair-sidebars)).

Once the live writers converge, `rimz doctor --clear` records a workspace watermark, so pre-upgrade diagnostics, the last incident, message failures, and multiplexer log records stop appearing without deleting their evidence files.

## The terminal misbehaves

### Scroll wheel sends arrow keys

tmux disables outer mouse reporting while it repaints an attaching client. Terminals with alternate scroll enabled turn wheel ticks during that window into arrow keys, so scrolling immediately after attach can step back through an agent's prompt history. RimZ saves and disables alternate scroll for the life of every multiplexer attach it launches, then restores the prior setting when the client exits. A bare `tmux attach` bypasses that bracket, so attach through `rimz`.

When an older RimZ build has already left a tab converting wheel ticks to arrow keys, run `reset` once at a shell prompt or open a new tab. RimZ's browser client suppresses the same fallback in xterm.js while no application owns the mouse; reload an older browser tab after upgrading so it picks that up.

### Garbled terminal after a remote link death

Staircased lines, or Enter and Ctrl-C echoing as `^M` and `^C`, mean a dead SSH link left the local terminal in raw mode. RimZ repairs the terminal on the next `rimz remote connect`; on an older build, run `reset` once at a shell prompt.

### A window ignores every key and click while its output keeps moving

A tmux menu is open on that window, and tmux 3.8 can keep one open without drawing it. tmux opens menus from its own default bindings: a right-click on the status bar or on a pane whose program leaves the mouse to tmux, an Alt+right-click on any pane, a right-click on empty space in the window (tmux 3.8), or the prefix key followed by `<` or `>`. From tmux 3.8 a menu belongs to the window, so it takes every key and click from each client viewing that window, across detach and reattach. Press `q`, `Ctrl+c`, or `Ctrl+g` to close it.

Escape closes a menu only when tmux reads the key as Escape. Some terminals, Ghostty among them, can send Escape as the modifier-less `ESC[27u`, which tmux does not read as Escape; the room's `User240` binding turns it back into Escape in panes and copy mode ([what the room changes](./multiplexer.md#what-the-room-changes-and-what-stays-yours)), but a menu reads keys before any binding sees them. A tmux command prompt does the same, so leave one with `Ctrl+c` or `Ctrl+g`.

## Notifications and messages don't arrive

### Notifications don't fire

RimZ raises a desktop notification by writing a terminal notification escape (OSC 777) from the sidebar; your terminal turns it into the OS banner, even over SSH. When no banner appears, check in order:

- **A pane you are already watching never pushes.** This is the most common reason a flip was silent. The same rule batches agents that flip in the same second and holds one agent to a push every five seconds ([what fires before you configure anything](./notifications.md#what-fires-before-you-configure-anything)).
- **Zellij drops the escape.** `desktop = "auto"` therefore skips it in a Zellij room. For OS banners there, wire a `[[notifications.handler]]` command (`notify-send`, `ntfy`, or anything else); the shape is in [push it anywhere with a handler](./notifications.md#push-it-anywhere-with-a-handler).
- **tmux needs `allow-passthrough` on.** RimZ turns it on in its own rooms, which is how the escape reaches your terminal from a window you are not looking at. A personal config that forces it off blocks it.
- **Your terminal and your OS both get a veto.** The terminal has to support notification escapes, and the OS has to allow notifications from that terminal app (on macOS, System Settings, then Notifications).
- **Only the trigger statuses raise a banner.** `notifications.triggers` defaults to `["waiting", "failed"]`. Add `"success"` if you expect completion pings.

A missed notification loses nothing: the sidebar is the source of truth, so the card stays unread and ranked until you visit it, and an agent that keeps waiting earns a fresh nudge every minute.

### A message never lands

Start with the message itself rather than the agent:

```sh
rimz message show <MESSAGE_ID>
```

The report ends in a delivery check that names the first unmet condition and the command that clears it, so you never have to guess. Everything the check tests, and what each answer means, is in [why a parked message is still waiting](./messaging.md#why-a-parked-message-is-still-waiting). A send that failed outright instead of parking shows up in `rimz doctor`'s `MESSAGES` section, most often as `receiver not found` for an agent that is no longer running.

## Browser and remote access

### ttyd is missing, too old, or a browser room will not start

First check `rimz doctor`'s `ttyd web` row. It appears for both Zellij and tmux while `[web] enabled` is true, and reports the resolved binary and version or the fix for a missing or older binary.

Browser access for both Zellij and tmux needs ttyd 1.7.5 or newer on the serving machine. Run `ttyd --version`; with Homebrew use `brew install ttyd` or `brew upgrade ttyd`, and on Debian or Ubuntu install from a current apt repository or the ttyd release page when `apt` offers an older build. Explicit web commands refuse an older version, while a normal room start prints the same fix and keeps the terminal room running.

If ttyd is installed but `rimz web open` times out, run `rimz web status`, then `rimz web stop` and open again. Check that the exact `[web] port` (default `8200`) is free on loopback, and change it when another process owns it.

### A room link opens the session manager

Every room link lands in the session manager instead of its room when RimZ could not build its own browser page. The writable browser daemon says so on stderr as it starts (`rimz: skipping browser terminal fixes: ...`), and ttyd then serves its own stock page, which ignores the `?room=` in the link. The theme, the provisioned font, and the key handling go with it. Pick the room from the manager meanwhile, and run `rimz web restart` once you have fixed whatever the warning named. [Browser appearance and input](./web.md#browser-appearance-and-input) lists what the RimZ page adds.

### The remote link keeps dropping

A remote room is plain SSH under a supervisor that reconnects itself when the link drops, and the sidebar footer carries a `⇄` badge that reads link health at a glance. A link that will not hold usually fails the underlying SSH prerequisites. Confirm you can `ssh` to the target unattended (key-based auth, a reachable host), then reconnect. Saved aliases and the reconnect model are in [remote](./remote.md).

## Scheduled and scripted work isn't running

### A loop keeps reporting "still active"

The task's previous run is still live, or another fire of the task still holds its run lock while it starts a run. By default a later fire records `overlapped`, naming the blocking run, instead of starting another. The `coalesce`, `queue` and `replace` [overlap policies](../reference/cli/loop.md#overlapping-triggers) keep triggers as `deferred` until that run ends, unless the queue is full, and `allow` lets an agent task launch beside its earlier agents. Run `rimz loop show <name>` to see the live run and the waiting fires, then stop it:

```sh
rimz loop stop <name>
```

Stop cancels each live run the task started and keeps the waiting triggers, so the next one starts once the run ends. To drop them instead, run `rimz loop pause <name>`. When a lock holder survives the stop, the command exits `1` with the holder's PID. Inspect that process, and end it yourself when it is safe. [Fire and stop a run](../reference/cli/loop.md#fire-and-stop-a-run) gives the exact sequence.

### A clock task never fired

`rimz doctor` flags live clock tasks with no open room and no active loop timer under `LOOP TASKS`. Run `rimz loop timer install`, then `rimz loop timer status`, or run `rimz start` in the task's root to keep time in an open room. Disabled and paused tasks are not flagged.

A clock task whose room is closed reads `⊘ no room` in `rimz loop list` when the loop timer is not active, and the heading shows `room closed · loop timer off` with the `rimz loop timer install` hint. With the timer active, the heading reads `room closed · loop timer on` and clock tasks read as in an open room (`✓ ok` or `○ waiting` with a `NEXT` time). If the timer is installed but its tick cannot reach your systemd user session, it refuses rather than firing and prints the fix. `rimz loop list` and `rimz loop timer status` report the timer unit's state, active or inactive, not whether its tick succeeds, so an active timer whose tick refuses still shows its clocks as live. [Who keeps time](./loops.md#who-keeps-time) covers both, along with what a timer fire does to your machine.

A condition task (`--when`) needs a timekeeper as a clock task does, since it is checked on the same tick. The built-in `ci`, `pr`, and `trunk` signals come from the sidebar and arrive only while the room is open, so a condition on `ci` or `pr` reads them only then ([Your own signals](./loops.md#your-own-signals)).

### A scripted run never finishes

A `rimz agents -p` run or a scheduled agent turn that sits at `running` is usually parked. RimZ holds a run open past a clean turn end while something is still owed to it: a running `rimz shell` or armed `rimz watch`, a harness wake in flight, a child or team result, the continue owed after a compaction it asked for, or a message you or another agent sent it that has not arrived yet. When RimZ confirms nothing is owed any more, it ends the run itself: it fails with `parked on a wake that never arrived` and exits `1`, a few seconds after the last thing it was holding for goes away. A run held only for a message that was then canceled completes with the answer it had instead.

Kiro fires no hook for a cancelled or errored turn, so give every `rimz agents kiro -p` a `--timeout`, which turns a wedged turn into exit `124`. While a sidebar runs, cancelled and errored Kiro turns release `agents wait`. Supervised runs wait out their deadline on both cancel and error.

A run that ended instantly instead never started at all. The usual cause is reporting hooks the agent's own trust prompt has not approved; the message names the fix, and no run record was written either way. [One run, one exit code](./scripting.md#one-run-one-exit-code) maps every code.

### An agent is parked on a dollar cap

A card reading `⏸` with `budget: $5.04 of $5.00` or `fleet budget: $50.21 of $50.00/day` is not wedged. A cap stopped that agent's spending, and RimZ pressed Esc in its pane the way you would. Nothing exited, and the session files are where the provider left them. Five things reopen it, the next human prompt and a raised cap among them, and [what resumes a parked agent](./budget.md#what-resumes-a-parked-agent) lists all five.

While the room or account scope has no headroom, automation stays shut: `-p` launches exit `125`, one in a loop task's command among them, so that fire fails, and wake-ups record `budget skipped`. Interactive launches stay available, so a crossed cap never locks you out of your own room.

## A setting did nothing

### Project config isn't taking effect

A cloned repository can ship a `.rimz/config.toml` (declaring agent environment overrides, loop tasks, language servers, and provider accounts), Markdown definitions under `.rimz/{agents,subagents,teams,traits}/*.md`, and workflows under `.rimz/workflows/`, any of which can run a command, shape a launch, or redirect your credentials. RimZ tracks each entry as an independent trust item (`<kind>:<name>`) and holds it until you grant it on this machine: non-executing metadata such as [pack expectations](./configuration.md#expected-packs) still reads while items are held, and every held config item, repository definition, and repository workflow stays inert.

```sh
rimz trust status               # list each item's state, privilege, and diff when changed
rimz trust grant                # grant every pending item
rimz trust grant task:check     # grant one item alone
```

Editing any item changes its digest on the next read, so `rimz trust status` and `rimz doctor` report only that item as `changed` (while unaffected sibling items stay granted), and that item stops applying until you review its privilege and diff and run `rimz trust grant` or `rimz trust grant <kind>:<name>`. The full model, including all nine item kinds and how static reach works, is in [project trust](./security.md#project-trust). Retired `[profiles.*]`, `[subagents.profiles.*]`, and `[agents.teams.*]` TOML rows in `.rimz/config.toml` are not loaded and refuse per name with their `.rimz/` Markdown path ([migrating repository TOML rows](../reference/definitions.md#migrating-repository-toml-rows)).

Keys removed from `.rimz/config.toml` (`[[hooks]]`, top-level `[env]`, `[[agents]] launch_command`, `[agents] env-reminder`, `[layout]`, `[agents] git-reminder`, and `[agents] max-launch-depth`) and machine-only keys (`[tiers]`, `[models]`, `[lsp]` memory policy, `[throttle]`, `[middleware]`, `[keys]`, `[accounts.capacity.*]`, and similar) are ignored with a warning naming the removal, replacement, or `~/.rimz/config.toml`, without failing the room or creating a trust item ([project config](./configuration.md#project-config)). Ignored keys, refused repository task rows, and unreadable repository files surface in `rimz trust status` and `rimz trust grant`, room entry, `rimz doctor`, and (for repository task rows) `rimz loop list` and `rimz loop show`; when no room is open, the loop timer records a `loop_project_tasks_failed` diagnostic warning that `rimz doctor` reports under `DIAGNOSTICS`.

### RimZ cannot parse a config file

The `MACHINE CONFIG` section names parse and validation errors in `config.toml`, `theme.toml`, and `loop.toml`. An unreadable `config.toml` refuses browser daemon starts and restarts, every launch, and worktree creation without writing a store event or creating a worktree (CLI launches exit `122`, and a refused loop fire records a strike-neutral `launch refused` row), while terminal room entry and non-override replays still run; see [when a file is broken](./configuration.md#when-a-file-is-broken) for the full list of refusing origins and per-file rules. A broken `theme.toml` warns, and commands that read it use the built-in theme, except `rimz config get`, which still refuses. A broken `config.toml` or `loop.toml` otherwise falls back to defaults with a warning in room entry and the sidebar, while commands that read the whole per-machine config refuse. Invalid accounts, account budgets, and notification settings warn at start without stopping the room. Invalid palette sources also produce warnings; other theme settings still apply. Fix the reported error, then start or attach again to refresh the room's recorded warnings.

Markdown definitions fail differently. A broken profile, team, or subagent definition refuses only the launches that select it, while read-only views keep showing the definitions that loaded. `rimz start` summarizes broken definitions in a few lines grouped by cause; `rimz agents validate` lists each file and error. Nothing rewrites a definition for you.

### Window switching is slow in a large tmux room

With hundreds of windows, the full status tab list can dominate redraw work. Run `rimz config set mux.status_bar compact` for a smaller clickable strip, or `rimz config set mux.status_bar off` to hide it, then `rimz reload` to apply the change to the open room. See [large rooms](./multiplexer.md#large-rooms) for what compact preserves and when its tab text refreshes.

### A `[zellij]` or `[tmux]` setting did nothing

Run `rimz reload` to apply live settings to an open room. On tmux it re-applies options to the session and its current windows and re-applies the whole room keymap without reattaching, naming the first three bindings the room did not take and counting the rest. On Zellij the presence plugin receives live settings; reload names settings waiting for the next room start or managed attach. Removing an optional live `[zellij]` key needs a new room; client-only `mouse_mode` and `support_kitty_keyboard_protocol` changes need another attach. If `[zellij] mouse_mode = true` still leaves the mouse disabled, remove or change `mouse_mode false` in `config.kdl` before attaching. If `pane_frames = true` draws no frame, split the work pane: Zellij frames a pane only when its tab holds another framed pane, and the sidebar and bottom bar do not count. See [change what the room asserts](./multiplexer.md#change-what-the-room-asserts) for the start-only list and when each backend applies changes.

On Zellij, a `[mux] status_bar` change reaches tabs RimZ opens at once, while existing tabs and tabs you open yourself follow at the next room birth; `rimz reload` names the pending change without changing those bars ([large rooms](./multiplexer.md#large-rooms)).

### A theme or width change did nothing

`rimz start` and `rimz doctor` report a bundled theme name that does not resolve, a missing scheme path, or an inline `[colors]` block with a missing required key or an unparseable color. Start still opens the room and names the palette the sidebar keeps; other theme settings still apply ([theme fallback](./theme.md#color-scheme)). Fix the named source, or set the scheme through the command, which validates and refuses:

```sh
rimz config set theme "Catppuccin Mocha"
```

Two keys never reach a live sidebar at all. `theme.display.width_percent` and `max_cols` are read once, when the sidebar process starts, and `rimz reload` refetches in place without re-reading them. Press `<` and `>` in the sidebar to set the width now, or end the room and start it again. [Display](./theme.md#display) covers both.

### `rimz setup` dropped my config comments

`rimz setup` rebuilds each per-machine file from the shipped template and transfers your explicit values into the fresh document. Standalone comment lines do not survive that merge, and the merge report does not mention them. `rimz config set` edits the file in place and keeps its comments, so prefer it on a config you have annotated, and copy the file aside before rerunning setup.

## Reset and clean up

These commands touch state RimZ owns: its rooms, its runtime files, and the worktrees it created for you. Your main checkout and anything holding unlanded work stay put. Each one says exactly what it removes and what it keeps.

### Start a room clean

To skip recovering prior agents when a room is reborn, pass `--no-resume` to `rimz`, `rimz start`, or `rimz attach`. The room comes up empty instead of seeding the fleet you left.

Typed at a terminal, this is a one-way skip, not a deferred recovery: the agents that were not brought back are recorded as ended, and the next start without the flag has nothing left to seed from. From a script or any start with no terminal, the room still comes up empty but the prior top-level agents stay parked: a start into the running room tells you so, and `rimz agents resume <lane>` brings a lane back. Subagents those parked agents had running are closed, because a resumed parent relaunches any children it still needs. Their transcripts and history stay in the store, behind `rimz agents show` and `rimz transcript`.

```sh
rimz --no-resume    # come up empty: skip recovering prior agents
```

### Rebuild a wedged room with `rimz reset`

`rimz reset` is the escape hatch for a room that is stuck, or that came back wrong after a reboot. Every step is one you could run by hand: it tears the session down, sweeps the orphaned processes and the cached session state a rebuild would otherwise reuse, archives the room's records, then rebuilds and reattaches. It touches only this workspace's room.

```sh
rimz reset              # rebuild this workspace's room from clean state
rimz reset --yes        # skip the confirmation prompt (required off a TTY)
rimz reset --no-start   # tear down only, then print the rerun hint
rimz reset --hard       # also forget history, runs, and scratch
```

The rebuilt room comes up with no agents in it, whichever flags you pass. A plain reset keeps prior-agent history, transcripts, messages, run records, and scratch. `--hard` also deletes those transcripts, message history, runs, scratch, room temporary files, and prior-agent carryover. In a scoped room it first ends any background process an agent left running inside its scoped view, since that process still uses the temporary files being deleted; if one will not stop, the reset names it and asks you to stop it and run `rimz reset --hard` again. Rotated event archives and provider-owned session files remain. Standing fleet budget choices survive either reset.

### Sweep stale state with `rimz gc`

When stale state piles up, `rimz gc` cleans the current room: expired scratch, terminal runs and audit history, orphaned temp files, abandoned messages, and clean RimZ-marked worktrees whose work has landed with no live pane inside. It keeps anything dirty, unlanded, or unknown and reports why. Add `--all` to sweep other rooms and shared state, including dead workspace stores. It never creates a store. Open rooms sweep daily, with one elected machine sweep also covering closed rooms ([automatic sweeps](../reference/cli/maintenance.md#automatic-sweeps)). Run `--dry-run` first:

```sh
rimz gc --dry-run          # preview the current room, remove nothing
rimz gc                    # sweep the current room
rimz gc --older-than 1d    # tighten the cutoff to a day
rimz gc --all --dry-run    # preview every room and shared machine state
rimz gc --all              # sweep that machine-wide scope
```

A kept worktree carries every reason (`in use`, `uncommitted changes`, `unlanded work`, `unknown`) and its holders: agents, panes, loop tasks, team boards short of `Done`, and unfinished workflow runs. Cancel a holding run with `rimz workflow cancel <run-id>` before removing its tree. Nothing with unlanded work is ever swept.

### Where state lives, and full removal

Per-machine config lives under `~/.rimz/` (`config.toml`, `theme.toml`, `loop.toml`, `remote.toml`), and durable room state lives in the same home, one directory per project under `~/.rimz/ws/`. Both are plain files you can read and edit, and [`rimz paths`](../reference/cli/paths.md) prints every location.

To remove RimZ from the machine, `rimz uninstall` takes out installed hooks, running rooms, runtime state, and the binaries it finds; durable stores and per-machine config stay unless you ask for them:

```sh
rimz uninstall            # hooks, rooms, runtime state, binaries; keeps stores and config
```

`--state`, `--config`, and `--all` widen the removal to durable stores and per-machine config; the exact scope of each flag is in the [maintenance reference](../reference/cli/maintenance.md#uninstall-rimz). Project-local `.rimz/` directories and RimZ-owned worktrees stay in place, because they can hold project config and unlanded work.

## Filing an issue

Capture the state RimZ sees and attach it to the report:

```sh
rimz doctor --json --no-log-text --output rimz-doctor.json
```

The report carries the backend, versions, per-agent hook status, trust state, and the room health that most reports need. `--no-log-text` omits multiplexer log record text from summaries, samples, and excerpts in both JSON and human reports. Only severity, timestamps, counts, and Zellij module targets survive from the records, alongside RimZ's own diagnostic wording; other report sections are unchanged. A maintainer may ask for the unstripped report if those details are not enough to diagnose the problem.

## See also

- [Set up your machine](./setup.md): the first-pass configuration these fixes assume.
- [Security and trust](./security.md): the trust model, the scoped-view limits, and the presence grant behind three of the fixes above.
- [Multiplexer](./multiplexer.md): what a room asserts on Zellij and tmux, and how to change it.
- [CLI reference: maintenance](../reference/cli/maintenance.md): every flag on `reset`, `gc`, `reload`, `sidebar repair`, and `uninstall`.
