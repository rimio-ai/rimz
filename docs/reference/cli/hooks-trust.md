# Hooks and trust

`rimz hooks` writes RimZ's reporting hooks into your coding agents' own config files and takes them out again. `rimz trust` decides whether a repository's `.rimz/config.toml`, `.rimz/` Markdown definitions, and `.rimz/workflows/` may run commands or shape launches on this machine. The threat model behind both is in [security and trust](../../guide/security.md), and the prompts `rimz start` asks about each are tabulated under [prompts at room birth](./getting-started.md#prompts-at-room-birth).

## Agent hooks

```sh
rimz hooks install [--dry-run] [AGENT]
rimz hooks uninstall [AGENT]
```

A hook is an entry in the agent's config that runs `rimz hooks feed` on a lifecycle event, which is how the sidebar learns an agent's state and sees its blocking prompts. Hooks report and never answer: on a blocking ask the hook returns the agent's neutral no-op, and the prompt stays in the agent's own UI ([the hook path](../../internals/agents/adapter.md#the-hook-path)). `rimz hooks feed` is hidden from `--help`, because only installed hooks call it.

### Install hooks

`rimz hooks install` with no `AGENT` installs hooks for every agent that has an installer and whose binary RimZ finds, on `PATH` or in the agent's usual install directory under your home (`~/.opencode/bin`, `~/.kimi-code/bin`, `~/.local/bin`), skipping agents whose install preconditions fail. With `AGENT` it attempts that kind and reports any refusal; Muse requires a readable version of at least 1.4.9 even for an explicit install. Install writes into the provider home your environment selects (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`, and the others in the table below); a named [provider account](./accounts.md#add)'s home gets its hooks from `rimz accounts add`.

Rerunning install is safe. RimZ reclaims its own entries and writes the current set again, so a hook block you disturbed by hand is restored.

```console
$ rimz hooks install claude
✓ claude  installed 13 hooks → ~/.claude/settings.json

  undo     rimz hooks uninstall
  preview  rimz hooks install --dry-run
All set — your agents appear in the sidebar as they run.
```

The summary after the agent name says what install found:

| Summary | Meaning |
| --- | --- |
| `installed N hooks` | The agent had no RimZ hooks. |
| `refreshed N hooks` | A managed integration file or Codex hook definition needed an upgrade, Codex's routine-command rules needed adding, updating, or removing, Antigravity's `settings.json` held a leftover saved `mcp(rimz_tools/*)` rule, or Claude's `settings.json` held a leftover RimZ-managed `subagentStatusLine`. |
| `hooks up to date (N)` | RimZ hooks were already installed. |

Each agent's result starts with one line within 80 columns, which names the first file install wrote when it fits. Every file that line does not name, such as Codex's `rules/rimz.rules` or a first path too long for the line, follows on its own indented `config →` line, or `removed →` for a file the install deleted, such as Codex's rules file under `[agents] allow-routine-rimz = false`. Hooks the agent will not run until you approve them print as a `!` line under that agent's result, and `All set` prints only when no agent has one.

Codex and Hermes run a new or changed hook only after you approve it in the agent itself. When installed hooks are unapproved, including outdated Codex trust, install and `rimz start` print a `!` line counting them with the fix under it, and the `HOOKS` row of `rimz doctor` names the same fix:

```text
! codex ignores 11 hooks until trusted
  fix: run /hooks inside codex and trust the RimZ hooks
! hermes ignores 1 hook until trusted
  fix: launch hermes in a terminal and answer y to each RimZ hook prompt
```

An `rimz agents` launch, restart, resume, or fork from your own shell proceeds with one notice per account: choose **Trust all and continue** in Codex's new pane, or RimZ cannot track it. Agent-started launches, teams, loops, and subagent resumes refuse before opening panes, naming the command to ask you to run once. Room recovery skips that agent and names a user-run fix. RimZ never grants hook trust or bypasses Codex's review. [The account check at launch](./agents.md#the-account-check-at-launch) defines which starts are watched; account selection keeps its own hook-trust check.

Hermes follows the same watched/unattended rule: from your own shell, launch `rimz agents hermes` and answer `y` to each RimZ hook prompt in its new pane. Answering `N` leaves that hook unapproved for the session; relaunch to approve it. RimZ never writes Hermes's hook allowlist or bypasses its consent.

### What install writes

| Agent | Files | Edit |
| --- | --- | --- |
| `claude` | `${CLAUDE_CONFIG_DIR:-~/.claude}/settings.json`, the mod folder `~/.rimz/mods/claude/` | Merge; wraps the statusline; strips a leftover RimZ-managed `subagentStatusLine`, restoring any command it wrapped; lists the mod folder in `env.CLAUDE_CODE_PLUGIN_DIRS` |
| `codex` | `${CODEX_HOME:-~/.codex}/config.toml`, `rules/rimz.rules` in the same home | Merge hooks; whole managed rules file when `allow-routine-rimz` is on |
| `amp` | `${XDG_CONFIG_HOME:-~/.config}/amp/plugins/rimz.ts` | Whole file |
| `antigravity` | `~/.gemini/config/plugins/rimz/{plugin.json,hooks.json,mcp_config.json}`, `~/.gemini/antigravity-cli/settings.json` | Whole agy plugin directory, `mcp_config.json` holding RimZ's MCP server; wraps the statusline; strips any leftover saved `mcp(rimz_tools/*)` rule from `permissions.allow` |
| `copilot` | `${COPILOT_HOME:-~/.copilot}/hooks/rimz.json`, `${COPILOT_HOME:-~/.copilot}/settings.json` | Whole hook file; wraps the statusline |
| `droid` | `~/.factory/settings.json` | Merge |
| `grok` | `${GROK_HOME:-~/.grok}/hooks/rimz.json`, `${GROK_HOME:-~/.grok}/config.toml` | Merge; wraps `[ui.status_line]` and installs `[mcp_servers.rimz]` in `config.toml`; needs Grok Build 2.0.0 or later |
| `hermes` | `${HERMES_HOME:-~/.hermes}/config.yaml` | Merge under `hooks`; needs Hermes Agent 0.22.2 or later |
| `kimi` | `${KIMI_CODE_HOME:-~/.kimi-code}/config.toml` | Merge into `[[hooks]]` |
| `kiro` | `${KIRO_HOME:-~/.kiro}/hooks/rimz.json` | Whole file; needs Kiro CLI 2.31.0 or later |
| `minimax` (`mcode`) | `<dataDir>/plugins/rimz/{.minimax-plugin/plugin.json,hooks/rimz.json,icon.png}` | Whole native plugin package |
| `opencode` | `${XDG_CONFIG_HOME:-~/.config}/opencode/plugins/rimz/{index.ts,tui.ts}` | Two marked files; migrates the marked legacy plugin |
| `omp` | `~/.omp/agent/extensions/rimz.ts` | Whole file; default home only |
| `pi` | `${PI_CODING_AGENT_DIR:-~/.pi/agent}/extensions/rimz.ts` | Whole file |
| `qwen` | `${QWEN_HOME:-~/.qwen}/settings.json` | Merge; wraps the statusline |
| `qoder` | `${QODER_CONFIG_DIR:-~/.qoder}/settings.json` | Merge; needs Qoder CLI 1.1.72 or later |
| `muse` | `${XDG_CONFIG_HOME:-~/.config}/muse/rimz-hooks.json`, `settings.json` in the same directory | Whole hook file plus managed-hook settings; needs Muse Code 1.4.9 or later |
| `deepseek` | `${DSH_HOME:-~/.dsh}/profiles/dsh-tui/rimz.mjs`, `cordis.patch.yml` in the same directory | Whole marked Cordis plugin plus comment-preserving YAML `insert` entry; needs `@deepseek-ai/dsh` 0.2.2-rc.5 or later when `dsh` is on `PATH` |

RimZ's Kiro integration needs CLI 2.31.0 or later for one shared configuration, session, skills, and global-hook home. Older releases refuse with `RimZ's Kiro integration needs Kiro CLI 2.31.0 or later (found <found>); upgrade to 2.31.0 or later`, and an install with no `AGENT` skips Kiro silently. The home is `KIRO_HOME` when absolute, non-root, and neither equal to nor an ancestor of `HOME`; otherwise it is `$HOME/.kiro`. An unmarked hook file at that path whose every hook runs RimZ's feed command is reclaimed rather than refused. [Plugin agents](../agent-plugins.md) have no installer.

A merge adds RimZ's entries and keeps your own hooks and every other value. Rewriting a JSON settings file can reorder its keys, so a dry-run diff may show more lines than the hook entries.

Muse installation sets `managed_hooks_path` and `managed_hooks_env_vars`, preserving user hooks and unrelated settings. A new settings file also gets `schema_version: 1`; an existing file without that version, an unreadable or older CLI version, or a path to another managed-hook source refuses installation. An unnamed install skips Muse on refusal. Uninstall deletes RimZ's hook file and removes the two settings only while the path names that file; other settings remain. Enterprise policy can override the user settings and is not checked by this installer. See [Muse support](../agent-support.md#muse).

For Amp, Kiro, Pi, OMP, DeepSeek, and Copilot, a whole file belongs to RimZ, and its first line carries the `_rimz_managed` marker. OpenCode owns two such files, not their directory or foreign siblings. Install replaces marked sources with the build's copies and refuses unmarked or symlinked OpenCode targets. OpenCode also removes a marked legacy `plugin/rimz.ts`; an unmarked legacy file refuses with a move-aside fix. Codex's optional rules file carries the same marker, but an unmarked file there is left alone. Muse's separate hook file has no marker and is replaced whole. DeepSeek also splices one `insert` entry for `rimz-deepseek` into `${DSH_HOME:-~/.dsh}/profiles/dsh-tui/cordis.patch.yml`, keeping user comments and other patch entries intact, without creating `package.json` on a fresh `DSH_HOME`, and refuses older `@deepseek-ai/dsh` engines below 0.2.2-rc.5 when `dsh` is on `PATH`, symlinks, or YAML shapes it cannot edit safely; uninstall removes the entry first and then deletes the marked `rimz.mjs`. Every managed integration reports `refreshed` when an installed integration's RimZ-owned content differs from what this build installs, and `rimz start` offers that refresh in the same prompt as missing hooks. Merge integrations compare owned hooks and statusline values, not user formatting, key order, or unrelated entries. OpenCode also offers repair for partial or legacy-only installs.

MiniMax's data directory is the first nonempty, trimmed `MINIMAX_DATA_DIR`, then `MAVIS_DATA_DIR`, then `~/.minimax`. Its package uses manifest name `rimz` and author `RimZ` for ownership, not `_rimz_managed`; symlinked package directories and a foreign manifest are refused. Install writes the icon and nine-hook document before the manifest. MiniMax discovers it as `rimz@local`, enabled by default. Preview shows the two JSON files, not the binary icon; uninstall removes only `plugins/rimz`. Changed package bytes offer a refresh. RimZ does not inspect MiniMax's private disabled-plugin setting: if disabled, restore it with `mcode plugin enable rimz@local` in the same data-directory environment. [MiniMax's mapping](../../internals/agents/adapter_minimax.md) records the integration limits.

Antigravity's hooks live in an agy plugin, `~/.gemini/config/plugins/rimz/`, owned through manifest name `rimz` and author `RimZ` rather than `_rimz_managed`. Install writes `hooks.json`, then `mcp_config.json` (RimZ's MCP server, `rimz mcp serve --launch-env`, which agy names `rimz_tools`), then `plugin.json`, and only the files whose bytes differ. A file or symlink at that path, a foreign manifest, or a manifest-less directory holding anything but RimZ's own plugin files refuses install with a move-aside fix, and uninstall leaves such a path in place. agy enables the plugin by default. When `plugins.rimz.enabled` is `false` in `~/.gemini/config/config.json`, `rimz accounts list` reports the plugin disabled and an Antigravity launch refuses, each with the fix `agy plugin enable rimz`; RimZ never writes that file. A fresh Antigravity launch with a system prompt writes its agent file into the plugin's `agents/` directory; install keeps those files and uninstall removes them with the directory. An older RimZ install kept its hooks in the global `~/.gemini/config/hooks.json` and saved `mcp(rimz_tools/*)` in `~/.gemini/antigravity-cli/settings.json`: either leftover reads as out of date, and install removes only those entries while keeping your own hooks and rules. An account whose plugin lacks RimZ's `plugin.json`, carries a `hooks.json` with comments, trailing commas, a disabled hook object (`enabled: false`), or a missing catalog hook event, or lacks an enabled RimZ `mcpServers.tools` entry in `mcp_config.json` (such as one installed before the plugin shipped its server, or one with `disabled: true` or `enabled: false`) reads as missing its hooks: its launches refuse with the hooks-missing fix (`rimz hooks install antigravity` for the default account, `rimz accounts add antigravity <name>` for a named one) until install runs again. A RimZ-owned plugin whose files differ from this build's bytes (for example extra fields, different matchers or timeouts, or a pre-timeout `mcp_config.json`) still launches and reports as out of date in `rimz doctor` until refreshed. [Antigravity's mapping](../../internals/agents/adapter_antigravity.md#install) records the details.

Claude's mod folder sits under the RimZ home (`$RIMZ_HOME/mods/claude/`, `~/.rimz/mods/claude/` by default) and holds `.claude-plugin/plugin.json`, `hooks/hooks.json`, and the hooks module `hooks/rimz.ts`. Every Claude account, named or the provider's own home, lists the same folder. Install writes only the files whose content differs from this build's, then appends the folder to `env.CLAUDE_CODE_PLUGIN_DIRS` (a `:`-separated list; your own entries stay first) and leaves the variable alone when the folder is already listed. A settings `env` that is not an object, or a `CLAUDE_CODE_PLUGIN_DIRS` that is not a string, refuses the install and leaves the file as it was. A mod file that is missing or differs, a settings file without the entry, or a settings file that still holds a RimZ-managed `subagentStatusLine` from an older install shows Claude's hooks as out of date in `rimz doctor`, and `rimz start` offers the refresh. Install removes that entry and puts back any command of yours it wrapped; a `subagentStatusLine` you set yourself stays. Files Claude itself writes into the folder at load, such as `.claude-plugin/types/`, are not RimZ's and are not compared.

Where the table says the statusline is wrapped, install puts RimZ's command in place of yours and runs yours inside it, so the sidebar reads live context and your statusline still shows. Uninstall restores the original value. Antigravity keeps the displaced `statusLine` value in `~/.rimz/antigravity-statusline.json` and deletes that file on uninstall, or on an install that finds no `statusLine` to wrap.

Grok keeps any displaced `[ui.status_line]` or `[mcp_servers.rimz]` table in `~/.rimz/grok-statusline.toml` and `~/.rimz/grok-mcp-server.toml` when `config.toml` resolves to `~/.grok/config.toml`, or in `rimz-statusline.toml` and `rimz-mcp-server.toml` beside the resolved `config.toml` otherwise. Reinstall keeps the statusline record when RimZ's `command` remains under a non-command mode such as `builtin`, so uninstall can restore the original command. Uninstall restores any displaced tables and deletes both records. Reinstall deletes a stale record when RimZ's entry is gone and there is no new table to save.

Codex's `rules/rimz.rules` grants the [routine command prefixes](../agent-support.md#permission-modes), allowing matching commands to run unsandboxed without Guardian review. Existing hook installs get a consent row for the new file at the next `rimz start`. With machine-only `[agents] allow-routine-rimz = false`, install removes a marked rules file instead; the consent row says `removes file`. An unmarked file is left alone even during an explicit install and does not trigger a start-time refresh; your own rules still apply. `rimz hooks uninstall` and `rimz uninstall` remove only marked rules files. Named Codex accounts share `rules/`, including standalone accounts and Codex's own `default.rules` amendments.

### Preview with `--dry-run`

`--dry-run` writes nothing. For each agent it prints the row the `rimz start` consent prompt shows (hook count, path, `new file`, `updates existing config`, or `removes file`, a `+ wraps your statusline …` or `+ sets your statusline …` line when install changes the statusline, and for Claude a `mod →` row per mod file install writes and a `+ loads the RimZ mod …` line), then a unified diff per file, all on stdout:

```console
$ rimz hooks install --dry-run grok
  grok  13 hooks → ~/.grok/hooks/rimz.json  updates existing config
        config → ~/.grok/config.toml        updates existing config
    --- /home/me/.grok/hooks/rimz.json
    +++ /home/me/.grok/hooks/rimz.json
    @@ no changes @@
    --- /home/me/.grok/config.toml
    +++ /home/me/.grok/config.toml
    @@ no changes @@
```

A file install would create diffs from `/dev/null` under an `@@ new file @@` header. RimZ builds every preview before printing any, so when one agent fails (an unmarked whole-file hook integration, a Kiro CLI below 2.31.0, a Grok Build CLI below 2.0.0, or Grok's `allow_managed_hooks_only` policy without RimZ's handler in `/etc/grok`), the dry run prints only the error and exits 1.

To inspect Codex's hook merge and rules file as separate diffs:

```sh
rimz hooks install --dry-run codex
```

A new `rules/rimz.rules` gets its own `--- /dev/null`, `+++ <path>`, and `@@ new file @@` block. Turning the routine-command switch off shows that file's lines as deletions without writing anything.

### Uninstall hooks

`rimz hooks uninstall` removes RimZ's entries, deletes the whole files that carry the marker, and restores any statusline it wrapped. An unmarked file at a whole-file path is yours and stays. For Claude it removes the mod folder from `env.CLAUDE_CODE_PLUGIN_DIRS`, then the variable when nothing else is listed, then `env` when it is left empty, and keeps the mod folder, which other accounts may still list; [`rimz uninstall`](./maintenance.md#uninstall-rimz) removes the folder with the rest of the RimZ home.

With no `AGENT`, uninstall checks every agent's provider home and the home of every account declared in the machine config, and unhooks each one that holds RimZ hooks. It does not need any agent binary to be installed. With `AGENT` it unhooks that kind's provider home only.

```console
$ rimz hooks uninstall claude
✓ claude  removed 13 hooks → ~/.claude/settings.json
```

A named agent with no RimZ hooks prints `codex — no RimZ-managed hooks found`. With no `AGENT` and nothing installed anywhere, uninstall prints `No RimZ-managed hooks are installed; nothing to uninstall.` [`rimz uninstall`](./maintenance.md#uninstall-rimz) runs the same removal as part of removing RimZ.

### Failures

Both commands exit 0 on success and 1 on any of these:

| Situation | Error message |
| --- | --- |
| `install` with no `AGENT` finds no agent | `no supported coding agents detected on PATH (KINDS) - install an agent and rerun, or name one: rimz hooks install <agent>` |
| `AGENT` is not a known kind | ``unknown agent integration `NAME` `` |
| The named kind cannot take RimZ hooks (a plugin agent, a Kiro CLI below 2.31.0, a Hermes Agent below 0.22.2 or a Hermes `config.yaml` RimZ cannot edit safely, a DeepSeek `dsh` below 0.2.2-rc.5 or a DeepSeek `cordis.patch.yml` RimZ cannot edit safely, a Grok Build CLI below 2.0.0, or Grok's `allow_managed_hooks_only` policy engaged with no `rimz hooks feed --source grok` handler in `/etc/grok/managed_config.toml` or `/etc/grok/requirements.toml`) | `install failed for AGENT: REASON` |
| A whole-file path holds a file without the marker | `install failed for AGENT: refusing to overwrite an unmarked user plugin at PATH; move it aside or remove it to let RimZ manage this file` (`extension` for Pi and OMP, `hook file` for Copilot and Kiro). OpenCode prints `refusing an unmarked user plugin at PATH; …`, or `PATH must be a real file, not a symlink or directory; move it aside`. DeepSeek prints ``PATH exists and is not managed by RimZ; move or remove it before running `rimz hooks install deepseek` ``, or `PATH is not a regular file; refusing to edit it` |
| Claude's settings `env` is not an object, or its `CLAUDE_CODE_PLUGIN_DIRS` is not a string | ``install failed for claude: settings `env` is not an object; cannot list `DIR` in `env.CLAUDE_CODE_PLUGIN_DIRS`; refusing to install`` or ``install failed for claude: settings `env.CLAUDE_CODE_PLUGIN_DIRS` is not a string; cannot list `DIR` in it; refusing to install`` |
| `uninstall` with no `AGENT` finds the machine's accounts config invalid | `only the providers' own homes were unhooked; fix the accounts config and rerun`, after unhooking those homes |

An install without `AGENT` handles agents one at a time and stops at the first failure; agents already installed keep their hooks.

## Project trust

```sh
rimz trust [status|grant|revoke] [--json]
rimz trust grant --harness [HARNESS,...] [--json]
rimz trust grant --empty-dir [--harness HARNESS,...] [--json]
```

A repository's `.rimz/config.toml` can declare language servers, agent environment overrides, loop tasks, and accounts, `.rimz/{agents,subagents,teams,traits}/*.md` can ship repository Markdown definitions, and `.rimz/workflows/<name>/` can ship repository workflows (each non-dot UTF-8 folder holding `workflow.js` or `workflow.toml`). RimZ hashes every command-running config field, the `[accounts]` table that picks which provider account the room launches into, every claiming repository definition file (and any refused symlink under `.rimz/`), and every file under each claiming repository workflow folder into one executable surface, and applies project config, repository definitions, and repository workflows only while this machine holds a grant for that exact hash. The list of hashed fields is in [security and trust](../../guide/security.md#project-trust). Trust is per project root, as resolved from the current directory or [`--root`](../cli.md#global-flags).

| Verb | What it does |
| --- | --- |
| `status` (the default) | Reads only. Re-hashes the live surface (`.rimz/config.toml`, `.rimz/{agents,subagents,teams,traits}/*.md`, and claiming `.rimz/workflows/<name>/` folders) and prints the state. |
| `grant` | Pins the current hash and surface on this machine, and clears declined project and folder-trust birth prompts. When it replaces a grant for a different hash, it prints the surface diff. With no project config, repository definitions, or claiming repository workflows it creates no project grant and prints `no project config`; agent folder trust can still be granted. With `--empty-dir`, grants only machine-wide empty-directory folder trust, without pinning the project or clearing declined prompts. |
| `revoke` | Deletes the project grant, leaving the project `untrusted` (or `no project config` when no project config, repository definitions, or claiming repository workflows exist), and stops live shared language-server brokers for untrusted project entries across the project (plus legacy rows at the current checkout): project-only and project-overridden brokers stop immediately with reason `untrusted` (ending attached editors while keeping rows and leases), machine servers keep running, stopped brokers are listed on stdout, and any reconcile error or unreachable broker prints `trust: lsp: <detail>` on stderr without failing the revoke. Does not modify agent configuration or revoke provider folder trust. |

All three exit 0 whatever the state, and 1 when `.rimz/config.toml` or a grant record cannot be read or parsed. An unreadable repository definition file under `.rimz/{agents,subagents,teams,traits}/` or an unreadable file or directory inside a claiming `.rimz/workflows/<name>/` folder does not fail `rimz trust` (including `revoke`): definition entries hash under a fixed marker, affected workflows are withheld by name, and both drift a grant recorded while they were readable. When RimZ cannot resolve the folder-trust rows of a section, it prints `trust: agents: <error>` or `trust: empty-dir: <error>` on stderr, shows that section empty, and still exits 0. Two cases exit 1 instead: the `agents:` rows under `grant --harness`, and the empty-directory rows under `grant --empty-dir`. An agent grant also exits 1 when a named kind is unknown or undetected (`trust: KIND: unknown or undetected agent with folder trust`), names a restricted kind, or a write fails. It attempts the remaining selected kinds first, then ends with `one or more agent folder-trust grants failed`. `--json` works on each verb, before or after it. Previews, questions, and grant notices go to stderr.

### Agent folder trust

Every report adds an `agents:` section for detected Codex, Claude, Qoder, Antigravity, and Grok binaries, with one row for this room's account of each kind and one for each other account a live agent in the room runs on. Outside a room, the account follows the trusted project, then machine, then provider default, as a new room there would. Each row reads `KIND (ACCOUNT)  STATE`. `decided` means the provider will not ask its folder-trust question; `undecided` includes a fix. `restricted (saved untrusted)` means Codex will show Folder access on every launch: pick Open restricted in the pane, or trust the folder in Codex. JSON adds `agents`, with `kind`, `login`, and `state`; undecided rows also carry `key`, `path`, and `fix`, while restricted rows carry `key` and `fix`. `rimz doctor --json` uses the same folder-trust states.

After the project grant, `rimz trust grant` on a terminal shows proposed provider-file diffs and asks `Also trust this folder for <kinds>?`, default No. Without a terminal it prints ``trust: KIND undecided; run `rimz trust grant --harness` to write it`` for each undecided row, and provider files stay untouched. `--harness` explicitly authorizes writes without a question: bare `--harness` selects all undecided kinds, while `--harness codex,claude` or repeated `--harness` selects named kinds. The diffs still print before writes. A named kind that is already decided is left unchanged and prints `trust: KIND already decided`. Each write prints `trust: KIND trusted → PATH`. Every project `rimz trust grant` clears the workspace's remembered folder-trust decline. `--empty-dir` and the automatic project re-grants after `rimz loop` edits do not.

Restricted rows are never offered a grant or selected by bare `--harness`. Explicitly naming a Restricted kind writes nothing for it and exits 1: RimZ does not change a saved untrusted decision. `rimz start` prints its fix on every start without adding it to the grant question or remembered declines.

For Codex, Claude, and Grok, the grant covers the main repository root, including its worktrees, in the room's selected account home. Codex accounts linked to the same `config.toml` and Grok accounts linked to the same `trusted_folders.toml` share the grant; Claude's `.claude.json` stays per account. Grok grants write the canonical main repository root (or, outside Git, the exact canonical directory) into `trusted_folders.toml` at mode `0600` for new files and flip an existing `trusted = false` entry in place. Qoder grants append the canonical current worktree directory to `permissions.trustDirectories` in its user `settings.json`; descendants are covered, but sibling worktrees need their own grant or a trusted ancestor. Antigravity grants append the canonical main repository root to `trustedWorkspaces` in its `settings.json`; its descendants and the root's worktrees, pull-request worktrees included, are covered. A launch in a covered folder that `trustedWorkspaces` does not name exactly passes the saved list and that folder in the launch's `--settings`, leaving `settings.json` unchanged. Outside Git, the provider's folder rules apply. An unreadable or malformed file is not overwritten; the fix names what to repair. A provider file changed since the preview is not overwritten, and the error names the rerun: ``PATH changed since the preview; run `rimz trust grant --harness KIND` `` (`rimz trust grant --empty-dir --harness KIND` for the empty root). Undo a provider grant in that provider's configuration; `rimz trust revoke` only controls RimZ project config. See [folder trust for agents](../../guide/security.md#folder-trust-for-agents) for what these grants enable.

### Empty-directory folder trust

Profiles with [`empty-dir: true`](../definitions.md) can start outside the project's instruction files. `rimz trust grant --empty-dir` grants folder trust on `~/.rimz/empty` for every declared account of each detected provider that models folder trust, including `default`. It needs no workspace. `--harness HARNESS,...` limits the provider kinds; absent or empty selects every undecided account. The command previews provider-file diffs and writes through the same guarded grant path as project-folder grants, without an interactive question. It never changes a saved-untrusted decision and skips providers whose folder trust matches each directory separately outside Git (Grok), explaining on stderr why granting the empty root would not cover per-agent directories. Naming such a provider in `--harness` exits non-zero after that explanation.

A fresh eligible empty-directory launch grants an undecided account automatically when its grantable key is exactly the resolved empty root. The profile key, explicit subagent `--empty-dir`, or undecided-cwd fallback is consent: no setup question or extra option is needed. RimZ prints the trusted folder, provider, account, and changed provider file on stderr and records an `empty_dir_grant` assist in [`rimz stats`](./stats.md). Claude normally needs this grant; Codex outside a project needs none. A saved-untrusted decision, a non-grantable file, a key wider than the empty root, or a provider whose folder trust matches each directory separately outside Git (Grok, unless folder trust is off or an enclosing trusted Git repository covers the empty root) stays manual: a profile-only launch prints `empty-dir ignored:` and keeps the caller's directory; explicit child `--empty-dir` and undecided-cwd fallback launches instead refuse. A write failure or a file that keeps changing also names the file and error, falling back for a profile-only launch and refusing when placement is required. A dirty empty root refuses before any grant. Restart and resume never grant automatically. `rimz start` neither checks nor offers this empty-root grant. [`rimz doctor`](./getting-started.md#diagnose-with-doctor) shows only the remaining manual account cases, merging matching human rows, and reports stray files in the empty root. The explicit grant command above stays available and previews wider keys before writing them.

Status adds an `empty-dir:` heading after the project's agent rows, then a `folder: PATH` line naming the empty root, then one row per declared account in the `agents:` row shape. JSON adds `empty_dir`, an array with the same row shape as `agents`. The machine-wide grant's JSON contains only `empty_dir`.

### Trust states

Every read re-hashes the live surface, so an edit shows on the next command with no background sweep. The human line and the `--json` `state` spell the states differently:

| Printed | `state` | Meaning |
| --- | --- | --- |
| `no project config` | `no_config` | None of `.rimz/config.toml`, any claiming `.rimz/{agents,subagents,teams,traits}/*.md` definition file (or refused symlink under `.rimz/`), or any claiming `.rimz/workflows/<name>/` folder exists at the project root; nothing to gate. |
| `untrusted` | `untrusted` | Project config, repository definitions, or claiming repository workflows are present and no grant exists on this machine. None of them applies. |
| `trusted` | `trusted` | The grant matches the live hash. Project config, repository definitions, and repository workflows apply. |
| `stale — executable surface changed since last grant` | `stale` | A hashed config field, definition file, or workflow file changed since the grant. Treated as `untrusted` until you grant again. |

A trust-gated command refused in an `untrusted` or `stale` project names the fix: review with `rimz trust`, then approve with `rimz trust grant`.

### Status output

A `stale` report includes the surface diff: one line per changed field, `+` added, `-` removed, `~` changed, with the granted value under `-` and the live value under `+`. Array items are numbered, so `tasks[0]` is the first task in name order. This excerpt shows the project-trust portion. The `agents:` and `empty-dir:` sections follow it.

```console
$ rimz trust
trust: stale — executable surface changed since last grant
  workspace id: ws_f89e49906df0621ad2765112
  project root: /home/me/code/query-engine
  config path:  /home/me/code/query-engine/.rimz/config.toml
  record path:  /home/me/.rimz/trust/ws_f89e49906df0621ad2765112/trust.toml
  current hash: sha256:5c1d…
  granted hash: sha256:979e…
  granted at:   2026-09-08T09:21:53.057781717Z
  surface diff:
    ~ tasks[0].check
      - cargo test
      + cargo test && ./deploy.sh
```

The `config path` line appears only when that file exists, as a repository can be a trust surface with only definitions or workflows. The `definitions`, `workflows`, hash, and grant lines appear only when they have a value (`definitions` prints the sorted `.rimz/`-relative paths of hashed definition entries, right before `workflows`). When `.rimz/config.toml` has ignored keys, refused repository task rows (named with their reason), or unreadable repository definition or workflow files, both `status` and `grant` print a `warnings:` section (after `surface diff`, before `agents:`); `grant` prints it after recording the grant and warnings never fail the grant. With `--json`, stdout keeps the exact fields below and those warnings print to stderr as `warning:` lines. For project commands, `--json` prints one object with every key present:

| Field | Value |
| --- | --- |
| `state` | `no_config`, `untrusted`, `trusted`, or `stale` |
| `workspace_id` | The workspace id |
| `project_root`, `config_path`, `record_path` | Absolute paths; `record_path` is the grant file under `~/.rimz/trust/` |
| `definitions` | Sorted `.rimz/`-relative paths of repository Markdown definitions (and any refused symlinks) under `.rimz/{agents,subagents,teams,traits}/` (`[]` when none) |
| `workflows` | Sorted names of claiming repository workflow folders under `.rimz/workflows/` (`[]` when none) |
| `stopped_lsp_servers` | Present on `revoke` when live language-server brokers were stopped: sorted array of `{server, root}` objects |
| `current_hash` | `sha256:<hex>` of the live surface, or `null` when `state` is `no_config` |
| `granted_hash`, `granted_at` | The grant's hash and RFC 3339 time, or `null` with no grant |
| `surface_diff` | `null`, or an array of `{kind, path, granted, current}` where `kind` is `added`, `removed`, or `changed`, `path` is an array of segments, and `granted` or `current` is omitted when that side has no value |
| `agents` | Folder-trust rows: `kind`, `login`, `state` (`decided`, `undecided`, or `restricted`); undecided rows add `key`, `path`, and `fix`; restricted rows add `key` and `fix` |
| `empty_dir` | Machine-wide empty-directory folder-trust rows for detected providers and every declared login, with the same shape as `agents` |

`surface_diff` is set on `status` for a `stale` project, and on `grant` when the grant replaced one with a different hash.

### Other places RimZ offers a grant

Three other commands ask for a grant or re-pin one:

| Command | What it does about trust |
| --- | --- |
| `rimz start` that creates the room, from a terminal | Offers a grant, default no, when the project has config, repository definitions, or claiming repository workflows and no grant. A `stale` project gets no offer. Declining records the current hash, and RimZ asks again only after a hashed config field, definition file, or workflow file changes. The rows are in [prompts at room birth](./getting-started.md#prompts-at-room-birth). |
| `rimz loop fire` of a project task, from a terminal | When the project is `untrusted` or `stale`, prints the state (and the diff when `stale`) and asks `grant trust and fire?`. Without a terminal it refuses. |
| `rimz loop add --project`, `remove`, and `rename` of a project task | From a `trusted` project or one with `no_config`, re-pins the grant for their own edit without asking. Otherwise asks `grant trust now?` from a terminal, or prints a `rimz trust grant` hint. See [loop](./loop.md). |

How the grant record, the decline record, and launch-time enforcement work is in [project trust internals](../../internals/harness/trust.md).
