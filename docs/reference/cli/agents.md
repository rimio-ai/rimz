# Agent control CLI

`rimz agents` launches agents into panes and reads and drives the agents already running in the room. `rimz agents list` lists the current channel's agent cards; `rimz agents <SPEC> [PROMPT]` launches; bare `rimz agents`, with no verb and no spec, refuses with exit 2, prints the `list` command to run, and follows it with the orientation below; each subcommand below acts on launches, lanes, or one agent. Run these commands from inside the room, or from any directory that resolves to the same workspace ([which room a command reaches](../cli.md#which-room-a-command-reaches)). `rimz agents --help` prints the same orientation; `rimz agents launch --help` prints the launch flags, and `rimz agents <subcommand> --help` every flag of one verb.

```console
$ rimz agents
error: `rimz agents` needs a verb or a launch spec; to list agents, run `rimz agents list`

    rimz agents list ['#lane']     agent cards (this lane; --all for the room)
    rimz agents <SPEC> [PROMPT]    launch (same as `rimz agents launch`)

  See:     list  show  logs  history  top  attribution
  Drive:   focus  wait  stop  restart  compact  refresh  mark  fork  molt  tune
           hibernate
  Start:   launch  resume  profiles  explain
  Define:  validate  register  check
```

Why you would launch through RimZ instead of the bare CLI is the [agents guide](../../guide/fleet.md). Profiles, commands, and teams are configured in the [configuration guide](../../guide/configuration.md#agent-profiles-commands-and-teams), and the launch machinery is [fleet.md](../../internals/harness/fleet.md).

| Task | Commands | Section |
| --- | --- | --- |
| Launch agents, a layout, or a team role | `rimz agents <SPEC>`, `launch` | [Launch agents](#launch-agents) |
| Run one scripted, exit-coded turn | `rimz agents <SPEC> <PROMPT> -p` | [Supervised runs](#supervised-runs--p) |
| Reopen closed agents | `resume @<ref>`, `--continue`, `resume [SCOPE]` | [Resume agents](#resume-agents) |
| See what a launch would run | `profiles`, `explain` | [Inspect profiles and launch plans](#inspect-profiles-and-launch-plans) |
| Check machine definitions | `validate` | [Validate definitions](#validate-definitions) |
| Add a third-party harness | `register`, `check` | [Register a third-party kind](#register-a-third-party-kind) |
| Read and drive running agents | `list`, `show`, `logs`, `history`, `attribution`, `top`, `focus`, `fork`, `wait`, `refresh`, `mark`, `stop`, `restart`, `compact`, `hibernate` | [List and manage agents](#list-and-manage-agents) |
| Retune one agent's keep-warm, compaction, or spend cap | `tune` | [Tune a session](#tune) |

Neighbouring commands have their own pages: [`rimz teams`](./teams.md) launches and drives configured teams, [`rimz subagents`](./subagents.md) launches supervised children from an agent, [`rimz message`](./message.md) talks to live agents, [`rimz transcript`](./transcript.md) reads the chat log, [`rimz pane`](./pane.md) reads and types into raw panes, and [`rimz worktree`](./worktree.md) manages worktree lanes.

## Addressing agents

Every command that names an agent uses one address grammar: `@<handle>` names who, an optional `#<channel>` names the lane, and a raw pane id names one pane exactly. This section is the one definition; `message`, `transcript`, `pane capture`/`send`/`focus`, and the `agents` management verbs all assume it. The resolution rules behind it are in [fleet.md → The address](../../internals/harness/fleet.md#the-address).

These handles name one agent:

| Handle | Names |
| --- | --- |
| `@coder` | A team or ad-hoc role. It follows the agent's current conversation across `restart` and `molt`: a session they replaced never receives it, and a replacement pane that fails before its wrapper binds leaves the role with the old session. Earlier conversations in the same seat stay readable through `show`, `history`, and `fork` but never receive messages. |
| `@writer` | An explicit name from a single-agent launch, such as `rimz agents claude --name writer`. It follows the agent's current session across `restart` and `molt`: a replaced session does not answer to its name and stays reachable by its session id or prefix. |
| `@swift-otter` | The pet name RimZ gives every launch. Like an explicit name, it follows the agent's current session across `restart` and `molt`. |
| `@claude-2` | A kind plus ordinal. Still accepted as a selector; listings show the pet name instead. |
| `@<session-prefix>` | A leading slice of the provider session id. |
| `@me` | The calling agent, from an agent pane: accepted by single-agent commands, direct messages, and loop delivery targets. `me` is reserved and cannot name an agent, profile, command, or team. |
| `@leader` | The live leader seat of the team cohort in scope (or `@leader#<lane>` in another channel): resolved from the current team definition on every single-agent verb, direct messages, `--after`/`--when`, and the MCP `message` tool. Follows `restart` and `molt`, always names one live agent, never fans out, and refuses `--create`, missing or multiple cohorts, missing leader seats, and ambiguous leader holders with a concrete fix. `leader` is reserved for roles, profiles, and `--name` (teams may still be named `leader`). |

Receipts, refusals, and warnings that name an agent print its name beside its handle when the two differ, as `@coder (@round-binder)`. JSON, `-q`, every command printed for you to copy, a message's `From:` sender, and handles a record stores (workflow asks, holds, and history) keep the bare address. A table keeps its handle column bare and carries a differing name in a `NAME` column beside it, `-` when the two agree: `list`, `top`, [`pane list`](./pane.md#list-panes), [`pane bandwidth`](./pane.md#bandwidth), [`teams show`](./teams.md#inspect-one-team), [`rimz asks`](./asks.md#list-open-asks), [`subagents list`](./subagents.md#list-children), and the `rimz doctor` agent table. The member handles of `teams list` and its needs-you rows stay bare.

These handles name a type and can match several agents:

| Handle | Names |
| --- | --- |
| `@claude` | Every agent of that kind in the channel. |
| `@planner` | Every agent launched under that [profile](../../guide/configuration.md#agent-profiles-commands-and-teams). |
| `@all` | Every agent in the channel at resolution time. |

A channel scopes the lookup. Without an explicit target channel, commands use non-empty `RIMZ_CHANNEL`, then the calling agent's card channel, then the current worktree. This also scopes an agent running from the main checkout: bare handles and default listings stay in its channel; use `#lane` to address another channel or `--all` to list the room. Human shells at the project root have no current channel.

| Form | Matches |
| --- | --- |
| `#root` | The root lane: an agent whose recorded lane is the project root's own, including an empty-dir agent working elsewhere; an agent recorded with no lane is in no lane. `root` is its only name, in addresses, listing filters, `--json`, and records; the project directory's name and the root path are not addresses for it. The name is reserved: `--channel root` at the project root launches into the root lane itself, elsewhere it is refused, and a new worktree named `root` is refused. |
| `#design` | A lane agents were launched into with `--channel design`. |
| `#auth-refresh` | A worktree lane, by branch, generated worktree name, or directory basename. The flag spelling is `--worktree auth-refresh`. |
| `#forge` | The team `forge` launched in place at the project root, whose lane takes the team's name. |
| `tmux:%12`, `zellij:terminal_3` | One pane by id, ignoring channels. The [`pane` commands](./pane.md) also accept the literal `sidebar`. |

How many matches a command accepts:

| Commands | Rule |
| --- | --- |
| `show`, `logs`, `history`, `focus`, `fork`, `compact`, `tune`, `hibernate` | Exactly one agent. An address that matches several fails and lists the candidates. |
| `stop`, `restart` | One agent; `--all` acts on every match. |
| `wait` | One or more references, each resolved independently. |
| `refresh` | One agent with a reference; every live root agent in the channel without one; the whole workspace with `--all`. |
| `message` | One agent unless you opt into fan-out with `--all` or address `@all`. |

These rules cover references. `--filter` and `-` select agents by a query or by addresses on stdin instead, with their own consent rule: [act on a selection](#act-on-a-selection).

An ambiguity lists up to eight runnable commands, with status, activity age, and description. A row whose address names a lane also carries that lane in any `--channel`/`--worktree`/`-w` flag of the original command, so the row never contradicts itself. Agents waiting on a person come first, then running agents, then the rest, newest activity first within each group. The header gives the full match count and distinguishes live from recorded agents; a pointer to `rimz agents list --all` appears when more matches remain. `stop`, `restart`, and `message` also offer `--all`. `show`, `fork`, `history`, and `explain` consult ended agents only after a live miss; a live ambiguity is not widened to historical sessions.

A fan-out message is prefixed with the addressed handle (`@all,`, `@claude,`) so receivers read it as a group message. A human-sent `@all` reaches every match. An agent-sent `@all` skips the sender and fails when no other agent remains; an explicit `--all @claude` from an agent keeps every match. The [message reference](./message.md) owns delivery.

`message` requires the `@` sigil, which also keeps a target from being read as a launch spec. `show`, `logs`, `history`, `fork`, `wait`, `stop`, `restart`, and `refresh` also accept a bare selector (`swift-otter`), and `wait` and `stop` (like `rimz transcript`) also accept a supervised run id. `rimz agents @coder` is refused with exit 2 and a hint to use `rimz agents show @coder`.

## Launch agents

### Launch a layout

`rimz agents <SPEC> [PROMPT]` opens the panes a spec describes and starts each agent's stock CLI in one of them. `rimz agents launch <SPEC>` is the same command with an explicit verb.

```sh
rimz agents peer                                    # built-in team: claude,codex side by side
rimz agents claude,codex+term                       # Claude | Codex, tiled over a shell
rimz agents claude/codex/term                       # one stack; focus opens a member
rimz agents claude:planner,codex:coder -w feat-x    # ad-hoc role handles in a worktree
rimz agents claude,codex --channel=design "Draft the API shape."   # prompt goes to Claude
rimz agents 'vim,codex+term' "Review the CLI docs."  # a raw command cell beside an agent
rimz agents codex -w pr-42 "Review this pull request."   # the tree rimz worktree new --from-pr 42 named
rimz agents forge.planner -w feat-x                  # re-add one role of team forge in worktree feat-x
rimz agents claude --worktree "Take one approach."   # each run gets its own fresh worktree
```

A spec takes one of these forms:

| Spec | Launches |
| --- | --- |
| A team name | The [team](../../guide/configuration.md#agent-profiles-commands-and-teams)'s layout. [`rimz teams`](./teams.md#launch-a-team) is the doorway for configured cohorts. The built-in `peer` team is the roleless `claude,codex`. |
| `<team>.<role>` | One declared role of a running or stopped team, with the same role handle and team lane. Inside that team's lane the bare role is enough: `rimz agents planner` in `#forge` means `rimz agents forge.planner`. A bare role that also names a profile or command resolving to a different agent is ambiguous and refused. Under [`--subagent-profile`](#launch-a-subagent-profile) the word is never read as a role: it names the subagent profile in any lane. |
| An inline layout | Cells joined by `,` (columns), `+` (tiled rows), or `/` (a stacked row group with one expanded member). |
| `opencode-mini` | OpenCode's mini interface, sharing kind `opencode` and its harness base. Restart and resume keep mini; on resume, `--harness opencode` switches to the full interface (on a fresh launch, pair it with `--model` or `--tier`). |

Each inline cell is `term` (a plain shell), a harness or registered runtime variant (`opencode-mini`), a [permission-mode cell](#permission-mode-cells) such as `claude-plan`, a [fast cell](#fast-cells) such as `claude-fast`, a configured profile, a configured command, or any executable on your `PATH`. Mini has no `-yolo` or `-fast` shorthand; use `rimz agents opencode-mini --yolo` or `--fast`. Add `:<role>` to an agent cell for an ad-hoc role handle. Quote a spec that contains `+`, a space, or anything else your shell expands. The full grammar and how cells compile to panes are in [fleet.md → The layout IR](../../internals/harness/fleet.md#the-layout-ir).

An unresolved bare word (`rimz agents <word>`) exits 2. The refusal suggests up to three names at the closest distance within two edits (an adjacent transposition counts as one), with verbs before launch names. Without a close match it lists teams, standalone profiles and commands, and harnesses, followed by discovery commands and the resolved definition paths. Empty groups are omitted. Explicit `rimz agents launch <word>` prints the same refusal with exit 1 and excludes verbs from suggestions. A misspelled role in `<team>.<role>` suggests a nearby declared role. An unresolved inline-layout cell exits 1 with ``unknown layout cell `<cell>` ``, followed by up to three nearby cell names within two edits, or grouped profiles, commands, and harnesses when none is close; teams are not cell suggestions.

```console
$ rimz agents per
error: no team, profile, or command named `per`
  did you mean:
    rimz agents perf     profile · claude · opus (senior) · xhigh
    rimz agents peer     team · claude,codex
```

The optional `PROMPT` goes to exactly one leader: a team's declared `leader`, or the first agent cell of an inline layout. When the first cell repeats (`claude,claude`), give it a role so the target is unambiguous. To send every agent the same text, launch without a prompt and use `rimz message @all`. A second positional that is itself a cell (`rimz agents claude codex`) is refused with a `rimz agents a,b` hint, and a scope such as `rimz agents '#auth'` in the SPEC slot is refused with exit 2 and the `rimz agents list '#auth'` command, prompt or not. A word that resolves to a launch spec without `-w NAME` launches, whoever is live: `rimz agents coder` starts another `coder` however many are running, and `rimz agents planner` in `#forge` with `@planner` running starts a second planner. Once a role's seat is closed, the bare role re-adds it; with `-w NAME`, `<team>.<role>` (or the bare role inside that worktree) [reconciles with the live cohort](#relaunch-into-a-named-worktree), starting one fresh seat when no present member holds that role. To reach an agent that exists, name it with `@`: an address such as `rimz agents @planner` in the SPEC slot is refused with exit 2 and the commands that reach that agent.

Kiro launch prompts cannot begin with `-`: its CLI reads that text as an option and drops it. RimZ refuses before launching, including team and loop launches. Start the prompt with a word, or launch without it and send the text with `rimz message` once the agent is up.

```console
$ rimz agents @planner
error: `@planner` is an agent address, not a launch spec; try `rimz agents show @planner`, `rimz message @planner "…"`, or `rimz agents list`
```

A launch that opens a new pane or tab prints a receipt: the checkout path, then each member's handle, provider, and resolved model (`-` when unset). A named account reads `claude@work` in the provider column; the provider's `default` account reads `claude`. The handle is the one [`list`](#list) shows for that agent, with the pet name beside it whenever the two differ: a `coder` profile launch reads `launched @coder (@round-binder) in #auth (…)`, and a second `coder` in the same lane is named by its pet name. When you gave a prompt, a shortened echo names its recipient, and non-team launches add copy-ready `Reach` and `Wait` commands for the leader, all under the same handle. A launch that creates a launch-prompt run (below) prints the peer receipt in their place. The receipt records what was launched; the agents start asynchronously. A named team prints the [team receipt](./teams.md#launch-a-team) instead, and a launch that takes over the current pane prints none.

In `#auth`, with the room using `claude@rimio`:

```console
$ rimz agents claude --name coder --model fable --new-tab
launched @coder in #auth (/repo)

  @coder   claude@rimio  Fable

Reach: rimz message @coder#auth '<text>'
Wait:  rimz agents wait @coder#auth
```

When tier routing moves a member past an earlier entry, its receipt model adds the tier and every pass, for example `Astra (senior; opus: not buildable; fable: logged out)`. A fresh launch also prints one stderr warning per moved member, naming its profile or role, tier, chosen model, and every pass, including the full build error. An unmoved launch prints neither addition. Replaying a session prints no new routing warning.

A freshly launched agent whose CLI exits with an error before its session opens is relaunched in the same pane. RimZ prints `rimz: codex exited with code 1 before its session opened; relaunching in 3s (1 of 3, Ctrl-C cancels)`, waits, and starts the same command again, up to three times by default ([startup relaunches](../../guide/configuration.md#startup-relaunches)). When the last relaunch dies the same way, RimZ says it is not relaunching again and reports the failure as it would have the first. Configuration refusals (exit 78), including OpenCode model checks, are not startup crashes and are never automatically relaunched; fix the reason above first. Resumed sessions, [`fork`](#fork), and [provider session pickers](#resume-a-provider-session) are never automatically relaunched.

An agent-launched interactive peer with a nonempty prompt also gets a per-turn run before its pane opens, stamped `report_to: nobody` by default so no `AGENT_REPORT` returns and nothing holds the launcher open or shown as waiting. Only the prompt recipient gets that run in a layout. A team launch instead follows the team run rule ([team reports](./teams.md#team-reports)). Its receipt names the launcher-visible response file and the peer's handle (`@<name>#<channel>`, or `@<name>` outside a channel) in a `rimz agents wait` command and a `rimz message` follow-up, and tells the launcher that no `AGENT_REPORT` will reach it (or names `AGENT_REPORT` when `--report` was passed). Later launcher messages open new turns under the peer's recorded report policy (`rimz message --reply-wanted` asks a no-report peer to message back on its own); user-typed turns never report. User launches, promptless launches, and `--continue` create no launch-prompt run. An adapter without native root turn-start and turn-end hooks creates none, and when `--report` was requested its receipt says it will not report back. The peer stays interactive after its turn settles.

`--report` (`--report=true`) asks for an `AGENT_REPORT` when the launcher's fleet settles and again after each turn a later message from that launcher opens; the peer's choice is durable across restarts, molts, resumes, and follow-up turns. `--report=false` drops the report on a one-task `--stay false` run (on a staying launch it matches the default). Without a report, the run and its response file are still written and `rimz agents wait` blocks and prints the answer, while no `AGENT_REPORT` returns and the launcher is neither held open nor shown as waiting. On a team launch `--report` asks for `TEAM_REPORT` instead ([team reports](./teams.md#team-reports)). Passing `--report` from a plain shell (with no launching agent or booked fire) still launches and prints a note on stderr that no report is sent. `--report` in either form is refused without a prompt, with `--continue`, and on `-p`, where the run prints its answer inline.

Launches refuse before they create any pane or record when:

- the final prompt exceeds 120 KiB (122880 bytes), counting `--stdin` content and any reminder text appended to it, because the provider receives the prompt as one argument (move detail into a file the agent reads);
- an agent-launched command would exceed `[agents] max-chain-length` successive agent-to-agent launches (default `3`); [`molt`](#molt) keeps the generation and does not consume this limit;
- a Markdown definition has invalid syntax, an unknown key, or a resolution error (the error names the source; run `rimz agents validate`);
- the machine [start throttle](../../guide/configuration.md#agent-start-limits) refuses the fresh automated launch before creating a worktree, pane, run record, or agent launch record: an automated launch (from an agent caller, a loop fire, or a workflow shell step command) waits up to `[throttle] wait-timeout` and fails on an oversized cap, an unreadable pressure, memory, or free-disk source, or a wait timeout (human-typed fresh launches bypass the start throttle).

When an agent runs `rimz agents`, each new agent is an independent top-level peer with its own sidebar row. A parented child with one prompt comes only from the agent-only [`rimz subagents`](./subagents.md) command, and a subagent cannot launch agents or subagents.

`rimz agents` shapes individual agents: model, effort, prompts, permission posture, name, placement, and supervised runs. [`rimz teams`](./teams.md) owns where a configured cohort runs, whether it resumes, and what each member may spend.

A positional `PROMPT` cannot start with `-`: any unescaped leading `-` token is parsed as a flag and exits `2` when unknown, so a mistyped flag never launches as a prompt. Pass a prompt starting with `-` with `--prompt <TEXT>` (or `--prompt=<TEXT>`), or through `-p --stdin` on a print run; `--` is reserved for provider passthrough arguments. The retired `--from-pr` / `--from-pr=…` flag exits `2` with ``check the pull request out with `rimz worktree new --from-pr <PR>`, then launch into its tree with `-w NAME` ``, `--fresh` / `--fresh=…` exits `2` with `use --existing to launch new sessions into an existing worktree that holds work`, `--detach` / `--detach=…` exits `2` with ``launches send no report by default: drop --detach, or pass `--report=false` on `--stay false` ``, and `--agent` / `--agent=…` exits `2` with `` `--agent` was replaced by `--harness` with `--model` (a fresh harness needs a model) ``.

### Permission-mode cells

A `<kind>-<mode>` cell requests one permission posture. RimZ maps it to a mode the provider supports, records that mapped request, and renders the adapter's flags or env pair (warning on stderr when a requested mode settles to a different one or when `auto-approve` runs as Yolo on a Yolo-group kind); a supported mode expressed through no flag still launches and adds no arguments.

| Cell | Available for | Launch posture |
| --- | --- | --- |
| `<kind>-ask` | every kind | Ask where supported (`DSH_PERMISSION_MODE=workspace-write` on DeepSeek); Auto for OpenCode, Yolo for Pi |
| `<kind>-plan` | every kind | native plan mode where the CLI has a flag for it (Claude, Antigravity, Copilot, Droid, Kimi, Qwen, Qoder, Grok, Muse); `DSH_PERMISSION_MODE=read-only` on DeepSeek; conservative tool approval for OMP; Auto for OpenCode, Yolo for Pi; no permission flags otherwise |
| `<kind>-auto` | built-in kinds except `amp`, `kiro`, `hermes`, and `minimax` | the adapter's automatic-approval flags; `DSH_PERMISSION_MODE=workspace-write` (Ask, with a warning on stderr) for DeepSeek; no flags for OpenCode (Auto) or Pi (Yolo) |
| `<kind>-auto-approve` | built-in kinds except `amp` and `minimax` | Auto's flags with delayed once-allow on eligible adapters (Claude Code and Antigravity); Yolo's flags or env (recorded `auto-approve`, with a stderr warning that it runs as yolo) on Yolo-group kinds (`pi`, `omp`, `opencode`, `deepseek`, `copilot`, `qwen`, `qoder`, `kimi`, `hermes`, `muse`, `kiro`, and plugins with `yolo` args); remapped to Auto's resolution with a manual warning elsewhere; accepted in granted repository Markdown team layouts and granted project loop tasks in `.rimz/config.toml` |
| `<kind>-yolo` | built-in kinds except `droid`, `amp`, and `minimax` | the adapter's bypass flags; `DSH_PERMISSION_MODE=danger-full-access` for DeepSeek; no flags for Pi (Yolo) |

On the command line, `--ask` requests Ask, `--auto-approve` requests Auto-approve, and `--yolo` requests Yolo, with the same provider mapping as cells. Any of those flags replaces a profile's declared mode or a permission-mode cell's posture. Restart, resume, and rebirth replay the recorded mode rather than the profile's, then settle it through the same mapping. With no mode selected, Claude, Codex and OpenCode default to Auto, and Pi maps the Auto default to Yolo. Other kinds keep their existing behavior; supervised `-p` defaults an unset request to Auto. Replacement recognizes the adapter's rendered flag vectors, not alternate spellings in `--` passthrough arguments such as `--permission-mode=plan`. Raw permission markers remaining in the final argv suppress an implicit default and make the recorded mode unknown; an explicit request still renders its flags. Each agent's exact flags, mapping, and requested-versus-granted distinction are in [agent support](../agent-support.md#permission-modes).

### Fast cells

A `<base>-fast` cell launches its base in the provider's fast mode, as `--fast` would. The base is a configured profile, a harness, or a permission-mode cell, so `reviewer-fast`, `claude-fast`, and `codex-yolo-fast` all parse; the profile name stays the base and the launch record keeps fast on.

| Cell | Launch |
| --- | --- |
| `<profile>-fast` | the profile, with fast on |
| `<kind>-fast` | the kind, with fast on |
| `<kind>-<mode>-fast` | the permission-mode cell, with fast on |

A command, profile, `term`, or kind whose exact name ends in `-fast` wins over this reading. A base on a kind with no fast switch, such as `kimi-fast`, warns with the alternative and launches without fast rather than looking for a `kimi-fast` executable on `PATH`; the supported kinds are in [agent support](../agent-support.md#fast-mode). `--no-fast` on the same launch turns the suffix off. An inline role works as on any agent cell: `reviewer-fast:critic`. A team role's `profile`, `--harness`, and a subagent allow-list entry take an exact name (`--harness` takes only a registered harness, never a profile), so they refuse the `-fast` suffix as they refuse a permission-mode cell; set fast there with the role's `fast: on` or the `--fast` flag. The suffix forces fast on over a profile's or harness base's `fast: off`.

### Launch a subagent profile

`--subagent-profile` launches one profile from `subagents/` (`subagents/<name>.md` in home, an installed pack, or a repository's `.rimz/subagents/<name>.md` once its `subagent:<name>` trust item is granted) as an ordinary top-level agent, so a subagent definition can be tried from your own shell without a parent to delegate to it. Without the flag, a name defined only there is refused with ``` profile `<name>` is defined in `subagents/`, but `rimz agents` resolves `agents/`; launch it with `rimz agents <name> --subagent-profile`, or move or copy the definition to `agents/` ```.

```sh
rimz agents websearcher --subagent-profile -p "What changed in the Zellij 0.44 plugin API?"
rimz agents websearcher --subagent-profile --new-tab
```

| Flag | Effect |
| --- | --- |
| `--subagent-profile` | Resolve SPEC from `subagents/`: provider, model, effort, tools, and prompt come from that definition. A name defined in both `agents/` and `subagents/` takes the `subagents/` definition. Accepted on an interactive launch, `--bg`, `-p`, `rimz agents launch`, [`explain`](#explain-a-launch), and a `rimz loop add --agent` tail. Conflicts with `--continue` and `--resume`. |

The launched agent is not a child. It has no parent, gets no child reminder, and takes no parent permission-mode clamp, deadline, answer file, or report. A definition's `timeout` is ignored, so a `-p` run has no deadline unless `--timeout` sets one; its `empty-dir` applies as on any top-level launch. A profile with `model: inherit` has no parent here either (even when invoked from an agent pane): if it pins `harness:`, it runs on that kind's base model; if it omits `harness:`, it refuses with the fix to pass `--model` (an unowned `--model` on a kindless profile also requires `--harness`). The agent records the `subagents/` namespace as its profile table, so [`restart`](#restart), [`fork`](#fork), [`molt`](#molt), resume, rebirth, and `explain @handle` keep resolving its profile from `subagents/`. Launched from an agent's pane it is a peer: it counts a generation against `max-chain-length` and is not checked against the caller's `subagents` allowlist, which governs only [`rimz subagents`](./subagents.md).

SPEC must be exactly one profile name from `subagents/`. Before any pane or record exists, the launch refuses no SPEC, a name defined only in `agents/`, a team, a `<team>.<role>`, a bare harness, an `[agents.commands]` entry, a built-in cell or a variant spelled in the name (`term`, `codex-fast`, `<profile>-fast`; pass `--fast` to the profile instead), and anything that is not a single profile name, such as an inline layout. Each refusal reads `--subagent-profile takes one profile name defined in subagents/, and ` followed by the spec and what it is instead (````forge` is a team``).

Into an existing named worktree with no agent running, the launch takes the [single-agent entry check](#relaunch-into-a-named-worktree), even when the worktree holds a closed agent of the same profile: a tree holding no work is entered, and one holding work refuses with the facts and an `--existing` command carrying `--subagent-profile`, never a resume.

### Shared launch params

These flags select a resume path or override the launch's agent cells. Each adapter renders supported overrides into its native flags; `--resume` has the [separate conflicts below](#resume-a-provider-session).

| Flag | Effect |
| --- | --- |
| `--prompt <TEXT>` | Prompt delivered to the layout's leader agent; accepts text starting with `-` (in either `--prompt <TEXT>` or `--prompt=<TEXT>` form). Conflicts with positional `PROMPT` and `--resume`. |
| `--continue` | Reopen the newest matching RimZ cohort. |
| `--resume[=<ID>]` | Resume one exact provider session, or open its native picker without an id. Only a kind or solo profile; [picker support](../agent-support.md#provider-session-resume) varies by provider. |
| `--account <NAME>` | Use one account for this launch, including `-p` and single-provider `--continue`. A bare name under the resolved provider (`default` uses its own home), not `KIND@NAME`. Disables availability fallback on fresh launches; layouts spanning multiple providers refuse. Conflicts with `--resume`. The launched or reopened session keeps that account across later restarts, resumes, forks, and rebirth, while the room's selection stays untouched. [`resume @<ref>`](#resume-one-closed-session) and [`restart`](#restart) take their own `--account` to move one session. |
| `--model <MODEL>` | Model for every agent cell, replacing the profile's. Tier names and `inherit` are refused. Droid refuses it; the per-agent flags are in [agent support](../agent-support.md#model-and-effort). |
| `--tier <TIER>` | Select `intern`, `junior`, `senior`, or `principal` for the launched profile. Conflicts with `--model`. |
| `--effort <LEVEL>` | Reasoning effort, passed to the provider's effort flag or OpenCode's checked session variant. Hermes and Antigravity check their level lists; OpenCode checks the chosen model's live variants and needs a model. Unsupported effort warns and launches without it; the per-agent mappings are in [agent support](../agent-support.md#model-and-effort). |
| `--fast`, `--no-fast` | Launch in the provider's fast mode, or force it off even where the profile or harness base sets `fast`. Claude, Codex, Amp, and Pi take `--fast` (Pi only on supported OpenAI models); every other kind warns with the alternative and launches without it, and `--no-fast` never refuses. `--no-fast` renders the provider's off switch where it has one (Claude, Codex), so a fast mode saved inside the provider stays off; Droid warns that it cannot force off. The launch record keeps the effective choice for restart, resume, and rebirth; the per-agent switches are in [agent support](../agent-support.md#fast-mode). |
| `--budget <AMOUNT[/day]>` | Dollar cap per agent: a bare amount caps the session, `/day` resets at the local day boundary. Inspect or change it later with [`rimz agents tune … budget`](./budget.md#cap-one-agent). |
| `--system-prompt-file <PATH>` | Replace each agent's base system prompt with the file. |
| `--append-system-prompt-file <PATH>` | Repeatable. Replaces the profile's craft fragments with these files, in command-line order; the team layer stays intact. |
| `--ask`, `--auto-approve`, `--yolo` | Replace the permission posture, including a profile's declared mode, and record it for restart and resume; see [Permission-mode cells](#permission-mode-cells). The three conflict. |
| `--harness <HARNESS>` | Pin every agent cell to a registered harness (name, alias, or launch variant such as `opencode-mini`, never a profile); fresh launches require `--model` or `--tier` and refuse no-model harnesses (`droid`, `deepseek`), while resume accepts `--harness` alone on the session's kind (below). |
| `--isolation host\|scoped\|sandbox` | Isolation for this launch instead of its profile default or the machine's `agents.isolation` (below). |
| `-n`, `--name <NAME>` | Handle for a single-agent launch: `rimz agents claude --name writer` appears as `@writer`. Without it, after any role or unique profile, the agent renders as `@<kind>` when unambiguous, else its pet name. Prose that names the agent by a handle other than its name adds the name in parentheses, as `@claude (@swift-otter)`. |
| `--description <TEXT>` | Seeds the card's second line until the agent names its own session. It never reaches the agent's argv or environment. |
| `-- <ARGS>...` | Raw arguments appended to every agent cell's command. |

The profile fields these flags override are described in the [configuration guide](../../guide/configuration.md#profiles).

`--model` takes a concrete model and runs it exactly, without usage fallback or a tier stamp; a tier name is refused with the fix `--tier <tier>`. A profile builds under that model's family on demand (including kinds outside the tier table) and refuses with the profile or role, model, family, and build error when that family cannot build it. A conflicting `--harness` refuses too. Pi and OpenCode run other providers' models: their definitions keep their engine under `--model`, without switching to the model's native family. `--harness pi` or `--harness opencode` paired with `--model` or `--tier` also runs the requested model on that engine; to switch a Pi or OpenCode profile onto another engine on a fresh launch, pass `--harness` together with `--model` or `--tier`. Unknown model families keep the profile's existing family. Only `--tier` uses the [ordered tier lists](../../guide/configuration.md#model-tiers), including on a concrete definition or a bare provider name, Pi's included: without `--harness`, it prefers the definition's preference before the remaining entries, then higher tiers, never lower, and Pi and OpenCode keep their engine and try models in list order, including names without a native family. With `--harness`, a tier walk stays pinned to that harness, in the same preference order and with the same higher-tier fallback, and tries only entries that harness owns or keeps: Pi and OpenCode keep names without a native family, and every other harness skips them. Team overrides apply to every agent cell the team starts, each role and each layout-only cell alike: `--model` and `--tier` rank above a role's `model`, and a role's `model` otherwise moves its seat to that model's provider (except Pi and OpenCode profiles, which keep their engine). `--tier` on a layout with no agent cell refuses. The definition's absolute effort is retained unless `--effort` overrides it; otherwise the chosen model's default applies.

`--harness` pins a registered harness (name, alias, or launch variant such as `opencode-mini`) for the launch, building the launched profile's own chain on that harness's base without changing the cell's profile or role identity. Passing a profile name or unknown word refuses at parse time with exit `2` listing the registered runtimes. Harnesses that take no per-launch model (such as `droid`, `deepseek`, or plugins without a model flag) cannot be pinned on a fresh launch, even with `--model` or `--tier`, and refuse before any pane opens advising to launch the harness by name instead (by-name launches and profiles whose own `harness:` sets one still work). On a fresh launch (including `rimz agents explain` and fresh `rimz loop add --agent` tails), `--harness` requires `--model` or `--tier` because `--harness` alone does not change the model: passing `--harness` without `--model` or `--tier` refuses before any pane opens, naming the profile's current model and whether `--model` or `--tier` alone moves it (or giving a plain refusal when the target is not a resolvable agent profile or its definition failed to load). Passing `--harness` with a `--model` that the pinned harness cannot run refuses too, naming both and advising a compatible `--model` or `--tier` or dropping `--harness`. Values resolve nearest first: a team role's own lines (effort, fast, permission mode, budget, and prompts), then the launched profile's own file chain, then the final provider's harness base. No other provider's base contributes. Appended prompts compose as the final provider's house prompt, then the launched profile's crafts, then the team layer. Under `--harness` with `--tier`, the tier walk stays pinned to that harness over entries it owns or keeps; under `--harness` with `--model`, the pinned harness runs that model when it supports it (same kind, Pi or OpenCode, Antigravity `claude-` IDs, or an unowned model name). Permission mode is mapped and defaulted for the final kind at launch; unwritten effort takes the final kind's base `effort`, then its default for the chosen model. A harness base's `auto-compact` and the injected machine default follow the final kind (a base value unsupported by the final kind warns, while the machine default drops silently). The Markdown `tools` list (lowered `capabilities` included) resolves in the same chain order and renders once for the final provider; a supplied list on an unsupported provider warns and is not applied, while OMP silently ignores it. Command-line flags still win. Unsupported effort, auto-compact, fast, and code mode warn and launch without the setting; model, tools, skill, failed harness base, and system-prompt errors refuse before any pane opens. `--harness` leaves the profile file unchanged; the launch records the harness pin in `LaunchRecord.harness` and restart replays it. Resume (`--continue`, `resume @<ref>`, and `--resume`) is exempt from the model pairing requirement and accepts `--harness` alone when it names the session's provider kind (or a launch variant of it). Restart refuses when the current profile resolves to a different provider and cannot be built on the session's own ([restart](#restart)); it also refuses while another restart or molt of the same agent is still starting, and when the session it resolved no longer holds the agent ([restart](#restart)).

On OpenCode, retained effort is checked against the chosen model's live variants. Launching OpenCode with effort and no model (such as `rimz agents opencode --effort high` or an OpenCode profile with `effort:` and no `model:`) warns and launches without effort unless `--model` or `--tier` supplies one. Model picks and effort-only resume behavior are in [OpenCode model selection](../../internals/agents/adapter_opencode.md#model-selection).

Isolation resolves as recorded `--isolation` flag, then the profile's `isolation` default, then machine `agents.isolation`. Scoped isolation runs the bubblewrap preflight and refuses before any pane opens when it fails, including when selected by a profile. Sandbox isolation adds the provider's own sandbox flag ([flags per provider](../../guide/security.md#provider-sandbox-isolation)) and checks nothing. A provider without a sandbox switch warns and launches without one. It adds no scoped mount view. The override is recorded on each agent, so `restart`, `fork`, resume, room rebirth, and the agent's `rimz subagents` children keep it. Resuming with `--isolation host|scoped|sandbox` through `resume @handle`, `--resume=<ID>`, or `--continue` replaces that recorded override while keeping the conversation. Omitting the flag preserves any recorded override; an agent with none re-reads its profile default on every relaunch. The profile default itself is never recorded as a flag.

### Channel, worktree, and placement

A human launch runs in the current directory's checkout by default. From an agent's pane, a launch without `--cwd` starts in that agent's own checkout, even when its shell has moved elsewhere; a worktree selection overrides that default. These flags choose its directory and channel:

A solo [`empty-dir: true` profile](../definitions.md#agent-and-subagent-keys) instead uses its own directory under `~/.rimz/empty/<workspace-dir>/<handle>/`, while keeping the checkout's lane. On a fresh launch, the profile consents to granting an undecided account's folder trust when its grantable key is exactly the resolved empty root; RimZ prints the account, folder, and changed provider file and records an assist in `rimz stats`. Saved-untrusted, non-grantable, wider-key, and exact-key (per-folder) accounts keep the checkout with an `empty-dir ignored:` notice pointing to `rimz doctor`; a failed write falls back with its file and error. A dirty empty root refuses. `--cwd` and `--worktree` silently override the setting. Multi-cell layouts ignore it with a notice. Restart, resume, rebirth, and fork never grant automatically; they reuse the recorded directory and recreate it when missing. Its contents survive agent exit while a retained session records it. Otherwise, [`gc`](./maintenance.md#sweep-stale-state) removes it once its directory mtime is older than seven days, including in a machine sweep after the room store is gone. The [child launch reference](./subagents.md#launch-one-child) describes the parent-directory cleanliness check.

| Flag | Effect |
| --- | --- |
| `--cwd <DIR>` | Launch in an existing directory without changing rooms or taking worktree ownership. Relative paths resolve against the caller's current directory, in its scoped view under scoped isolation. Missing directories are refused, never created. An agent-started launch into an untrusted directory refuses with the grant command to ask the user to run; dropping `--cwd` uses the agent's own checkout. The launch takes the lane of the checkout containing the directory (the project root, a RimZ worktree, or else the directory's own Git checkout) unless `--channel` names one; a calling agent's or pane's named lane carries over only when the directory is in that lane's checkout. Conflicts with `--worktree`, `--continue`, and `--existing`. |
| `-w`, `--worktree [NAME]` | Create the RimZ-owned worktree `NAME`, or check before entering an existing one, on channel `#NAME` in a tab named `#NAME`. Creating a named worktree whose channel live agents hold is refused with ``channel `NAME` is held by live agents``. Existing trees follow the [entry and cohort tables](#relaunch-into-a-named-worktree). Bare `-w` creates a fresh worktree with a generated name. |
| `--from-trunk` | Cut a worktree this launch creates as team launches do: from the remote default branch, fetched at launch, unless `agents.worktree.base` selects `head` or a literal ref, which wins. An existing tree is entered unchanged. Needs `-w`; conflicts with `--continue`, `--channel`, and `--cwd`. Accepted with `-p`. |
| `--channel <NAME>` | Launch into the lane `#NAME` in the selected directory, in a tab named `#NAME`. The lane exists while agents run in it. `NAME` is bare ASCII letters, digits, `_`, or `-` (`--channel '#design'` is refused with `invalid channel name`), and a name a RimZ-owned worktree holds is refused with ``channel `NAME` is backed by a worktree`` except in that worktree, where it means the worktree's own lane. `root` means the root lane at the project root and is refused elsewhere with ``channel `NAME` is the project checkout's own lane``; the project directory's name is an ordinary lane name. A name live agents hold at another checkout is refused with ``channel `NAME` is held by live agents at `<checkout>` ``, until they end. Restart, molt, fork, and every resume keep the agent's lane without these checks. |

Fresh worktree launches print the same [stale-base warning](./worktree.md#create-a-worktree) as `worktree new`, with the remedy to fast-forward the base first or set `agents.worktree.base` to `fresh`. Team specs, including a single `team.role`, and launches with `--from-trunk` instead [fetch the remote default branch](./teams.md#launch-a-team) when the base is unset or `fresh`, with the same warning when the fetch fails.

Spell the worktree name without the channel's `#`. `-w feat-a` gives channel `#feat-a`; `-w '#feat-a'` fails with `invalid worktree name`; and an unquoted `-w #feat-a` in a shell with comments enabled reaches RimZ as a bare `-w` and generates a name. A branch-style name is accepted: `-w feat/great` creates branch `feat/great` with worktree, channel, and tab `feat-great`.

To work on a pull request, check it out with [`rimz worktree new --from-pr`](./worktree.md#check-out-a-pull-request) and launch into that tree with `-w NAME`. Worktrees RimZ creates carry a marker and are cleaned up with [`rimz worktree remove`](./worktree.md) or `rimz gc`; the [worktrees guide](../../guide/worktrees.md) covers the workflow.

RimZ creates the worktree from the current directory's main Git repository, including when you run from one of its linked worktrees, and falls back to the room root outside any Git repository. Two cases ask first. Declining either prompt prints `Launch aborted; nothing changed.` and exits `4` on `agents <spec>`, `agents launch`, `teams <team>`, `teams launch`, `message --create`, `subagents`, `-p`, and `--stay false`. Non-interactive launches refuse with exit `3` on `agents <spec>`, `agents launch`, `teams <team>`, `teams launch`, `message --create`, and `workflow run` (`2` on `-p` and `--stay false`):

- When that repository differs from the room root, RimZ shows both paths and asks. A non-interactive launch refuses; pass `--root <git-root>` or run from the room's checkout. The room's `worktree list`, `worktree remove`, and `gc` do not reach worktrees of the other repository, so remove those from their own repository or with `git worktree remove`.
- When `-w NAME` names an existing linked worktree RimZ did not create, in the configured worktree directory and of the same repository, RimZ asks before entering it (default no). It never adopts or seeds that worktree, and `remove` and `gc` leave it alone. A non-interactive launch refuses.

`RIMZ_LAUNCH_ANSWERS` is a private palette-only channel over an inherited Unix stream socket that lets the palette ask these confirmations inline. Agent callers never read it (and scoped host relays strip it), and invalid or non-socket descriptors fall back to normal terminal or non-interactive handling.

Placement decides whether the launch takes over your pane, splits it, or opens a tab. Under the default `auto` policy, a worktree launch, a named-channel launch, or a multi-cell spec opens its own tab, and any other single-cell launch (including a single team role) takes over the current pane and returns to the shell when the agent exits. The [`[agents] placement`](../../guide/configuration.md#placement) setting changes the default; these flags override it for one launch:

| Flag | Placement |
| --- | --- |
| `--new-pane` | Split the current tab. Single agent cell only. |
| `--new-tab` | Open a new tab (tmux window) right after the caller's tab, or at the end when run from outside the room. Team launches and resumes append, except a fill, which opens right after the leader's tab (or the first live seat's tab if the leader is closed). |
| `--bg` | Keep focus where it is: an in-place launch becomes a split, an already-live cohort or lane does not get a focus jump, and filling a partly live team leaves focus untouched. Agent callers always get this focus behavior, including fork, resume, and restart, without passing the flag. `-p --bg` is refused: `--stay false` starts the supervised run that returns at once; see [Supervised runs](#supervised-runs--p). |
| `--report[=true\|false]` | Not placement: ask for a report when the launch settles (`--report` / `--report=true`), or drop a one-task run's report (`--report=false`), as described under [Launch a layout](#launch-a-layout). |

The split-versus-tab mechanics are in [fleet.md → Placement](../../internals/harness/fleet.md#placement).

User-shell launches take focus unless `--bg` is passed. Agent callers cannot override focus preservation; explicit jump commands such as `agents focus` remain available. On Zellij 0.44.x, opening a background pane or tab can briefly move focus before returning it to the prior pane; tmux and Zellij 0.45+ open without that transient switch.

### Relaunch into a named worktree

A checkout holding another team (a live member, or team history with a board stage other than `Done`) [refuses a fresh launch](../../internals/harness/fleet.md#one-team-per-checkout); `rimz teams flip TEAM#LANE Done "abandoned"` releases a stopped run. A channel held at a different checkout [also refuses a fresh team launch](../../internals/harness/fleet.md#one-team-per-channel), even for the same team, whether the channel is explicit or derived from the checkout.

Launching a named team, or an inline spec of two or more cells, into a named worktree that already has a cohort reconciles with that cohort before creating anything:

| Existing cohort | Result |
| --- | --- |
| live | For a single-role team launch (`<team>.<role>`, or a bare role inside that team's worktree) when no present or starting member holds that role (outside a workflow step or loop-driven launch), prints `<team>#<lane> is already running without its <role> seat; starting a fresh one` on stderr and starts one fresh seat in that worktree and the present members' lane, carrying any prompt, `--stay`, `--schema`, or `--timeout`, skipping the unoccupied-tree entry check, and keeping the live cohort's board intact even at `Done`. Otherwise (a fully live whole-team launch, an inline layout, a workflow step, a loop-driven launch, or a `<team>.<role>` launch whose role a present or starting member holds): a workflow step refuses with `a cohort is already live in this checkout; nothing launched` before sending anything; otherwise refuses `--stay`, `--schema`, or `--timeout`; a loop task step refuses with `prompt was not delivered` before dispatching or focusing; otherwise, with a prompt, refuses if the targeted seat is still starting, else sends or queues it to the leader (or that role's seat) at a completed-turn boundary and prints a message receipt (refusing with exit 1 and commands to message live members when the targeted seat is not live), and without a prompt focuses the cohort and exits 0. Focus stays put with `--bg` or an agent caller. The focused pane is the one the room's pane listing shows the member in; when no listed pane hosts it, or it leaves that pane while it is woken, the cohort is reported running without a focus. |
| partly live named team (whole-team launch) | Outside a workflow step or loop-driven launch, starts the missing seats fresh in one new tab beside the live ones, keeping the live seats and board intact. A prompt goes to the fresh leader if the leader was missing, or to the live leader as a message after the tab opens (warning and exiting 0 if the message queued but its pane wake failed). `--stay`, `--schema`, and `--timeout` refuse early, a prompt whose seat is still starting refuses, and `--new-pane` stays refused on the full team. Without `--bg` or an agent caller, a promptless fill focuses the new tab, a fresh leader takes focus as usual, and a prompted fill with a live leader opens the tab unfocused and focuses the live leader. Middleware, limits, `--account`, and preflight count only the missing seats. |
| closed, RimZ-owned worktree holding no work | Entered with new sessions, with or without a terminal. |
| closed, RimZ-owned worktree with work in progress | Refuses with exit 1 (with or without a terminal), printing the resume and `--existing` commands followed by the tree's facts. |
| closed, worktree RimZ did not create | Asks to enter the worktree, as above; add `--continue` to resume the cohort. |

The refusal prints the resume command (when the spec can resume a closed cohort) and the `--existing` command in its headline, followed by the tree's age, last recorded agent activity (or none), uncommitted file count, and whether its content has landed on the comparison branch. An unknown landed verdict counts as not landed. Relaunch commands preserve the supplied prompt; whole teams use `team#lane` addresses, while a single team seat reruns as `rimz agents <team>.<role>`.

A single-agent launch, a supervised `-p` run, or a team or multi-cell layout with no matching cohort also checks before entering an existing named RimZ-owned worktree when no agent occupies it. Occupancy follows the checkout path, including its subdirectories, not just the channel name. A tree holds work when it has uncommitted files, or a `HEAD` that neither the comparison branch of its landed state, nor its branch's upstream, nor the pull request head `rimz worktree new --from-pr` checked it out at contains; a landed state Git cannot settle counts as not landed. A tree `rimz worktree new` just made, a pull request's tree at or behind the PR head (same-repository, fork, review-only, or external), and a tree only behind the trunk hold none.

| Existing unoccupied tree | Result |
| --- | --- |
| Holds no work | Entered with new sessions, with or without a terminal. |
| Holds work | Refuses (with or without a terminal) with the `--existing` command followed by the tree's facts. |

Entering prints ``launching <subject> fresh in worktree `NAME` `` and keeps the checkout. The refusal writes no agent row and leaves the checkout intact. It exits `1`, or `2` on `-p`.

The relaunch command is `rimz agents <spec> -w NAME --existing [PROMPT]`, `rimz teams TEAM#NAME --existing [PROMPT]`, or `rimz agents <spec> -p -w NAME --existing [PROMPT]`, with `--subagent-profile` after `<spec>` for a launch that passed it. It shell-quotes the prompt as one argument, prefixing `--prompt` on `agents` or `--` on `teams` when the prompt starts with `-`. Print runs keep `--stdin` or `--input-format stream-json` when used, never stdin content. Other launch flags are not repeated. `message --create --worktree NAME` uses this check too and prints the agents command with the message as its prompt.

Occupied trees are entered without this check. Loop fires, `--continue`, `--resume`, bare `-w`, and missing trees skip it; a team or multi-agent fire that finds its own closed cohort in the tree still meets the closed-cohort rule above. Unmanaged trees and cross-repository launches keep their separate terminal confirmations. Matching live or closed cohorts use their table above, never both checks.

Two flags choose how to handle a tree with work in progress. `--continue` resumes the prior cohort even when the worktree is clean or merged; see [Continue a cohort](#continue-a-cohort). `--existing` starts new sessions in the existing checkout (or creates the named worktree when it does not exist yet):

```sh
rimz agents forge -w restore-living-team --existing   # new sessions, same checkout and files
```

`--existing` removes nothing. The worktree, its branch, and every file survive, so the previous run's team scratch files still reach each member: with its first prompt on Claude and Codex, and in the launch reminder where another adapter takes one. The closed members keep their store rows, the new members get new handles in the same channel, and messages still queued for the old members are archived by the next `rimz gc`. `--existing` needs a named worktree (`-w NAME`), conflicts with `--continue`, `--resume`, and `--cwd`, and is accepted with `-p`. Cohort reconciliation never duplicates a held team seat: a whole-team launch onto a fully live cohort reports the running cohort and follows the [focus rule](#channel-worktree-and-placement), a whole-team launch onto a partly live cohort fills only the missing seats, and a single-role launch onto an unheld role starts one fresh seat beside the live members. The decision logic is in [fleet.md → Cohort relaunch reconciliation](../../internals/harness/fleet.md#cohort-relaunch-reconciliation).

### Stay, schema, and timeout

These options ask a fresh launch for more than opening it. Each is refused with `--resume` and `--continue`. A launch that opens no fresh seat (a fully live whole-team cohort, a `<team>.<role>` launch whose role is held, or a closed cohort it resumes) refuses them with `a launch that opens no fresh seat cannot carry a stay, schema, or timeout`, and a whole-team fill joining a partly live team refuses them with `a launch that joins a live team cannot carry a stay, schema, or timeout`. A single-role launch that starts a fresh seat beside a live cohort opens that fresh seat and accepts them.

| Flag | Effect |
| --- | --- |
| `--stay <true\|false\|DURATION>` | How long one launched agent stays. `true` (the default) stays until stopped. `false` starts the [supervised run](#supervised-runs--p) in the background in place of `-p`: it prints the run's pet name on stdout and returns at once, with a receipt on stderr, and the agent closes at its clean turn end once nothing is owed (such as an open raised ask or a schema answer). A duration such as `10m` (at most `365d`) is a rest: the first turn end books the agent's close once it has been idle that long, as `stop --when-idle` does, and a prompt you type withdraws it. A value no form spells is refused with the forms it takes. A rest or `false` needs one agent seat and refuses a team's name; `false` on a team seat (`team.role`) runs that seat alone, outside any team run, and needs a prompt. Conflicts with `-p`. |
| `--schema <TYPE\|PATH>` | The [type string](./workflow.md#type-strings) the agent's answer must fit, inline or from a file; the agent sees the type verbatim in its launch reminder and hands the answer in with the MCP `submit` tool (`rimz-submit`) or `rimz submit`. A path whose metadata reads as a non-directory file (mapped from a sandbox caller when set) is read with trailing whitespace trimmed before parsing; anything else parses inline and refuses invalid values with `` --schema `<value>` is neither a file nor a valid type: <error> ``. Pass a type starting with `-` (such as a negative number literal) as `--schema=<TYPE>`. Needs a prompt (`PROMPT`, `--prompt`, `--stdin`, or `--input-format stream-json`) and one agent seat, and refuses a team's name; unreadable files, parse errors, and non-empty JSON object strings (read as JSON Schema) exit `2`. |
| `--timeout <DURATION>` | Stop the launch once this long has passed since it opened, at most `365d`. A `-p` run past it exits `124`. Needs an agent seat. |

### Supervised runs (`-p`)

`-p` (`--print`) launches exactly one agent in a real pane, waits until the work ends, prints the result, and exits with the run's status, so a script branches on the outcome. The pane stays watchable and steerable while the script waits. The [scripting guide](../../guide/scripting.md) teaches the workflow.

A clean turn end keeps the run `running` while a one-shot wait, a harness wake in flight, a live or unreported child result, a launched team's report, the continue its own [compaction](#compact) owes it, an open or armed raised ask awaiting the user, a required schema answer, or a prompt a person or an agent sent it (queued and due, or just sent) is owed. `--timeout` stays one deadline from the launch: neither that turn nor any follow-up turn moves it. `agents show` adds the parked age; run JSON and live NDJSON status include `parked_at`. Live NDJSON `status` events keep raw `agent_status`: a Codex Auto or Auto-approve permission reports `waiting` with `permission_review_until` (arrival + 60 s) as its attention deadline while the ask remains open; the field is omitted for other rows and once the rollout proves the asking Code Mode cell finished, closing the ask while raw status stays `waiting`. The next turn resumes the same run. If RimZ confirms nothing remains to wake a parked run, it fails with exit `1` and the reason `parked on a wake that never arrived: no armed wait, no wake in flight, no live subagents` (or an earlier captured failure), except that a run parked on a prompt or raised ask that was then withdrawn (canceled, expired, archived, or withdrawn before it opened a turn) completes with the parked turn's answer. `--timeout` still applies while parked; background receipts and `agents wait` joins are unchanged.

```sh
rimz agents codex "Prepare the release checklist." -p --timeout 30m --output-format json
rimz agents claude "Run the long migration audit." --stay false   # prints a pet name, returns now
rimz agents claude "Review the diff." -p --effort high --system-prompt-file ./review-prompt.md
cat build-error.txt | rimz agents claude -p --stdin 'explain the root cause' > out.txt
```

| Exit | Run status |
| --- | --- |
| `0` | completed |
| `1` | failed |
| `122` | launch refused by [launch middleware](../middleware.md#results) or an unreadable machine `config.toml` |
| `123` | verify failed: `--verify` still red after `--max-attempts` |
| `124` | timed out |
| `125` | budget exceeded, including a room or account cap with no headroom at launch |
| `130` | canceled, including Ctrl+C on a blocking run |

In text mode, stdout carries only the final assistant answer, rendered by the shared [agent-prose rule](../cli.md#agent-prose). Any status other than completed prints the status, captured evidence when present, and the transcript path on stderr. Ctrl+C on a blocking run cancels it and lets the wrapper stop the agent before the pane is reclaimed. A blocking run started by an agent does not stop when a prompt for that agent is queued, as [`wait`](#wait) does: its `--timeout` and Ctrl+C end the run, so it has no stop that leaves the run going. Launch with `--stay false` and join with `wait` for that.

| Flag | Effect |
| --- | --- |
| `--output-format text\|json\|stream-json` | `text` (default) prints the run's answer: the final assistant message, every turn of a [parked run](./subagents.md#launch-one-child) in order; `json` prints the full run record; `stream-json` prints run events as NDJSON while the turn runs. The JSON `run_id` opens the RimZ transcript with `rimz transcript <run_id>`; `transcript_path` is the provider's own session file. |
| `--input-format text\|stream-json` | `text` (default) uses `PROMPT` or `--prompt` plus `--stdin` content; `stream-json` reads user messages from stdin until EOF and refuses `PROMPT`, `--prompt`, or `--stdin`. |
| `--stdin` | Read stdin to EOF as prompt content. With `PROMPT` or `--prompt`, that prompt comes first and stdin follows inside `<stdin>…</stdin>` tags. |
| `--timeout <DURATION>` | Cap the run, counted from its launch, at most `365d`; exceeding it exits `124`. |
| `--stay false` | In place of `-p`: print the run's pet name on stdout and return immediately, with a receipt on stderr. Use that name with `agents wait`, `agents show`, `agents stop`, or `message --steer`. Launched from an agent, the run reports by default and joins that agent's [fleet report](./subagents.md#the-fleet-report), and the receipt says so; pass `--report=false` to drop its report. `-p --bg` is refused, naming it. `--stdin`, `--input-format`, `--max-turns`, and `--keep` take `-p` or `--stay false`, and a launch with neither refuses them. |
| `--keep` | With `-p` or `--stay false`: leave the pane open after the run completes; `rimz agents stop` reclaims it. A canceled run's agent is stopped all the same, and its pane stays until Ctrl-C in it or `rimz agents stop`. |
| `--report[=true\|false]` | With `--stay false`, from an agent: `--report=false` keeps the run out of that agent's fleet report and does not hold the agent for it (`agents wait` still reads the answer); `--report` / `--report=true` matches the one-task default. Refused on `-p`. |
| `--max-turns <N>` | Cap agentic turns through the CLI's native limit (Claude `--max-turns`, Qwen `--max-session-turns`). Other kinds refuse the run with `<agent> does not support --max-turns`. |
| `--retries <N>` | Rerun a failed (exit `1`) run up to `N` more times, appending the previous failure tail to the prompt. `--budget` applies per attempt, while `--timeout` counts from the first launch and a retry it has passed never starts (exit `124`). Timeout, budget, and cancel never retry, and otherwise the last attempt sets the exit code. |
| `--verify <CMD>` | After each completed turn, run `CMD` in the run's directory; while it fails, re-prompt the same session with the failure evidence. The command's timeout is the time left before `--timeout`, or five minutes; a timed-out verify counts as failed, except one `--timeout` cut short or left no time to start, which exits `124`. |
| `--max-attempts <N>` | Total agent turns allowed while making `--verify` pass. Default `3`, minimum `1`; requires `--verify`. Exhaustion exits `123`. |

`--retries` and `--verify` need a blocking `text` or `json` run: both refuse `--bg`, `--stay`, and `--output-format stream-json`.

A supervised run refuses at entry, before it writes a run record or opens a pane, when:

- the agent lacks a wired turn-lifecycle completion signal: RimZ's hooks for the agent are not installed and trusted, or, for a [plugin](../agent-plugins.md), `session_start`, `turn_start`, and `turn_end` are not declared in `emits`;
- the working directory is your home directory (`$HOME`), for every harness: nobody answers an unattended run's folder-trust prompt, and Claude never saves trust there. Run it from a project directory or pass `--cwd <DIR>`; a subdirectory of home passes;
- a Claude, Codex, Qoder, Antigravity, or Grok project has no recorded trust decision, because its folder-trust screen would block the prompt (run `rimz trust grant --harness <kind>` there, or answer that screen once in the provider's own interactive session; on a named account, run `rimz agents <kind> --account <NAME>` there and answer it), and when the provider keys that trust on another directory than the launch directory (a Codex or Grok project's repository root), the refusal names that directory too; a Codex folder saved as untrusted also refuses, since its Folder access prompt recurs on every launch. RimZ leaves that decision alone; trust the folder in Codex before a supervised run. Codex projectless folders without a saved decision pass;
- `-w NAME` names an existing unoccupied RimZ-owned tree that holds work, unless `--existing` is passed; the refusal includes the facts and `--existing` command from the [entry table](#relaunch-into-a-named-worktree);
- the room's daily cap or provider account's day or month cap has no headroom (exit `125`; see the [Budget CLI](./budget.md#what-a-cap-blocks));
- a fresh Qwen run's exact Alibaba account has an exhausted quota window (exit `125`); missing or mismatched readings allow the launch.

None of these writes a run record, so `agents wait` and the JSON have nothing to read afterwards. The two cap refusals exit `125` as listed. The hook, home-directory, folder-trust, non-interactive worktree-confirmation, and existing-tree entry refusals exit `2`, printed as `rimz: <reason>`, as does a flag combination the parser rejects (`--retries` or `--verify` with `--bg` or `--stay`). A combination the command rejects after parsing exits `2` too when the flags alone decide it (`-p --bg`, `--stdin`, `--input-format`, `--max-turns`, or `--keep` without `-p` or `--stay false`, `--stay false` or `--schema` with no prompt, an unreadable or invalid `--schema`); any other (`--report` on `-p`, `--max-attempts 0`) exits `1`, the same code a run that started and failed uses.

Run records, the completion wakeup, streaming, and pane cleanup are described in [scripting.md](../../internals/harness/scripting.md).

### The account check at launch

Interactive launches and relaunches check the account they run under, `default` included. An interactive agent or team launch, a cohort or lane resume, a [`restart`](#restart), a [`fork`](#fork), and a parent's message that [resumes an ended child](./subagents.md#follow-up-messages) refuse when that account's home is not a directory or RimZ's hooks there are missing. The refusal comes before any pane opens or closes and before any launch record is written, and names the fix: `rimz hooks install <agent>` for `default`, or `rimz accounts add <agent> <name>` for a named account. An explicit `rimz agents --account <NAME>` gets the same check and never falls back to the room's account. Only the launched provider's account is judged. A plugin kind declares no home for RimZ to check, so it passes. [`rimz start`](./getting-started.md#start-the-room) opens the room with a recorded warning about a configured broken named account; explicit `rimz start --account` requests still refuse. Supervised launches preflight named accounts; hidden exec retains its narrower check.

Untrusted Codex or Hermes hooks do not block an `agents` launch, restart, resume, or fork typed from your own shell, including `--bg`: RimZ prints one notice per account, and the provider asks in its pane. In Codex, choose **Trust all and continue**; in Hermes, answer `y` to each RimZ hook prompt, or RimZ cannot track the agent. Starts from an agent pane, team commands (even user-typed), loop fires, molt, and subagent resumes refuse instead, with one command to ask you to run from your own shell. Room recovery skips the affected agent and names a command you can run; the room still opens. A refused restart, fork, or recorded non-team resume names the same `@<handle>` command, appending `--account <NAME>` when `--account` was passed. A refused team launch, team-seat launch, team-seat resume, team-seat molt, or fresh refill seat during team resume or room recovery names the bare provider kind (`rimz agents <kind>`), appending `--account <NAME>` when the launch pins an account or targets a different account than that bare command selects. A non-team fresh launch, non-team molt, or unrecorded provider-session resume names its standalone agent profile only when it resolves in the effective agent profiles to an active, non-base, non-tiered row on the refused provider kind, and otherwise falls back to that kind, appending `--account <NAME>` when the launch pins an account or targets a different account than that bare command selects. Providers without an in-pane hook-trust choice still refuse untrusted hooks. Account selection commands retain their hook-trust checks. See [hook trust](./hooks-trust.md#install-hooks).

Human interactive launches, including `--bg`, warn, but continue, when the selected account has no folder-trust decision. Answer the provider's prompt in its pane or grant with `rimz trust grant --harness`. Fresh agent-started agent and team launches instead refuse, naming the directory, the grant command to ask the user to run, and the option to relaunch from a trusted directory. Saved-untrusted Codex folders warn on human agent launches and agent relaunch commands, but refuse on fresh agent-started launches, team commands, and supervised launches or resumes; see [agent folder trust](./hooks-trust.md#agent-folder-trust). Other relaunch commands retain their existing folder-trust verdicts. Supervised `agents -p` runs for providers with folder trust also refuse undecided folder trust before opening a pane. Fresh children with an explicit undecided Claude or Codex `--cwd` instead take the [private-directory fallback](./subagents.md#launch-one-child), never trusting that target.

## Resume agents

A closed agent's session files stay where its CLI wrote them, so RimZ can reopen it with the provider's own resume. Use `resume @<ref>` for one closed session (solo, team seat, or ended launched subagent), `--continue` when you know the spec you launched, or `resume` when you know the lane.

### Resume one closed session

`rimz agents resume @<ref>` reopens one retained closed root session (solo or team seat) or ended launched subagent by handle or session-id prefix:

```sh
rimz agents resume @bright-otter
rimz agents resume @a1b2c3d4 --bg
rimz agents resume @bright-otter --isolation host --model sonnet
```

A [bare session id](#resume-a-lane-by-place) (any recorded session id or UUID-shaped prefix) also works after a lane miss.

Resolution checks live agents first, then retained agents under the same channel context. After a scoped miss, a room-wide retained lookup is accepted only when exactly one agent matches, so a stopped agent's unique pet name still works from another lane. Otherwise the live miss and its correction remain the answer. An ambiguity in the requested scope refuses and names the candidates. A live root session refuses naming `rimz agents focus @<name>` and `rimz agents stop @<name>`; an ended session whose agent process is still running (a straggler, including a pane held open with `--keep`) refuses naming `rimz agents stop @<name>`, and a session whose owner lives in another PID namespace fails closed; a provider-native subagent refuses. A closed team seat reopens by its exact recorded session, preserving its team, role, lane, launch identity, role overrides, team prompt layers, and team notes, and degrading with a warning to an individual session when its team or role is missing from config; it refuses if another seat of the same role in the same team instance is live (naming `rimz agents focus @<name>` and `rimz agents stop @<name>`), is a running straggler (naming `rimz agents stop @<name>`), or cannot be verified from a private PID namespace. A live launched child is focused instead of refused or opened twice (unless `--bg` is set or an agent calls), except with `--account <NAME>`, which refuses and points to `rimz agents restart @<name> --account <NAME>`, while an ended launched child with a still-running straggler wrapper (such as `--keep`) refuses naming `rimz agents stop @<name>`. An ended launched child reopens into its live parent's subagent zone without queuing a message, taking its parent, permission cap, and isolation cap from durable records rather than the calling process, running trust preflights attended when a human calls, keeping its run, `keep` flag, and lineage, and waiting up to 10 seconds for durable bind before focusing (unless `--bg` or an agent calls); concurrent reopens of one child open one pane and the second focuses it. Reopening a child accepts `--account <NAME>` (checked against its history pool) and refuses if its parent has ended or has no bound pane, if any launch posture flag was given, if the pane does not bind within 10 seconds, or for the usual cannot-resume reasons; no limit refusal applies. `--fresh` takes lane scopes only; `--worktree` is a flag spelling of `SCOPE`. None combines with an `@ref`.

Peers launched by another agent are eligible: a child has a recorded parent, not merely a positive launch depth. Resume preserves the peer's recorded `launch_depth`, `launched_by`, and `report_to`, so it does not reset the launch-chain budget or flip whether later launcher turns report; it does not reopen a finished supervised run.

Resuming the launch of a step a workflow run still holds refuses, naming `rimz workflow cancel <run>` and then `rimz workflow resume <run>` as the way out.

The session keeps its provider, working directory, channel, and saved launch posture, with its profile rendered from current definitions. Without `--account`, a recorded session reopens on its own recorded account, even after the room switches accounts. `--account <NAME>` reopens one closed root session (solo or team seat) or ended launched subagent on another account of its provider without changing the room's selection, refuses an unknown account or an account outside the session's history pool before any write, and keeps the new account on later reopens. Missing worktrees, unsupported resume CLIs, absent saved conversations, resume caps, unsupported prompt replacement, and unavailable or removed accounts refuse rather than launching fresh. A missing worktree also records the session ended. Success prints `resumed <kind>:<name> (<session-id>)` on stdout (`reopened <kind>:<name> (<session-id>)` for an ended launched child), ending with ``; on account `<NAME>` `` when `--account` was passed.

For one session, `--isolation`, `--ask` / `--yolo`, `--model`, `--effort`, `--fast` / `--no-fast`, `--harness`, and `--tier` replace the saved values and are saved for later resumes; omitted flags keep the record. These follow the [cohort override rules](#continue-a-cohort): `--harness` must keep the session's provider kind (for example switching between `opencode` and `opencode-mini`), `--tier` selects only models the session's provider runs in the requested row without climbing, whether the session launched a definition, a profile, or a bare provider name, `--model` must be a model the session's provider runs, and `--model` clears the tier. A rejected override refuses with `cannot resume @<name>: <reason>` before placing anything, rather than resuming bare. System-prompt files and `--` passthrough are refused; update the profile instead. Lane scopes refuse launch overrides (use `rimz agents <spec> --continue` or `rimz teams resume`) and refuse `--account` (pointing at `rimz agents resume @<ref> --account <name>` and `rimz agents <spec> --continue --account <name>`).

When the resolved isolation differs from what the session last ran under, stderr prints one line: `rimz: @<name> ran <old>; resuming under <new>`. This also reports a changed profile or machine policy without a flag. Older sessions without recorded isolation history and newly adopted sessions have no isolation warning. Scoped preflight uses the resolved isolation and refuses before any pane opens or is taken over.

From the session's recorded directory inside the room, default placement takes over the current pane and returns to its existing shell on exit. From elsewhere it opens a focused tab. The configured placement policy still applies; `--bg` and agent callers keep focus, turning an in-place resume into a split instead. See [placement](#channel-worktree-and-placement).

A closed session's record is retained for at least 14 days after it ended; `rimz agents list --all --filter live=no` and `rimz agents show @<name>` still find it. Resuming also needs its working directory and the provider's saved conversation. A resumable solo exit prints `resume with rimz agents resume @<name>`, naming that exact session rather than matching a newer one by profile; a resumable team seat without a managed `-w` worktree name prints ``resume with `rimz agents resume @<name>`, or start fresh with `rimz agents <team>.<role>` ``.

### Continue a cohort

`--continue` relaunches the prior cohort that matches the spec, taking identity, working directory, and channel from the store:

```sh
rimz agents forge --continue                           # the newest forge cohort
rimz agents forge -w restore-living-team --continue    # that worktree's forge cohort
rimz agents claude,codex --continue                    # the newest matching inline cohort
rimz agents claude --continue                          # the newest matching Claude root session
rimz agents astra --continue                           # the newest root session of profile astra
```

| Spec | Matches |
| --- | --- |
| a team | the cohort by team name, member by role |
| an inline multi-agent spec | the saved launch group, member by cell order |
| a single kind | the newest root session of that kind, live or closed |
| a profile | the newest root session launched from that profile, live or closed |

Scope follows the worktree. `-w NAME` resumes that worktree's cohort; bare `-w`, or no flag while you stand in a worktree, scopes to the current worktree; from the project root, the newest match anywhere in the room wins.

Before opening a pane or taking over the current one, stdout starts with `resuming <spec> in #<lane>`. When several places match, it reads `resuming <spec> in #<lane> (newest of N; others: run rimz agents resume from the project root)`. `N` counts distinct matching closed lanes (worktree and channel pairs), including the selected one, not sessions. One worktree can hold several matching channels, so run the suggested listing from the project root. Per-member receipts follow: `resumed <kind>:<name> (<session-id>)` or `started fresh <member>`.

A matched member that is still live refuses the command, so an address is never duplicated. `rimz agents resume @<ref>` can reopen an older closed solo session even when the newest matching root is live, or reopen a closed team seat when its role is not live in the same team instance. Cleanly closed members still match while their worktree exists. A single non-team cell whose session cannot resume refuses instead of launching fresh. Teams and multi-cell cohorts refill unresumable cells fresh in the cohort's directory and channel. A named team with no matching members instead reopens its newest checkout held by an unfinished board in the same scope, with every member fresh and the board and channel retained. Otherwise, a spec that matches nothing fails and names the specs the same scope can resume.

A single-cell resume run from the cohort's own directory takes over the current pane, so the resume half of the hint an exiting team member leaves works from the shell it dropped into, while the fresh half starts a new seat for that role whether another member is live or the whole cohort closed with work in the tree. When the seat ran in a RimZ-managed worktree's own lane, the hint prints ``resume with `rimz agents forge.coder --continue -w <worktree>`, or start fresh with `rimz agents forge.coder -w <worktree> --existing` ``; at the project root, in a `--channel` lane, in a named lane homed at that worktree, or under `--cwd`, the resume half prints ``rimz agents resume @<name>`` and the fresh half omits `-w` and `--existing` (``resume with `rimz agents resume @<name>`, or start fresh with `rimz agents forge.coder` ``). On a refused launch with a resumable session, the team seat's exit hint prefixes `fix it, then ` to that same pair; when no session can resume (startup failure, non-resumable exit, or a refused launch without a saved session), it prints only ``relaunch with `rimz agents forge.coder` `` (with `-w <worktree> --existing` when managed in its own lane). An agent caller or `--bg` makes an in-place resume a split instead, under the [focus rule](#channel-worktree-and-placement). Run from anywhere else, a lane-scoped resume opens its own tab.

`--continue` accepts `--isolation host|scoped|sandbox`, `--ask` or `--yolo`, `--model`, `--effort`, `--fast` or `--no-fast`, `--harness`, and `--tier`. Overrides become the saved launch record for later resumes, restart, and rebirth, except an OpenCode effort-only resume warns and keeps its saved level. Omitting them replays the saved effort, fast mode, code mode, and harness pin; `--harness` updates the saved harness pin (including switching between a kind and its launch variant, such as `opencode` and `opencode-mini`) while keeping any recorded code mode on the conversation. Pi and OpenCode restore their native session's model; other providers replay the saved launch model, including suffixes such as `opus[1m]`, so restate their in-session `/model` switches with `--model` to keep them. A launch that named no model resumes with none even when its profile or team role has since gained one; that model applies on a fresh launch or with `--model`. An explicit OpenCode resume model is checked against its configured catalog and switches that session before reopening; see [model selection](../../internals/agents/adapter_opencode.md#model-selection) for matching and limitations. Sessions predating launch records retain their legacy profile and tier behavior. Isolation replaces the recorded override and also survives child launches. In a team or multi-cell cohort, a member with no resumable session starts fresh and records its launch settings normally.

`--harness` must name a registered runtime of the same provider kind as every seat in the cohort, fresh refill seats included, or the whole resume refuses; a same-kind fresh refill seat takes that harness's launch variant (or clears an inherited variant) and saves it on its launch record. `--tier` selects only entries the session's provider runs in the requested tier (the same eligibility rule as a fresh `--harness` pin, including multi-provider clients and foreign-prefix models such as Antigravity `claude-*`), never a higher tier, on a definition, a profile, or a bare provider name alike; a missing entry refuses the whole resume and names the tiers that carry an eligible model for that provider. `--model` must be a model every resumed member's provider runs (Pi and OpenCode run any provider's models, and a model no provider owns passes), and a tier name is refused with the fix `--tier <tier>`, as on a fresh launch. Under `--model` or `--tier` the effort is the one the build under that model gives (the profile, then the harness base, then the model's default) unless `--effort` sets one. `--model` and `--tier` conflict. A launch `PROMPT` (positional or `--prompt`) is queued to the layout's leader as a user message for its first available turn after reopening, not as a new-session prompt. On a team's resume it replaces the one wake the return would send ([`rimz teams resume`](./teams.md#resume-a-team)).

`--account <NAME>` reopens a single-provider cohort on that account without changing the room's selection: every resumed seat is checked against its history pool before any write, any fresh refill seat starts on that account, layouts spanning more than one provider kind refuse with the same refusal as a fresh launch, and each reopened or refilled seat's receipt line ends with ``; on account `<NAME>` ``. Resume refuses `--system-prompt-file`, `--append-system-prompt-file` (update the profile instead), and passthrough arguments after `--` (use supported profile settings or launch fresh). Identity and cohort options `--channel`, `--cwd`, `--name`, `--description`, `--budget`, `-p`, and `--existing` still conflict with resume.

### Resume a provider session

`rimz agents claude --resume=<ID>` and `rimz agents launch claude --resume <ID>` reopen that exact provider session, not the newest matching cohort. Put the kind or solo profile before the flag. The optional value consumes the next word: `rimz agents claude --resume "fix it"` looks up the id `fix it`, and `rimz agents --resume claude` consumes `claude` as the id rather than the spec.

Bare `--resume` opens the provider's own session picker under the room's account, with the solo profile's launch settings plus the allowed launch overrides (below) and no prompt. [Picker support](../agent-support.md#provider-session-resume) varies by provider. The card binds once you pick a session; lazily-registering providers (Codex and Kiro) bind at the first prompt instead. Picking a closed session already recorded in this room restores its old handle and history with the settings the picker ran with; an unknown session keeps the newly minted handle. The receipt names the provider and lane, not a session id. A tier-routed profile routes as a fresh launch does, so a move prints its stderr routing warning. Unsupported providers refuse and name the supported alternatives.

Pickers are never automatically relaunched, even after a startup crash; rerun the command to try again. If the picker exits before any session binds, RimZ exits silently without a resume or relaunch hint. Once a session has bound, its later exit gets the normal resume or relaunch hint.

An exact id already recorded in this room keeps its handle and history, with the same account and lifecycle checks as `rimz agents resume @<handle>`. A kind name does not constrain the saved profile; a separately named solo profile must match it. A kind or profile mismatch refuses and names that handle. Prefix matching is available through `agents resume @<ref>` or a session-shaped bare word after a lane miss, not through the provider's `--resume <ID>` flag.

Otherwise Claude and Codex look only in the room account's provider home, including old and archived Codex sessions. A found session opens in its recorded working directory with a new RimZ handle, the room's login, and the selected solo profile. No session files are copied or linked between accounts. Both recorded and adopted sessions print `resumed <kind>:<handle> (<id>)`.

Recorded and adopted exact ids accept the [single-session overrides](#resume-one-closed-session), with the same save, omission, refusal, and isolation-warning rules. Bare `--resume` takes `--harness` only when it names the picker's own harness (the provider kind after any `--model` or `--tier` routing) or a launch variant of it, and refuses a cross-kind `--harness`; the other overrides stay ordinary launch flags. This flag still conflicts with `PROMPT`, `--prompt`, `--account`, `--continue`, `--stay`, `--schema`, `--timeout`, `--keep`, `--stdin`, `--input-format`, `--max-turns`, `--channel`, `--description`, `--budget`, `-w`, `--existing`, `--report`, `--cwd`, `-n`, `-p`, system-prompt files, and `--` passthrough. `--bg`, `--new-tab`, and `--new-pane` remain available. Send an instruction afterwards with `rimz message`.

| Refusal | Next step |
| --- | --- |
| Team, team role, or multi-cell spec | Use `--continue`. |
| Recorded kind or profile differs | Use the printed `rimz agents resume @<handle>` command. |
| Recorded session is live | Use the printed `rimz agents focus @<handle>` command. |
| Recorded team member or child | Use the printed `rimz agents resume @<handle>` command (or `rimz subagents` for a child). |
| Id not found | Check the kind, exact id, and account home named in the error. |
| Provider has no by-id locator | Resume a session already recorded by RimZ, use bare `--resume` when it supports a picker, or use `--continue`. |
| Cross-kind `--harness` on bare `--resume` | Resume with the same harness (or a launch variant of it) or launch fresh. |

### Resume a lane by place

`rimz agents resume [SCOPE]` makes one lane whole again from its recorded agents, without retyping the team or layout:

```sh
rimz agents resume '#docs'        # the docs lane
rimz agents resume '#docs' --fresh # new team sessions in the lane's saved shape
rimz agents resume pr-69          # by worktree name
rimz agents resume -w pr-69       # flag spelling of the same scope
rimz agents resume                # in a worktree: that lane; at the project root: list resumable lanes
```

`SCOPE` takes a `#channel` (`root` for the root lane), or a worktree name, branch, or directory name. A path is not a scope, for a worktree or the project root. An `@ref` instead selects [one closed session](#resume-one-closed-session). A bare session-shaped word, positional or after `-w`, tries the lane first, then one session. Its shape is lowercase hex in the `8-4-4-4-12` UUID layout, either all 36 characters or a prefix containing at least the first eight hex digits and every hyphen reached. A leading `#` always means a lane. `--fresh` keeps a lane-only lookup. Resolution is local: no network request, no worktree creation.

On a lane miss, a recorded session-shaped word resumes exactly as `resume @<id>`, including its refusals and receipt. An unrecorded full id searches the room account's Claude and Codex homes. A match refuses with exit 1, names the kind and home, and prints `rimz agents <kind> --resume <id>` (`--bg` is preserved); nothing is launched. A solo profile of that kind may replace the kind name. Multiple matching kinds each get a command. A session-shaped word found nowhere reports no lane and no session matched, lists up to eight known lanes, and names `@<handle>` or a session-id prefix for one closed session. Full-id misses name the homes searched; prefix misses explain that prefixes match only RimZ's records and a full id also searches provider homes. A non-session-shaped word, or any typed word under `--fresh`, gets a lane miss that lists the lanes and the `@<handle>` and `@<session-id>` spellings without a session lookup.

Launch overrides and `--account` apply only to `resume @handle` or `resume @<id>`, not a lane scope, a bare session id, `-w`, or bare `resume`. To change a lane's launch settings, use `rimz agents <spec> --continue` or `rimz teams resume`; to move an account on reopen, use `rimz agents resume @<ref> --account <name>` or single-provider `rimz agents <spec> --continue --account <name>`.

Members are root sessions: subagent children never come back through resume; their parent relaunches what it still needs. An agent a [restart](#restart) or [molt](#molt) moved to a new session counts once, as that session; the session it left never comes back. The durable lane listing's `MEMBERS` and `LIVE` counts exclude children.

At the project root, the listing shows only lanes with closed members, in columns `LANE MEMBERS LIVE CLOSED LAST ACTIVE`. It ends with `resume one: rimz agents resume '#docs'`, using the first listed lane's quoted label. With no lanes it prints `nothing to resume`; when every lane is already live it prints `nothing to resume: every lane's agents are live (rimz agents list --all)`. Both exit 0.

Before opening any pane or tab, resume announces `resuming N closed agent(s) in '<lane>'` for a partial restore, or `resuming N agent(s) in '<lane>'` for a full restore (`relaunching` with `--fresh`). Any `skipped live <label>` lines precede the announcement. There is no second receipt after opening; a failed open still reports its error.

When rebuilding a team tab, a member the lane cannot resume comes back as a fresh seat; its old session ends `rimz.seat-refilled` when the tab opens.

| Lane state | Result |
| --- | --- |
| every member live | Focuses the pane the room's pane listing shows the freshest member in and exits `0`, or reports it already live without jumping for an agent caller or `--bg`. A member no listed pane hosts refuses with `live lane agent has no bound pane`, and a failed listing read with `lane '<lane>': <cause>; nothing was focused`. |
| some members live | Splits only the closed members back into the live tab, keeping their resolvable role and team prompt layers, and reports each live handle it skipped. |
| every member closed | Rebuilds restorable team layouts in declared order and restores each other agent in its own tab, opening tabs freshest first and focusing only the lead tab unless `--bg` or an agent caller keeps focus. A team that cannot restore warns with its name and cause; its members resume individually. |

Each restored agent keeps its session id, role, team, channel, and working directory from the store, so a lane comes back under the same handles after a soft reset. Profiles, role bindings, and team prompts render from the current Markdown definitions; an all-closed restore also rebuilds team layouts. Beside live members, a closed member whose team or role is missing, or whose team layer cannot apply while its solo profile still resolves, resumes with its solo profile instead. A warning names the team, lane, cause, and affected resumed handles, grouped once per team and cause. During an all-closed restore, if a team's definition is gone or no longer resolves, or a saved seat's launch settings cannot be restored, its members resume as individual sessions without the team's layout and prompt layers. A warning names the team, lane, and cause. `--bg` and agent callers keep focus where it is, under the [focus rule](#channel-worktree-and-placement).

`--fresh` starts new sessions for the lane's closed named teams, with new handles and the same roles, channel, and working directory, using current team layouts. No team name is needed. Members pick up from `.rimz/team/blackboard.md`, the `.rimz/team/<stage>-notes.md` files, and the code rather than old conversations. Like [fresh cohort relaunch](#relaunch-into-a-named-worktree), it preserves the checkout and files. Standalone roots are skipped with deduplicated relaunch commands: `-w <worktree>` for a worktree lane, `--channel <channel>` for a project-root channel lane, and no place flag otherwise. A team that cannot restore warns with its name and cause; its members are not relaunched, and their relaunch commands are listed too. A lane with live root members, only provider-discovered sessions and no saved shape, or no restorable team is refused. The last refusal includes each failed team's warning and the relaunch commands. On this verb `--fresh` works with every scope spelling and `--bg`; it does not inherit the cohort launch flag's conflicts.

When RimZ's own records for a lane are gone, Claude and Codex sessions are recovered from the providers' local session stores: the newest concurrent set of sessions comes back, with exact session ids, each in its own tab without roles or teams (those exist only in RimZ). Older, non-overlapping sessions stay closed and are reported by kind and session id. At the project root, the bare listing includes worktree lanes found only in those provider stores.

| Error | Meaning |
| --- | --- |
| ``no lane '#docs' in this workspace; lanes: #root; resume one closed session with `rimz agents resume @<handle>` or `@<session-id>` `` | The scope matches no lane and is not a session lookup, including under `--fresh`. The lane list is omitted when empty. |
| ``no lane and no session matched 'aaaaaaaa' in this workspace; lanes: #root; resume one closed session with `rimz agents resume @<handle>` or a session-id prefix; a prefix matches only sessions RimZ recorded; the full id also searches the room account's provider homes`` | Neither a lane nor a recorded session matches this prefix. Full-id misses instead end with `searched provider homes: <kind>: <home>, …`. |
| ``session `aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee` was found in claude: /home/me/.claude, but RimZ has not recorded it; nothing was launched; run `rimz agents claude --resume aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee`; a profile of the same kind may replace the kind name`` | The full id exists in a provider home but not in this room's records. Choose the kind or a solo profile and run the printed command. |
| `worktree for '#docs' was removed; recreate it with rimz agents <spec> -w docs` | The lane's checkout is gone. |
| `nothing to resume in '#docs'` | No eligible lane session was found in RimZ's records or bounded provider discovery. To name an older Claude or Codex session directly, use `rimz agents <kind> --resume=<ID>`. |
| `cannot relaunch '#docs' fresh with live members @coder; stop them with rimz agents stop, or resume without --fresh` | Fresh relaunch would duplicate live members; the error names their handles. |
| `no saved team shape in '#docs'; resume without --fresh, or launch with rimz agents <spec> -w docs` | Fresh relaunch needs durable lane records; provider session files alone cannot reconstruct its shape. |
| `no restorable team in '#docs' to relaunch fresh` | No team can be restored; the error includes each failed team's warning, if any, followed by `launch with:` and the relaunch commands. |
| ``RimZ hooks are missing for claude account `default` at `<home>`; run `rimz hooks install claude` `` | An account a member would launch under fails the [account check](#the-account-check-at-launch); nothing is resumed. |

Resume planning is described in [fleet.md → Resume and rebirth](../../internals/harness/fleet.md#resume-and-rebirth).

## Inspect profiles and launch plans

### Validate definitions

```sh
rimz agents validate
rimz agents validate --json
```

Reads the merged home and installed-pack Markdown definitions without launching agents or generating files. Human output groups agents, subagents, and teams with their resolved seats, then prints source-attributed errors and warnings, including pack record, manifest, and conflict problems. JSON emits `{rows, errors, warnings}`; warnings carry `path` and `message`. Any error exits nonzero; unknown manifest keys and other warnings do not. Enforced skill lists use the provider root (owned links skipped), then the project skills of the current directory's checkout, then the shared library, then packs. Host definitions without a provider switch warn that the list is unenforced and look up only a listed skill found solely in a project folder the provider does not read, which fails. See [the format and failure classes](../definitions.md#validation-and-failures).

The `KEEP-WARM` column shows declared `max` and `while` values after definition inheritance, without the global `harness.keep_warm` default. JSON rows carry `keep_warm: { "max": "<duration>" or null, "while": "<condition>" or null }`, omitted when both are unset; solo rows have `max` only. Team-role values resolve per field from role, then team, never the profile behind the seat. Invalid conditions, non-stage keys, undeclared stages, or `while` on a solo definition or unstaged team are refused at load. Warnings judge the effective policy including the global default: settings that prevent a hold (subagent namespace, pings off, lifetime off or under the floor), a resolved `max` over the ping cap, and a `while` with no resolved maximum when `harness.cache_keepalive_max` is `off`: it holds nothing until a maximum is set. Lifetime warnings check each sign-in mode's settings, defaults, and fallback, naming modes when they differ; an unknown lifetime means the fallback is `off` (the default), except on a kind whose launch requests a long cache for keep-warm seats (Pi): validate judges that kind as the one-hour cache it requests, which the seat holds only on a route that reports each write's retention (Pi's Anthropic models). An `infinite` lifetime produces no lifetime or cap warning. Lifetime warnings say an agent's own cache writes can change its lifetime beyond this static check. See [keep-warm](../definitions.md#keep-warm).

### Discover agent profiles

`rimz agents profiles` lists the configured direct definitions and launch commands as compact cards, with each profile's description. A nonempty permission-rule list adds `  allowed-tools: Bash(git *), Read` after the description; JSON includes `"allowed_tools": ["Bash(git *)", "Read"]`, omitted when unset or empty. Subagent and team profile listings show the same detail. A [harness base](../definitions.md#harness-bases) (`agents/<kind>.md`) is listed under its kind's name. A built-in or plugin harness with no home or pack harness base is launchable but not listed, and teams are listed by [`rimz teams list`](./teams.md#list-teams). Team role profiles, named `<team>.<role>` for a configured team, appear only with `--teams`; [`rimz teams profiles`](./teams.md#list-team-role-profiles) lists them alone. A [workflow-embedded definition](../definitions.md#workflow-embedded-definitions) is never listed: only its workflow's own launches reach it.

```sh
rimz agents profiles
rimz agents profiles --path          # add each entry's defining file
rimz agents profiles --teams         # include team role profiles
rimz agents profiles --json --path
```

Each card's first line ends with its [origin label](../definitions.md#validation-and-failures) in brackets: `[mine]`, `[crew]`, or `[mine → crew]` for a home definition inheriting from pack `crew`. The listing reads machine sources only, not repository definitions under `.rimz/`.

JSON includes `source` (`profile` or `command`), `origin` (`mine` or `pack`), `pack` only for a pack origin, and `inherits` only for a definition's own qualified `extends:` parent. Only `--path` adds the absolute `path`; `source` does not describe provenance.

Tiered profiles show `model (tier)`, or `model (tier, fallback)` when resolution used a higher tier. Changing families within a tier is not a load-time fallback. JSON adds `tier` and `tier_fallback` only for tiered profiles; `model` and `effort` stay concrete. Effort and fast list what the launch takes: a profile that writes neither shows its harness base's value, then the built-in default effort for its kind and model, while a written value, `auto` included, wins. Fast shows only when on. Validation rows use the same tier fields and fallback marker. `agents validate` warns once per routed definition and excluded family, naming the listed model and why that family cannot run it; warnings do not fail validation.

### Explain a launch

`rimz agents explain` prints the launch plan for one agent without launching it. It opens no pane, mints no name or launch id, writes no store record, and creates no prompt files, temp units, or mount-view copies (skills and system SSH config).

```sh
rimz agents explain coder --model gpt-6-astra --effort high
rimz agents explain coder --tier senior
rimz agents explain forge.coder --json
rimz agents explain @coder
rimz agents explain coder --prompt > prompt.md
rimz agents explain coder --mcps
rimz agents explain coder --context '{"reading":{"window.5h.left":"10"}}'
```

| Target | Describes |
| --- | --- |
| a profile or `<team>.<role>` | A fresh launch, resolved exactly as a launch would be, including any configured `[middleware] launch` chain. Works without a room. A multi-cell layout is refused. |
| an `@handle` | What `restart` would run for that recorded agent under the current profile configuration: a resume of the recorded conversation when supported, otherwise a fresh launch with the reason. The plan shows the recorded name and launch id, which a real restart keeps for both resumed and fresh restarts (a fresh restart starts a new session under them). Needs existing room state. Does not run launch middleware and refuses `--context`. |

With a profile target, `--subagent-profile` explains that profile from `subagents/`, as a [subagent-profile launch](#launch-a-subagent-profile) would run it, under the same refusals; an `@handle` target refuses the flag, since the agent's recorded profile table already decides. With a profile target, `explain` accepts the launch overrides `--account`, `--ask`, `--auto-approve`, `--yolo`, `--model`, `--tier`, `--harness`, `--effort`, `--fast`, `--no-fast`, `--isolation`, `--system-prompt-file`, `--append-system-prompt-file`, `--budget`, and passthrough arguments after `--`, with the same precedence as a launch: `--ask`, `--auto-approve`, and `--yolo` replace even a profile's declared permission mode. `--account rimio` previews the selected provider's `kind@rimio` account and refuses an unknown name. The report's `overrides` list records the flags you passed, not that each one won. Passthrough arguments are repeated only when preserved in the provider argv; otherwise the list points to that argv instead of exposing replaced values, such as inline Claude settings. With a fresh target, `--context <JSON|PATH>` overlays a JSON object (inline `{...}` or file path) onto the middleware context `ctx` and its lazy facts without changing what `next` resolves against ([testing with explain](../middleware.md#testing-with-explain)). An `@handle` target refuses every override and `--context`.

The default report shows:

- a routed profile's tier and chosen model, including a `--tier` override, and every entry passed ahead of it with its usage reason or full build error;
- the profile chain, including a harness pin from `--harness` (or the recorded harness for `@handle`) and kind routing from `--model` or middleware, naming the profile's file chain and then the final harness base without any earlier provider base (`writer ← claude` becomes `writer ← codex`);
- the action, working directory, and effective settings, with `fast` and `code-mode` as `on`, `off`, or `auto`, an `auto-compact` row when the launch sets an enforced auto-compaction ceiling (provider-native or RimZ-enforced), a `labels` row (sorted, JSON-quoted, comma-separated) when middleware attached labels (or an `@handle` replay carries recorded labels), `(harness base <kind>)` or `(built-in harness base <kind>)` after each of effort, fast, code mode, and auto-compact that the harness base supplied, and `(middleware)` after an effort or fast value that launch middleware set;
- a `Middleware` section when `[middleware] launch` is non-empty, listing the chain in order, each `next` call with its request, outcome (including non-empty `notes`, `labels`, and `limits`), and returned mark, the final result, every `log` line with its enclosing call and returned mark, and the lazy facts read; on a reject, hold, chain error, refusal, or post-accept error, `explain` prints the `Middleware` trace without a plan and exits with the launch's own error and status (exit `122` for a hold, reporting it at once without waiting), writing no machine log record or assist;
- the provider argv and the wrapped argv;
- the launch's environment overrides and unset keys (not the whole ambient environment);
- the grant: the applied tools list (or the provider default when the launch applies none), each RimZ capability the launch has with how it reaches it (`mcp(<tool>)` or `skill(<name>)`), the profile's `subagents` allowlist or `unrestricted`, and the `allowed-tools` rules;
- prompt sources, the composed prompt text, and how the RimZ reminder is delivered;
- scoped-view mounts, pins, copies (skills and system SSH config), and skill omissions;
- the skill policy: scoped view, host provider switch with unlisted keys, or an unenforced-list warning.

`--json` emits the same plan with the fields `isolation` (`host`, `scoped`, or `sandbox`), `isolation_source` (`--isolation`, `recorded --isolation` for an `@handle` target, `middleware` when middleware set isolation, `profile default <name>`, or `machine policy`), `target`, `kind`, `action`, `action_note`, `name`, `launch_id`, `account`, `cwd`, `profile`, `overrides`, `mode`, `model`, `effort`, `fast` and `code_mode` (`true`, `false`, or `null` for auto), `auto_compact` (the enforced auto-compaction ceiling in tokens, or `null`), `budget`, optional `labels` (sorted string array of middleware labels on the planned or replayed launch, omitted when empty), `grant`, `skills`, `program`, `provider_argv`, `argv`, `env`, `unset`, `redacted_keys`, `prompt`, `sandbox`, optional `middleware` (present when `[middleware] launch` is non-empty, holding the [evaluation trace](../middleware.md#evaluation-log)), and `warnings`. On a middleware reject, hold, chain fault, refusal, or post-accept error with `--json`, stdout carries `{ target, middleware, warnings }` before the command exits with the launch's error and status. Beside `effort`, `fast`, `code_mode`, and `auto_compact`, the fields `effort_source`, `fast_source`, `code_mode_source`, and `auto_compact_source` name the layer that supplied each planned value, the way `isolation_source` does: `profile <name>` for the profile layer that writes it, `role <role>` for a team role's own value, `harness base <kind>`, `built-in harness base <kind>`, `built-in default`, `machine default`, `middleware` (an effort or fast value launch middleware set), the launch flag (`--effort`, `--fast`, `--no-fast`), or a `<kind>-fast` target. For an `@handle` target, `recorded` marks only a value the launch record holds; every other value names the layer of the current profile that the replay read. Each is `null` when its value is.

`grant` carries `tools` (the applied tool names, or `null` for the provider default), `rimz_capabilities` (each `{name, via}`, the capability and how the launch reaches it), `subagents` (the allowlist, or `null` for unrestricted), and `allowed_tools` (the rules, or `null` when none are set).

`skills.callable` is `null` for native discovery, an array of callable names for an explicit list, and `[]` when no skill is callable, including when an applied tools list lacks `Skill` ([skill policy](../../guide/configuration.md#skills)). `skills.hidden` lists the `rimz-*` skills withheld because the launch serves their [MCP tools](./mcp.md), and `skills.callable` leaves them out. The human `callable:` line names the tools list when that is the reason; the separate `profile view:` line still describes skill visibility.

`prompt.sources` lists sources in composition order. File sources have `path` and `bytes`; the embedded team consensus has `builtin: "team consensus"` and `bytes`, with no `path`, the shipped `reflect` [consensus piece](../definitions.md#consensus-pieces) has `builtin: "consensus piece reflect"`, and a [built-in harness base](../definitions.md#harness-bases) has `builtin: "harness base <kind>"`. Any custom consensus piece appears as an ordinary file source by its trait file. The human report labels each embedded source `source: built-in <name> (N bytes)`, and adds `; read-only copy at <path>` when its [inspection copy](../definitions.md#the-built-in-consensus-copy) exists; the JSON shape does not carry that path.

A routed plan also carries `tier`, `tier_skipped` for usage passes, and `tier_unbuildable` for build passes (`model`, full `error`); empty pass lists are omitted. Later static exclusions do not appear as passes.

`--prompt` prints only the composed configured system prompt, then two newlines and the RimZ reminder. It cannot show a provider's built-in instructions or prompt options passed as raw provider arguments (those appear in the argv report). When the provider has no channel for appended system text, it still prints the reminder and notes on stderr that the reminder is not delivered. `--prompt` and `--json` conflict; warnings go to stderr.

`--mcps` prints only what the launch hands its provider for [MCP](./mcp.md#launch-registration), read from the same compiled plan and the adapter's own output. Under `MCP servers`, the `rimz` row says RimZ's server `serves` the capabilities the profile's `capabilities:` grant names, or with no grant those its `mcps` list keeps (on Antigravity it adds `as rimz_tools`, the name agy gives the plugin's server), is `off` by `[agents] rimz-mcp-server = false` or by the Codex override, named in the row, that sets its `enabled` to false last (a `mcp_servers.rimz.enabled` key or a `mcp_servers` or `mcp_servers.rimz` table), by a `--no-mcp`, `--no-extensions`, or `-ne` in a Pi profile's arguments, or is `not handed over` because the installed Pi extension or Grok `[mcp_servers.rimz]` table differs from what this `rimz` ships (the row names its path and `rimz hooks install pi` or `rimz hooks install grok`), or because the list names no RimZ capability (for a profile that writes `capabilities:`, because its capabilities name none with MCP tools) and the launch is no role seat of a staged team and carries no answer schema; the `your servers` row says the launch keeps every server the account and project configure, `only` the servers a Claude `allowedMcpServers` list, an Antigravity agent file beside `inheritMcp: false`, or the OpenCode `policies` allows after their `mcp:*` deny name, as `integration.use` on `mcp:<name>` or `mcp.use` on the bare name (`(policies)` on OpenCode), or which Codex servers it `switched off`. On Antigravity the `your servers` row is read from the planned agent file, and on a resume, which writes none, it says the conversation keeps the servers it started with. While the server is handed over and on, `Hidden skills` names each `rimz-*` skill of a served capability that the launch withholds from the model because it serves its MCP tools (none on host Antigravity, on host Pi, on OpenCode, or on Grok), and a table lists each tool with its capability, its estimated size in tokens (as `rimz mcp tools` counts it), and its `LOAD` as the launch passes it: on Claude, a `--always` or `--deferred` flag naming the capability in the `rimz` entry of `--mcp-config`, else that entry's `alwaysLoad`; on Antigravity, the capability's mark in `RIMZ_MCP_SERVE`; on Pi, the exposure Pi gives the tool, read from `RIMZ_PI_MCP_EXPOSURE` (`direct`, `deferred`, or Pi's default `codemode`); on Codex, the `rimz` server's `omit_tools_from` override; on OpenCode, the tool's entry in `RIMZ_LAUNCH_MCP_TOOLS` (`native`, `pinned`, or `code mode`), else `native` when the `rimz` entry carries `codemode: false`; `default` when the launch passes neither, so the provider's own default applies. A mark the launch cannot apply is appended after a `;` to the line it concerns, as ``the <key> entry `<entry>` is not applied: <reason>``: a served capability's mark to the `LOAD` of each of its tools, a mark on one of the user's servers to the `your servers` row, and any other mark to the `rimz` row, a mark on `rimz` also to the `LOAD` of each tool that shows no mark of its own and reads the mode it asks for. On a Claude launch with code mode on, the `always` load a role seat of a staged team gives `rimz-blackboard`, or a launch with an answer schema gives `rimz-submit`, is not applied either, and each tool's `LOAD` says so as ``the `always` load a staged team's role seat gives `rimz-blackboard` is not applied: <reason>`` or ``the `always` load a launch with an answer schema gives `rimz-submit` is not applied: <reason>``. `Provider arguments` shows the `--mcp-config` or `-c mcp_servers…` arguments that carry the servers (on Antigravity, `Agent file` shows the file's `inheritMcp` and `mcpServers` lines, and `Launch environment` the `RIMZ_MCP_SERVE` and `RIMZ_MCP_CWD` values the launch sets for the plugin's server; on Pi, `Launch environment` shows those two and the `RIMZ_PI_MCP_EXPOSURE` value the `rimz.ts` registration reads; on Grok, `Launch environment` shows `RIMZ_MCP_SERVE` and `RIMZ_MCP_CWD` for `[mcp_servers.rimz]` in `config.toml`; on OpenCode, `Inline config (OPENCODE_CONFIG_CONTENT)` shows the `mcp.servers.rimz`, `policies`, and `permissions` members the launch writes, as `RIMZ_OPENCODE_MCP_CONFIG` records them, never the inherited value's own, and `Launch environment` the `RIMZ_LAUNCH_MCP_TOOLS` value), and `Check it` points to the provider's own views: `claude mcp list` and `/context` in the session for Claude, `CODEX_ROLLOUT_TRACE_ROOT` for Codex, `/mcp` in the session for Pi (the `rimz` server and each tool's exposure), and `grok mcp list` and `/mcp` in the session for Grok. While the server is handed over and on, `Served text` then prints, word for word, what RimZ's server puts in the agent's context: the server instructions with their estimated tokens, then one `## <tool>` section per tool, with a line giving its tokens, capability (`-` for `guide`), and load mode as the launch passes it, without the caveat the table adds for a mark the launch cannot apply (on OpenCode, the `LOAD` the table shows), then its description and its input schema as a `json` block. The instructions' heading and a tool's line end with `text <path>` for each part whose text is a [replacement file](./mcp.md#replace-the-wording). RimZ cannot see the tools of the user's own servers, and the section says so. A kind that takes no MCP servers from a launch prints one line saying so. `--mcps` conflicts with `--json` and `--prompt`.

Explain applies the same checks as a launch. System-prompt files must be readable UTF-8, and configured isolation and skill capabilities must pass their preflights: a failure is an error, never a partial plan. The launch-chain check is the exception: when a real launch from here would fail it (a subagent caller, the chain limit, or a caller identity RimZ cannot resolve), `explain` still prints the plan, without launch ancestry, and warns that a real launch from there would be refused. Explain also skips the check that refuses a fresh launch whose `tools` or limiting `mcps` list only an agent file could carry when the launch has no system prompt (Antigravity): it prints the plan, which writes no agent file and so limits nothing. A profile whose permission posture is missing or incompatible is shown without it, with a warning.

Secrets from granted project `[[agents]]` `env` and home definition `env` values print as `<redacted>` in the environment map, the matching argv environment tokens, and scoped-view pins (while `RIMZ_DEFINITION_ENV_KEYS` itself stays visible because it holds key names only). Redaction goes by environment key, not by value, so paths derived from a secret value stay visible in mounts, scoped-view copies, warnings, and errors. Everything else prints in full, and there is no flag to reveal secrets. When `explain` runs in an environment carrying `RIMZ_DEFINITION_ENV_KEYS`, `unset` lists each valid parent definition key that the explained launch does not set itself. Scoped planning uses the environment `explain` runs in plus the launch overrides, not the target pane's environment, so a different home, XDG, provider-home, or multiplexer variable can change the planned view.

### Register a third-party kind

`rimz agents register` scaffolds a machine-tier agent plugin, and `rimz agents check` validates one:

```sh
rimz agents register mybot                       # scaffold ~/.rimz/agents.d/mybot
rimz agents register --check                     # validate every configured plugin, creating nothing
rimz agents check mybot --replay events.jsonl    # validate one plugin and replay canonical envelopes
rimz agents check mybot --spend-file session.jsonl   # also run the spend probe on a transcript
```

The scaffold holds the manifest, a setup guide, the canonical forwarding shim, and stub probes. Kinds must differ from built-ins and existing plugins; `fallback` is reserved for prompt-cache configuration and refuses without creating a scaffold. A valid plugin kind works anywhere a built-in kind does: inline layouts, profiles, teams, coverage, messaging (requiring `turn_start` in `emits`, plus `turn_end` to park messages), and supervised runs (requiring `[launch]` and `session_start`, `turn_start`, and `turn_end` in `emits`). The [agent plugin reference](../agent-plugins.md) defines the bundle and wire contracts.

## List and manage agents

```sh
rimz agents list                         # root-agent cards, current channel
rimz agents list '#auth-refresh'         # one lane's cards
rimz agents list --all                   # every channel in the room
rimz agents list --filter 'parent=*,none' -q # roots and launched children, one address each
rimz agents show swift-otter --capture   # full report plus the pane's visible text
rimz agents logs swift-otter -f          # follow the transcript
rimz agents history swift-otter -n 10    # per-turn tokens, cost, and outcome
rimz agents attribution --md             # lane credit for a pull request
rimz agents top --once --all             # one resource-ranked table of the room
rimz agents focus @claude-2#cli-docs     # jump to the pane
rimz agents mark @coder alert "Review the result" # raise a card alert
rimz agents fork @coder --name twin      # branch a conversation into a new agent
rimz agents wait otter fox --any         # race two agents; print the first finisher
rimz agents stop @claude --all           # stop every matching Claude in scope
rimz agents stop @coder --when-idle      # stop it once it has rested 3m with nothing owed
rimz agents restart @claude-2#cli-docs   # stop the provider and resume the session in the same pane
rimz agents compact @coder               # compact context at the next turn boundary
rimz agents tune @coder keep-warm off    # release this session's idle cache hold
```

| Verb | Acts on | Does |
| --- | --- | --- |
| `list` (aliases `ls`, `ps`) | the current channel; a scope; `--all` for the room; `--filter` narrows | attention-ordered agent cards |
| `show` (alias `inspect`) | one agent, live or stopped | full report: activity, context, placement, run, messages, transcript tail |
| `logs` | one agent | transcript tail; `-f` follows |
| `history` | one agent, live or stopped | per-turn duration, tokens, cost, and outcome |
| `attribution` | the current lane; a scope; `--all` for the room | agent, model, time, token, and cost credit |
| `top` | live agents in the current channel; `-w` or `--all` | resource-ranked table |
| `focus` | one agent | jumps to its pane |
| `fork` | one root agent, live or stopped | opens a copy of its conversation as a new agent |
| `wait` | one or more runs or agents; a [selection](#act-on-a-selection) | blocks until all finish, except the launcher's join on runs that report to it, which returns at once; `--any` returns on the first |
| `refresh` | one agent, the channel, or `--all`; a [selection](#act-on-a-selection) | re-reads card context now |
| `stop` | one run or agent; `--all` for every match; a [selection](#act-on-a-selection) | cancels the run or closes the pane |
| `restart` | one live agent; `--all` for every match; a [selection](#act-on-a-selection) | stops its provider and resumes its session in the same pane |
| `compact` | one agent with a bound pane | sends its native compaction command, with the brief for its seat, at a turn boundary, or with `--hard` now, ending a busy agent's turn |
| `tune` | one agent | reports, overrides, or resets keep-warm, idle-compaction, smart-compaction, and budget |
| `mark` | live agent cards, `@all`, or `#channel`; optionally `--worktree NAME`; a [selection](#act-on-a-selection) | marks read, unread, or alert |

`list`, `show`, `logs`, `history`, `attribution`, `top`, `focus`, `wait`, and `refresh` change no agent. `fork` starts a new agent and leaves its source untouched; `stop`, `restart`, `compact`, and `tune` act on the agent. [Resume a lane by place](#resume-a-lane-by-place) covers `resume`.

#### `tune`

`rimz agents tune <AGENT> [SETTING] [VALUE] [--no-continue] [--json]` reports or changes one session's settings without editing configuration. Omit `SETTING` to report all four; give only a setting to report it; add a value to change it and print the resulting report. `reset` restores the configured resolution. Resetting a key with no override succeeds without recording another change.

| `SETTING` | Values |
| --- | --- |
| `keep-warm` | `off` or a duration such as `2h`. No `{max, while}` form. The override replaces the complete configured rule, including its `while` condition. |
| `idle-compact` | `off` or a positive token floor such as `120k`. |
| `smart-compact` | `off`, a token threshold such as `200k`, or a percentage such as `70%`. An explicit `rimz message --smart-compact` still wins for that message. |
| `budget` | `AMOUNT`, `AMOUNT/day`, `+AMOUNT`, `off`/`clear`, or `reset`. See [Cap one agent](./budget.md#cap-one-agent) for park lifting and `--no-continue`, which is accepted only with this setting. |

```sh
rimz agents tune @coder
rimz agents tune @coder keep-warm off
rimz agents tune @coder idle-compact 120k
rimz agents tune @coder smart-compact 70%
rimz agents tune @coder keep-warm reset
rimz agents tune @coder budget +5
```

Each compaction or keep-warm line names its effective value and source (`config` or `override`); an override also shows the configured value it replaces and `by @handle` when an agent set it. The actor is absent when run from a shell. Changes are recorded with their actor and timestamp. A configured keep-warm line shows its declared maximum and `while` clause, not the current cache or board verdict. The card's keep-warm clock updates on the next refresh pass.

The three overrides last across same-session restart, resume, room rebirth, and a same-process `/clear`, but not a fresh session, molt, or fork. They replace the role, team, profile chain, and harness default, including on a pane-backed `rimz subagents` child. Setting or resetting any key refuses ended sessions and provider-native subagents; reports never refuse on that basis. Use the exact session id to select either; their reports retain that stable address and omit budget write hints. Budget retains its separate ledger lifetime.

Keep-warm still requires the configured minimum cache TTL. Turning it off ends an idle hold, not the pings serving an agent sleeping on a wait. Launch-only choices stay fixed: tuning keep-warm does not change Pi's long cache retention. Tuning idle-compaction on a Claude session launched without a floor leaves Claude's native idle compaction running beside RimZ's; tuning it off on a session launched with a floor leaves neither running. Existing pacing is retained, and queued messages keep their enqueue-time smart-compaction threshold.

With `--json`, one folded setting reports `{agent, setting, value, source, configured, set_by?, set_at?}`. Values are canonical strings (`2h`, `off`, `120k`, `70%`); `configured` is null when nothing resolves. `set_at` is present only for an override, and `set_by` only when an agent set it. The budget report keeps [its own shape](./budget.md#cap-one-agent). Reporting all settings yields `{agent, settings: [...], budget: {...}}`: three setting objects and one budget object, each without its repeated `agent` field.

#### `mark`

```sh
rimz agents mark @coder read
rimz agents mark @all unread --worktree feature
rimz agents mark '#review' alert "Check the result"
```

`read` writes a read receipt without focusing and clears any alert that receipt reaches. It is refused from an agent caller with exit `1`: read means a person looked; agents can use `unread` or `alert` instead. `unread` opens a new unread episode without deleting the receipt or restoring an alert already read. Neither mark answers a raised question. Reading through `agents show` or `logs` does not write a receipt.

`alert TEXT` raises `!` with that text until the card is read, except that native Waiting wins. An alert can cover a running card and opens a new notification episode when displayed, even on an already-unread card. TEXT is required (exit `2`); put `--` after all flags before text starting with `-`. New alerts replace earlier ones. Every successful mark appends a `card.marked` audit event for each target, attributed to the calling agent or unattributed for a user shell.

`rimz agents mark --filter QUERY <MARK> [TEXT]` and `rimz agents mark - <MARK> [TEXT]` mark a [selection](#act-on-a-selection); under `--filter` the command takes no target. Every form marks each target in turn and prints `marked <mark> <address>` for it. A target that is closed or unregistered prints `error <address>: marks require a live registered agent card` and is skipped; any failure exits `1`.

#### `list`

`rimz agents list [SCOPE] [--filter QUERY]... [-q]` prints the room's pane-backed root agents as cards, scoped to the current channel; a [filter](#filter-the-list) can select launched children and closed sessions too, in the same columns. Groups holding asks or failures lead by urgency, then the main checkout. Other groups put unlanded work before landed work, then sort by newest agent launch within each set, [as in the sidebar](../../guide/sidebar.md#how-the-column-is-ordered), without a fold partition. Landed facts come from the published sidebar snapshot. Cards within each group keep their attention order, without the sidebar's cohort blocks or workflow-owner section. `SCOPE` (`#channel`, worktree, branch, or directory name) or `-w, --worktree` selects one lane, and `--all` covers every channel; the three conflict. Listing needs the verb: bare `rimz agents` and `rimz agents '#auth'` refuse with exit 2 and print the `list` command that would run, carrying over `--all`, `--json`, `-w NAME`, and the scope; bare `rimz agents` follows it with the [orientation](#agent-control-cli). It needs a live room: enter one with `rimz start` or `rimz attach`. When nothing live matches, `list` says why instead of printing an empty table: a named scope that is no lane at all (by the rule [`resume`](#resume-a-lane-by-place) uses) fails with exit 1 and `no lane '#x' in this workspace; lanes: …`, naming up to eight known lanes freshest first, while a real lane with no live agent, including the current channel, prints `no live agents in '#x'; reopen closed ones with rimz agents resume '#x'`, and `--all` prints `no live agents in this room`, both with exit 0. With `--json` an unknown lane prints only the error, and an empty one prints `{"schema": 2, "agents": []}`. A [filter](#filter-the-list) that matches nothing prints `no agent in '#<lane>' matches the filter`, or `no agent in this room matches the filter`, with no resume command, since an empty match says nothing about closed sessions; `-q` prints nothing.

```console
$ rimz agents list
2 agents · 1 lane · 1 needs you · 1 running · #auth-refresh

needs you
  @planner (@stable-haven)  waiting  2m  which rotation strategy should we use?

HANDLE    NAME           PROFILE  AGENT   STATUS   MODEL         CTX  TOKENS  AGE

⑂ auth-refresh · forge team
@planner  @stable-haven  planner  claude  waiting  Opus 5@high   42%     84k   2m
  which rotation strategy should we use?

@coder    @round-binder  coder    codex   running  GPT 5.5@high  33%     84k   0s
  wire up the refresh-token path
```

The summary counts agents, lanes, and states in the selected scope. Zero state counts are omitted; waiting (including a parent whose current child of either origin waits), failed (including a parent lifted by a provider-native child's failure), and paused cards count as `needs you`, using the sidebar's rule. Everything except attention, running, or sleeping counts as `at rest`. A closed session's row (`live=no`) counts as `at rest` whatever its status, since nothing can be answered in a closed pane. The `needs you` block lists paste-ready addresses, each followed by its name when the two differ (`@planner (@stable-haven)`), then status, age, and ask summaries, waiting-subagent labels, the no-request label, or pause/failure reasons, oldest first. Age is the open ask's age while awaiting input on its own ask, otherwise time since the card's last activity.

Cards group by place and channel, using the sidebar's rule. `⑂` marks a checkout group and every named lane, which groups at its lane's checkout; a foreign checkout's own lane groups by its home path, listed or not. A record that carries no lane groups by its folder. A non-repo room's root has a bare `root` label. A checkout group's header names its lane, then `· <branch>` when the checkout's branch differs from that label, the sidebar's last-known branch or else the one its agents reported. On the root lane (`root`), when a branch is shown beside it, `⑂` and `<branch>` take the header style while `root ·` takes the header's tone without bold; with no branch shown, `⑂ root` (or plain-directory `root`) keeps the header style. An agent's git root outside this project and its listed worktrees adds a `· <repo folder>` chip unless that repeats the label, and labels that collide add the sidebar's qualifier, the shortest path suffix that tells the checkouts apart (`· a/dotfiles`); an agent with no known place or channel collects under `external`. When the displayed label is not a selector for the group, the header adds `· #<channel>`. A header adds `· <team> team` for a shared team and the lane's pull-request number and CI glyph when one is known. Glyphs follow the configured theme glyph set.

| Column | Shows |
| --- | --- |
| `HANDLE` | An address you can paste from your current channel: a bare role, name, profile, or kind when it resolves uniquely, otherwise qualified with `#channel` (or a session or pane id when needed). Uniqueness is checked against the room, not just the printed rows. The JSON `handle` in `list` and `show` carries the same address. |
| `NAME` | The agent's name written as an address (`@round-binder`) when it differs from the handle, or a faint `-` when it does not. It names the same agent the `HANDLE` does; the JSON `name` carries it without the `@`. The column prints at every width: a table wider than the terminal clips its trailing columns. |
| `PROFILE` | The launch profile, or a faint `-` when absent. |
| `AGENT` | The provider kind, such as `claude` or `codex`; a named account includes its name, such as `claude@work`. |
| `STATUS` | The card status (below). |
| `MODEL` | The shared model display name (series, then line name, then version, then the rest, as `GPT 5.1 Codex Max` or `GPT Sol 6.1`) and effort, as `model@effort`, hiding the agent's home series in human tables and `show` headers when the model leads with one of its provider's line names (`Opus 4.8` on Claude, `Sol 6.1` on Codex), while keeping the series in JSON `label`; a recorded context-window qualifier appears as `[1M]`. Fast mode adds a bold amber bolt after the label (`ϟ`, or the configured `card.fast` glyph). The `show` header uses the same suffix. |
| `CTX` | Context-window fill. |
| `TOKENS` | Tokens currently occupying the context window, not cumulative spend. Integer counts use `k`, `M`, and `B`. |
| `AGE` | Time since the agent's last cache request while it rests, keepalive pings included, or since the later of its own activity and that request while it works or asks; child activity is excluded, matching the sidebar. A rowless child shows time since its real activity. |

Under each row, the sidebar's description rule chooses the error reason, first working wait while working through a wait or first sleeping wait while sleeping, or activity, with `-` when none is known. It wraps to at most three indented lines, ending in an ellipsis when cut. A running parent whose own turn is idle adds `· on N subagents (@x, @y)` for its current running children.

| Status | Meaning |
| --- | --- |
| `running` | A turn, in-flight wait (a `rimz shell` command, an unfinished team, or a working child), or listed background shell or script is in progress. |
| `waiting` | The agent is waiting on you: its own question, permission prompt, diff review, or plan approval, or one of its current subagents is waiting on you. |
| `idle` | At rest, including after an interrupted turn. |
| `success` | The last turn completed. |
| `failed` | The last turn failed, a live launched child's provider park can no longer resume, or the agent rests on a model its provider refuses on its account. |
| `paused` | Parked by a provider limit, overload, or budget cap, or by a live launched child with a provider park. |
| `sleeping` | At rest on a timer, a one-shot signal, or a condition (a `rimz watch`), including through a child's wait. Standing subscriptions do not count, and running, waiting, failed, or paused take precedence. |

The status is derived for display. Codex launched in `auto` or `auto-approve` mode shows `running` with no blocking ask during its first 60 seconds of automatic permission review, then `waiting` if the ask is still open; a rollout-proven finish of the asking Code Mode cell closes the ask and keeps `running`; questions and plan approvals remain immediate ([limits](../../internals/agents/adapter_codex.md#asks-and-answers)). [`rimz message --when`](./message.md) matches the raw lifecycle statuses (`running`, `waiting`, `idle`, `success`, `failed`) and never `paused` or `sleeping`, except that an in-review or asking-cell-settled permission matches `running`. An unsettled permission's `waiting` dwell starts at the 60-second visibility instant. Hibernation does not change the displayed status. `show` adds the turn phase and, whenever a hibernation record exists, `hibernating since <t>, <bytes> reclaimed` with cumulative bytes for the stretch, then `wake failed: <reason>` after a refused wake and, while the next automatic try is ahead, `next try in <time> if its pane has focus or a message waits`.

##### Filter the list

`--filter QUERY` narrows the listed rows, and `-q, --quiet` prints one address per row and nothing else. Each `-q` address is the shortest that resolves back to that one agent through the resolver the agent commands use, a closed session included. One exception: a closed session that ended before it registered, whose name a live agent now answers to, prints `@<id>` with its provisional `launch_…` id, which names no agent, so an agent command misses it rather than acting on the live one. `-q` conflicts with `--json`. Every agent with an address can be a row: a pane-backed root (team seats included), a launched child, and a closed session from the audit record. A provider-native child has no row.

```sh
rimz agents list --filter 'status=waiting,failed'      # attention only
rimz agents list --filter 'parent=*'                   # launched children, no roots
rimz agents list --filter 'parent=@coder' -q           # @coder's children, one address each
rimz agents list --filter 'launcher=@me'               # what the calling agent launched, any lane
rimz agents list --all --filter 'live=no'              # closed sessions in the room
rimz agents list --filter 'lane=*' --filter 'ctx>=80%' # the room's nearly full contexts
rimz agents list --filter help                         # the field table
```

A query is terms separated by spaces, each `<field><op><value>[,<value>...]`. Repeated `--filter` flags and the terms of one query all must match. Under `=` a term matches when any of its values does; under `!=` when none does. `>`, `>=`, `<`, and `<=` take one value and only the ordered fields. Field names and enum values are case-insensitive. Quote a value holding a space, comma, or quote as a JSON string (`name="my agent"`). `none` matches a missing value and `*` any present one, so `error=none` and `error!=rate-limit` both match a row with no error, and `ctx>50%` never matches a row with no context reading. A text value takes `*` as a wildcard anywhere in it. `=` and `!=` on `age`, `ctx`, `tokens`, and `cost` compare the exact value, not the unit the table prints, so `age=5m` matches only a row idle exactly 300 seconds; a range (`age>=5m age<6m`) matches what the table shows. `--filter help` prints the field table below and exits 0.

Without a filter, `list` shows live, top-level agents in its scope. A term naming `live` replaces the `live=yes` default, one naming `parent` replaces the top-level default (`parent=none`), and one naming `lane` replaces the current-lane default, so `lane=*` covers the room. A term naming `launcher` replaces both the top-level and the current-lane defaults, since what an agent launched includes its children and can sit in any lane; `live=yes` still holds. In `parent` and `launcher`, `@me` (or `me`) names the agent running the command, so an agent stops everything it launched directly with `rimz agents stop --filter launcher=@me --all`; outside an agent pane `@me` refuses as it does as an address. An explicit scope (`SCOPE`, `-w`, `--all`) applies first, and a filter never widens it. Closed sessions are read only when a `live` term can match `no`; a failed audit read fails the command.

| Field | Type | Holds |
| --- | --- | --- |
| `name` | text | The agent's name. |
| `handle` | text | The `HANDLE` address or the agent's name; a leading `@` is optional, and a value without `#lane` ignores the address's lane. |
| `profile` | text | The launch profile. |
| `kind` | text | The provider kind. |
| `account` | text | The named login, or `default`. |
| `model` | text | The model id. |
| `effort` | text | The reasoning effort: the agent's latest status-line or session reading, else the effort its launch or hooks recorded. |
| `lane` | address | The agent's lane, matched by the rule `SCOPE` uses; a value with `*` compares the lane label. |
| `team` | address | The team name, optionally `team#lane`. |
| `role` | text | The team role. |
| `parent` | address | The launching agent's address; a value without `*` resolves as an address and must name the parent. |
| `launcher` | address | The address of the agent that launched this one: the parent of a `rimz subagents` child, or the agent that started a peer or a team seat. A value without `*` resolves as an address and must name that agent, matched by its launch, so a molted launcher keeps its rows. An agent a loop task fired has none. |
| `status` | enum | The `STATUS` column: `running`, `waiting`, `idle`, `success`, `failed`, `paused`, `sleeping`. |
| `error` | enum | The turn error class: `rate-limit`, `spend-limit`, `overloaded`, `not-entitled`, `failed`, `unknown`, or `none`. It is independent of `status`: a child parked on a rate limit keeps `rate-limit` once it shows `failed`, and a budget park is `paused` with `error=none`. |
| `live` | enum | `yes` while the agent has a live pane, `no` for an ended or closed session. |
| `age` | duration | The `AGE` column, as `30s`, `5m`, `1h`, or `2d`. |
| `ctx` | percent | The `CTX` column, as `80` or `80%`. |
| `tokens` | size | The `TOKENS` column, as `500`, `100k`, `2M`, or `1B`. |
| `cost` | dollars | The card's cost, as `1.50` or `$1.50`. A root's cost includes its pane-backed children. A launched child has no card of its own, so its `cost` is `none` and a sum of `cost` across rows counts its spend once, inside its parent's. |

A malformed query refuses with exit 2 and names the term: an empty filter, a term with no operator or no field, an empty value (`name=a,`), an unterminated quote, an unknown field (with the nearest name), an enum value outside its set (with the valid values), an ordering operator on an unordered field, a value that does not parse as its field's type, or more than one value under a comparison.

```console
$ rimz agents list --filter stauts=idle
error: filter term `stauts=idle`: unknown field `stauts`; did you mean `status`?
```

`--json` emits `{"schema":2,"agents":[...]}`, one entry per listed row. Each entry carries the field table's 19 keys, with `null` for a missing value, beside the card the table renders, not the store's provider-shaped record. `age` is whole seconds, `ctx` a whole percent, `tokens` a count, and `cost` dollars. A launched child is its own entry with `parent` set. `login`, `checkout`, `add_dirs`, `untrusted_checkout`, `end_reason`, `idle_stop`, `hibernation`, `middleware`, `labels`, and `model_detail.tier` are omitted when unset; every other key is always present: an unknown scalar or object is `null`, a count is `0`, and a collection is empty.

| Field | Contents |
| --- | --- |
| `id`, `kind`, `handle`, `name`, `name_explicit`, `profile`, `role`, `team`, `mode` | Identity. |
| `login` | The agent's recorded named account as `kind@name`, such as `claude@work`; omitted for the default account. Switching the room default does not change this field for an existing agent. |
| `checkout`, `add_dirs`, `untrusted_checkout` | An [empty-dir](#channel-worktree-and-placement) agent's original checkout; the host directories granted at launch and carried on every relaunch; and `true` when the checkout had no folder-trust decision at launch, so empty-dir placement displaced it. |
| `me` | `true` on at most one entry: the caller. RimZ matches `TMUX_PANE` or `ZELLIJ_PANE_ID` to the pane binding first, then the `RIMZ_AGENT_KIND`, `RIMZ_AGENT_NAME`, `RIMZ_AGENT_PROFILE`, and `RIMZ_AGENT_ROLE` launch identity. Outside an agent pane every entry is `false`. |
| `status`, `phase`, `turn_error`, `ask`, `unread`, `attention_score`, `description` | Projected activity. `turn_error` and `ask` describe the agent's own turn; `turn_error` remains `null` when only a child's park pauses or fails the parent card, and `ask` remains `null` when only a waiting subagent turns the parent card to `waiting`. |
| `end_reason` | Provider-reported session end reason (`user_exit`, `cleared`, `logout`, `shutdown`, or `deleted`); omitted when unset. |
| `pending_waits` | Pending wakes, each with its name, trigger, optional arm timestamp, and `class`: `working`, `sleeping`, or `inert` (a settled report or no in-flight target). Launched child and peer waits precede team and catalog waits, with one entry per awaited agent (its open turn, else its latest settled unreported turn). Catalog trigger kinds include `check` with `command` and `file` with `path` and `grep`, alongside timers, PIDs, commands, signals, and conditions. Catalog timers come first by due time, then watches and signals; names break ties. |
| `idle_stop` | The pending [`stop --when-idle`](#stop) request: `after_secs`, `requested_at`, `requested_by` (the asking agent's handle, omitted from a user shell), and `due_at` while the agent is resting and its clock runs. Omitted when none is pending. |
| `hibernation` | `since`, cumulative `reclaimed_bytes`, nullable `wake_error` (why the last wake was refused), and nullable `next_wake_at` (when focus or a waiting message may next try again; it can lie in the past); present whenever a hibernation record exists, regardless of displayed status. |
| `launch_warnings` | Warnings the launch wrapper printed for the current launch, in print order, followed by any OpenCode model-pick notice; empty after a clean launch. |
| `background_shells` | Background shells the session is running, each with its `id`, optional `command` and `description`, and `started_at`: for Antigravity, the time of the transcript step that backgrounded the command; for Claude and Grok, when RimZ first saw the shell. Claude, Antigravity, and Grok report them; other agents leave the list empty. |
| `model_detail` | `id`, `effort`, `fast` (always a boolean), and the glyph-free rendered `label`. Tier-routed agents also carry `tier`: the launch stamp with `tier`, chosen `model`, optional `used_tier`, and nonempty `skipped` (usage reasons) and `unbuildable` (`model`, full `error`) lists. The stamp is omitted for an unstamped agent. |
| `middleware` | Present when [launch middleware](../middleware.md#launch-stamp) changed at least one request field or attached a note on the evaluation that produced this launch, omitted otherwise. Holds optional nonempty `changes` (each `{ field, before, after }` using camelCase request wire names, with `null` when absent before or after) and optional nonempty `notes` (`string[]`). |
| `labels` | Sorted string array of durable [launch middleware labels](../middleware.md#labels) attached to the seat, omitted when empty. |
| `context` | `fill_pct`, `used_tokens`, `window`, `capacity`, `severity`, `compactions` (completed), and `compacting` (in progress). `capacity` is the label's published size, falling back to the usable `window`, and is present whenever `window` is. `severity` follows the configured context-meter scale; `fill_pct`, `used_tokens`, and `window` remain usable-window-based. |
| `stats` | The token split (`total_tokens`, `fresh_input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `output_tokens`); `cost_usd` (the live session plus the pane-backed children it launched); `active_secs`, RimZ's estimate of active time across the seat's sessions and the pane-backed children it launched, matching `agents show`; `tool_calls`, a map of tool name to count (calls a Claude REPL script makes internally are sampled at most once per class per second, while calls the model makes directly are counted individually); and `tool_repeat`, the open run of identical direct tool calls. |
| `timeline` | UTC timestamps: `registered_at`, `turn_started_at`, `last_activity` (real activity), `last_seen` (liveness), and `idle_since` (the displayed `AGE` origin, always present). |
| `placement` | `channel`, `worktree`, `branch`, `pane`, and `pr`. A `pr` has `number`, `state` (`open`, `closed`, or `merged`), and `ci` (`pending`, `passing`, or `failing`). |
| `budget` | `cap` (the effective cap), `spent_usd`, `parked`, and the `park` label. Inspect or change the cap with [`tune … budget`](#tune). |
| `sub_agents` | `show --json` only (a launched child is its own `list` entry): nested children, each with `id`, `name`, `status`, `phase`, `model`, optional `tokens`, and `elapsed_secs`. Each child's `status` is its displayed status, including `paused` for a live launched child parked on a provider limit or overload, or `failed` once that park can no longer resume (see [parent-card precedence](../../guide/sidebar.md#the-agent-card)); `phase` carries `reasoning` or `acting` while running, `parked` when pending background work outlived a clean turn end (beside `running`, `success`, or `sleeping`), and `idle` otherwise. Optional `tokens` is `{"window": N}` for current context occupancy or `{"total": N}` for whole-run consumption; absent when neither is known. |

##### Act on a selection

`stop`, `restart`, `mark`, `refresh`, `wait`, and [`message`](./message.md#targets-and-fan-out) select their targets the way `list` does. `--filter QUERY` takes the same query, defaults, and scope as `list --filter`, and a lone `-` in place of the reference reads one address per line from stdin, skipping blank lines and repeats of an earlier line, so the lines `list --filter QUERY -q` prints select the same agents. A command takes its targets one way: references, `--filter`, or `-`; mixing them refuses with exit 2. `--filter help` prints the field table and exits 0, outside a room too. A filter that matches nothing prints the same `matches the filter` line as `list` on stderr, an empty stdin prints `no agent address on stdin`, and both exit 0 with nothing done.

```sh
rimz agents list --filter 'status=idle ctx>=80%' -q | rimz agents stop - --all
rimz agents mark --filter 'parent=@coder' unread
rimz agents wait --filter 'parent=@coder' --all
```

More than one selected agent needs `--all`. Without it the command refuses with exit 2, lists the selected addresses, and prints the command again with `--all` added:

```text
error: 3 agents selected; stop acts on more than one only with --all:
  @seat-kin
  @seat-parent
  @seat-peer
  or stop every match: rimz agents stop --filter 'parent=*,none' --all
```

`refresh` never asks: a selection refreshes every agent in it, and `refresh --all --filter QUERY` reads the query over the whole room instead of the current lane.

Each command reads every selected agent again just before it acts on it. An address that now names another agent than the one selected, or an agent that has ended, prints `error <address>: <reason>` and is skipped; the rest still run. The command prints one receipt line per agent and exits `1` when any failed. A `restart` receipt starts with the selected address: `@seat-parent: restarted @seat-parent fresh — no recorded conversation`. `wait` waits on the selected addresses as on references typed in that order.

#### `show` / `inspect`

`rimz agents show <REF>` leads with identity, state, and the shared card description, followed by Run, Messages, Started, Recent transcript, Context, and Identity. Optional sections appear only when present; Capture is last with `--capture`. It works for live agents and for stopped ones still in the audit record. To see what an agent would launch or restart with, use [`explain`](#explain-a-launch).

Started lists what an agent started that is still alive, grouped by what a [`stop --when-idle`](#stop) would do to each. `would hold a stop` holds a booked stop: an open question, a budget park, a pending wait, a background shell, a running provider-native subagent while its parent's turn runs, a last turn that failed or paused (`turn`, with its error class as the fact), a launched subagent, reporting agent, or reporting team still working or owed a report, a workflow run it started that has not yet sent it its report (one started with `--detach` owes none), an owed call answer (`answer`, with its deadline as `due`), a message for the agent or a supervised run bound to it that has not ended, a working descendant, and, for a team seat, its board until `Done`. `close with it` lists the live `rimz subagents` descendants a stop closes. `outlive it` lists the peers it launched and theirs (not their own subagents), reached through peers that have ended too, the teams they launched, the loop tasks, live launches, and loop-fired workflow runs whose booking chain names it, and the live workflow runs it started that are not listed above (one started with `--detach`, or any run of an ended agent). A run of a listed task shows as a fact on the task's row; any other run is a `workflow` row of its own. Each row is `kind`, name, state, facts, and the command that ends it from your seat, when one does: `rimz agents stop`, `rimz teams stop` (a cohort with a lane), `rimz message cancel` while the message is open (RimZ's own messages share one counted row with no command), `rimz loop remove`, `rimz workflow cancel` while the run has not ended, and, only when you are the agent, as `@me` resolves from your seat, `rimz shell cancel` for a shell and `rimz watch cancel` for a timer, signal, or condition wait. A wait on a launched agent, team, or workflow run that Started cannot list as that agent, team, or run carries no command. A command carries `--root <room>` when your seat resolves another room. A row reached through another agent names the path (`@first › @second`). An agent with nothing started, or held only by its own running turn, shows no section. For an ended agent, Started lists only `outlive it`, and nothing when that group is empty. When the read fails, `warning: what it started could not be read: <error>` goes to stderr and the card prints without the section, its exit code unchanged. The `idle_stop` row adds `held by <kind> <name>` and `and N more` while something holds it. `show --json` carries the same rows under `started` (`holding`, `closing`, `outliving`, each row with `kind`, `name`, `status`, and optional `since`, `due`, `detail`, and `command`), omitted when there are none.

The identity line's model names its launch tier when stamped. If routing moved it, the model also lists every passed entry and its reason, including full build errors. The same stamp appears under `model.tier` in `show --json` and `model_detail.tier` in `list --json`.

The state line shows the phase and `last request` age, using the same origin as `list`'s `AGE`, plus the turn duration while running. Waiting cards include the ask summary and the next supported answer command, or `rimz agents focus` for a pane-only prompt, even when no ask was recorded. A live Run shows its elapsed duration without an exit code; a terminal one shows its result, exit code, and completed duration.

```console
$ rimz agents show @coder
@coder  codex · coder · GPT 5.5@high
running (acting) · turn 2m · last request 0s ago
wire up the refresh-token path

Run
  run_01a135a0ce647155bc4c9cb30ac37447 · running 2m · for @planner
  prompt: wire up the refresh-token path

Context
  33% of 272k · 84k in window · 3M spent (2M cache read) · $0.8700 · 12m active
  compactions: 0
  tools:       12 · Bash 9, Read 3
  budget:      -

Identity
  session:    01JQZ8L4M2P9RT
  registered: 2026-11-08T15:10:02Z
  role:       coder
  team:       forge
  name:       round-binder
  channel:    auth-refresh
  worktree:   /home/you/code/query-engine-auth-refresh
  pr:         #91 open · ci passing
  pane:       tmux:%14

```

The Identity section always has `session`, `channel`, `worktree`, `pr`, and `pane` (`-` when unknown), and adds `registered` (UTC), `role`, `team`, `name` (the explicit or pet name), and `labels` (sorted, JSON-quoted, comma-separated) when recorded. It includes an `account` line for a named account, as `kind@name`; the default account has no account line. It includes `launch_warnings` when the current launch printed warnings, one per line. A clean relaunch clears the entry; the warnings still print to stderr at launch. When requested and running effort are both known and differ, an `effort` row reads, for example, `running max, requested xhigh`. This text-only notice leaves the launch request and JSON unchanged.

Context labels window occupancy separately from lifetime tokens spent, cache reads, cost, and active time. The `of` size is the published capacity, not necessarily the usable window that fill measures: the example uses a 258,400-token usable window and Codex's inferred 272,000-token raw capacity. Lifetime figures cover the agent's seat for its whole life: every resumed session plus the pane-backed children it launched. Addressing a child directly reports that child alone. Context fill, window, and tool activity describe the current session. An open run of identical tool calls appears once it reaches the configured warning threshold, as `Bash ×23, 4m`.

The Messages section lists your messages and agents' attributed messages. When it hides system messages, a faint line gives their count and the command that lists them, `rimz message list --all --system <address>`. `--all` resolves the address without your lane, so the line names the agent as a reader with no lane does: `'@coder#docs'` when another lane holds a `@coder` too.

When the agent's temp directory exists, `show` prints its host path (`tmp:`) and notes that scoped panes see it at `/tmp`. A subagent's line names its parent's directory, which the two share. The directory survives a restart or molt, resumed or fresh, since both keep the handle; its lifecycle is in [sandbox.md → Temp units](../../internals/sandbox.md#temp-units).

| Flag | Effect |
| --- | --- |
| `--capture` | Append a Capture section framing the visible area of the pane the room's pane listing shows hosting the agent, with the pane id in the top border. An agent no listed pane hosts is an error (`agent <name> has no bound pane`), a stopped agent whose old pane is still open included. |
| `--ansi` | Keep colors inside the capture frame. |
| `--json` | Emit the report: the [`list` entry](#list) under `agent`, plus `stale`, the full `ask`, `run`, `messages` (the same filtered list, without the hidden count), `capture`, and `tmp_dir` when they apply. A stopped agent keeps the same entry shape, including `login` for a named account, with live-only fields such as context severity `null`. Active time includes its seat and launched children while their records are retained; it is `null` only when none remain. A child addressed directly reports its own seat alone. |

#### `logs`

Read messages to and from one agent, including `@me` from an agent's own pane. For its live screen instead, use `rimz agents show --capture`.

A live agent with no messages exits 0 and prints `@handle has no messages yet (launched 37s ago, no turn opened)` on stderr. The age uses its recorded launch time, and `no turn opened` disappears once a turn has opened. Without a recorded launch time, it prints only `@handle has no messages yet`. The handle includes its channel when needed.

`rimz agents logs <TARGET>` shows the same view as [`rimz transcript <agent>`](./transcript.md). It resolves live agents first and historical sessions only after a live miss, retrying across channels for a bare handle when no running agent matched in any channel; live ambiguity offers runnable commands, while historical ambiguity lists addresses to retype rather than choosing a session. Like `transcript`, it requires an existing room and refuses outside one with `no room at <root>: run \`rimz start\` there, or pass --root <room>`. One-agent human output shows every entry for that agent, rendering RimZ-authored prompts, waits, and reports with the `rimz` chip and threading their turn output beneath them; `#<channel>` and `@all` targets hide RimZ traffic in human output as `transcript` does, and `--json` keeps every entry in every scope. Unlike `transcript`, `logs` prints no prior-session note and has no `-w` or `--flat` flag.

| Flag | Effect |
| --- | --- |
| `-n, --tail <N>` (alias `--last`) | Keep the last `N` entries; a thread keeps its opening message. |
| `-f, --follow` | Follow the view as [`rimz transcript -f`](./transcript.md#flags) does, staying with the resolved agent across resume, restart, and molt ([one-agent follow](./transcript.md#one-agent)). Conflicts with `--all`. |
| `--all` | Read all retained history, including earlier sessions, rather than the default last 30 days. When older weekly files were skipped, human output hints at the `--all` command, even for an empty scope. |
| `--json` | Emit `{"entries": [...]}` with the [transcript entry fields](./transcript.md#json-output) and no `channel`, `focus`, or `archived_count`. Adds `older_omitted: true` when older weekly files were skipped; absent otherwise. With `--follow`, one entry per line. |

#### `history`

`rimz agents history <REF>` splits the session's provider transcript into turns, one per user message, and assigns each API response to its turn.

```console
$ rimz agents history @coder -n 3
START    DUR     FRESH     COST  OUTCOME  FROM          PROMPT
15:12     8m  ↘4k ↗510  $0.4210  done     user          implement refresh-token rotation
15:21  1s–3s  ↘300 ↗30  $0.0030  done     keepalive ×3  over 10m · Cache keepalive, no action needed.
15:44    12s   ↘320 ↗0  $0.0310  open     wait          run the focused integration tests
5 turns · 5k fresh + 48k cached tokens · $0.4550
```

`FRESH` shows fresh input and output. The footer counts the turns inside the shown rows and separates their fresh token sum from cached tokens (cache reads plus writes). `OUTCOME` is best-effort: `done` means an assistant reply was observed, `open` is the final turn of a running, waiting, or paused session that has not ended and whose process is not known to be dead, and `-` means the outcome is unknown, not an interruption. `FROM` shows the envelope sender for agent messages and reports; `keepalive`, `deadline`, `wait`, `signal`, `stage`, `restarted` (a subagent restarted with its run open), `stalled` (a silent subagent), `nudge` (a stalled-team nudge), `undelivered`, or `queued` for those notices; the sender (`@rimz`) for an unknown notice; and, for plain text, the sender that RimZ's own transcript recorded for the prompt that opened the turn: `rimz` for text RimZ typed (a continue, the smart-compaction reminder), `user` for the person's own words, or the handle of the agent that sent it (a peer's launch prompt). Plain text shows `-` when no transcript entry of that agent carries the same text (whitespace aside, RimZ's own reminder blocks peeled) from ten seconds before the turn's start to five minutes after it. Each entry labels one turn at most, and turns of the same text take their entries in order. A bare batch of pasted messages shows the sender of its first message. `PROMPT` shows the envelope body; a batched delivery, which can mix senders and message types, shows its first section. Adjacent keepalive-only turns with the same outcome fold into one human row: `keepalive ×N`, the first start, the duration range, summed tokens and cost, and the span (omitted under one second) with the newest prompt body. A single keepalive stays an ordinary row; other turns never fold. `START` omits the date only when every displayed row starts today in the configured time zone.

A response repeated under the same message and request id counts once. `-n, --tail <N>` keeps the newest `N` rows; with `--json`, the newest `N` turns. `--json` emits one full record per turn, adding cache-read tokens, cache-write tokens, and the API-call count. JSON keeps the raw delivered `prompt`, carries the `FROM` label without its `×N` suffix as `from` (`null` where `FROM` shows `-`), and uses `done`, `open`, and `unknown` for `outcome`.

A stopped agent's history stays readable while its provider transcript exists. Per-turn history needs an adapter with normalized transcript and spend coverage; [agent support](../agent-support.md) lists which have it.

#### `attribution`

`rimz agents attribution [SCOPE]` credits the root agents that worked a lane, including agents whose panes have already exited. Use it to credit a pull request: `--md` prints a block for the PR body. It reads the store and provider transcripts and needs no live multiplexer. How records are selected and folded is in [attribution.md](../../internals/agents/attribution.md).

| Flag | Effect |
| --- | --- |
| `SCOPE` | A `#channel` (`root` for the root lane) or a worktree's directory name, as for `list`; a path is not a scope. Default: the caller's current lane. A slash spelling names a lane, not a branch. |
| `--all` | Every lane in the room. |
| `--branch <BRANCH>` | Credit only agents observed on `BRANCH`. Default: the selected checkout's current branch. With `--all`, detached HEAD, or a scope spanning several checkouts, no branch filter applies unless you pass this flag. |
| `--md` | Emit a collapsed `<details>` block for a pull-request body. |
| `--json` | Emit the schema 10 document. Conflicts with `--md`. |

Which agents count:

- An agent counts in a lane while its checkout still exists. Removing a worktree removes its agents from the report; nothing is deleted, and `rimz agents show` still reports the session.
- A worktree RimZ created counts only agents registered at or after its creation, so a worktree removed and recreated under the same name credits only its current life. The header then shows `since <YYYY-MM-DD HH:MM>` in the configured time zone. A checkout RimZ did not create has no such boundary.
- Under a branch filter, a root agent counts only with recorded evidence of being on that branch; the children it launched follow it. Figures cover each counted agent's whole effort, so an agent seen on several branches reports its full figures under each.
- A child launched from a pane counts in its parent's lane, wherever its own pane ran, and drops out once its parent leaves the audit record.
- An agent that never opened a turn and has no recorded activity, messages, tokens, or cost is omitted. The panel and JSON keep an agent that opened a turn with no statistics; `--md` omits it and recomputes totals.
- An unreadable checkout or malformed worktree marker leaves its agents out and prints a warning on stderr naming the path.
- Several sessions of one contributor (after compaction, `/clear`, a molt, or a restart) fold into one member when they share a launch, team role, launch cell, or explicit name; sessions with no launch id fold when they share a pane. `sessions` counts them.

The panel names the applied `branch <name>` and any `since` boundary above the groups, then groups members by team. Each member line shows handle, provider, and the member's model and effort verbatim, joined as `<model>@<effort>` (`claude-fable-5-2@medium`; `@medium` when no model is recorded, `-` with neither), each taken from the session's retained context sidecar when present and otherwise from the session record, followed by labelled lines in the order `effort`, `subagents`, `activity`, `messages`, `tokens`; an unavailable figure's line or part is omitted. A member whose counted own-session turns include fast mode adds the configured bolt and `fast` after the model, in bold amber color. Child turns never add the member mark, and the launch setting alone never adds a mark. Per-model rows stay unmarked.

- `effort` is active time and cost. Active time includes the seat and the pane-backed children it launched. Cost and tokens are all-in: the member plus every subagent it spawned, the same figure `agents show`, `teams show`, and the sidebar report.
- `subagents` opens a block with `{n} runs · {subagent cost}`, followed by one row per kind as `{kind}  {count} × · {duration} active · {cost}`. A kind with any counted fast child turn, provider-native or launched, appends the same amber bolt and `fast` mark. Unavailable time or cost parts are omitted; one run reads `1 run`. Rows sort by cost, highest first (unpriced last), then count, then kind name. The breakdown is a share of `effort`, never added to it. Kinds come from provider-reported types and launch profiles, and missing or description-like types group as `other`. Per-kind active time sums retained sidecars across the pane-backed children's sessions only; native children contribute no separate time.
- `activity` leads with asks, then tool calls.
- `messages` reads `{n} from you · {n} from teammates · {n} to teammates`, excluding RimZ automation. Sent messages are credited by handle, so a message sent by an excluded session still credits the handle a counted session holds.

A `Models` section follows the members: one row per model id the transcripts named, showing that id as recorded (`claude-opus-5-5`, `gpt-6.2-sol`, or `unknown` where none), each `{cost} · {token split} · {N} tok/s`, with throughput omitted when timing is unavailable. It splits the same all-in spend by model, subagents included, so a member's heading model (its latest session's) can differ from the rows. Throughput counts only this report's agents, dividing summed timed output by summed response durations per model, not averaging member rates. Rows sort by cost, highest first (unpriced last), then by tokens, then by model id. A `Total` line ends the panel, except that a lone team group omits it because its caption already carries the totals.

```console
$ rimz agents attribution
branch codex-statusline · since 2026-11-22 12:59
forge team · 2 agents · 1h04m active · $9.23 · 2 messages (1 from you)

  @coder · Claude · claude-fable-5-2@medium
      effort:    12m active · $2.54
      subagents: 1 run · $1.07
                 general  1 × · 10m active · $1.07
      activity:  35 tool calls
      messages:  1 from you · 1 from teammates · 1 to teammates
      tokens:    139k input, 37.5k output, 62.5k cache write, 5.7m cache read
[...]
```

`--md` emits a collapsed `<details>` block sharing the panel's summary totals, `**Models**` rows, and label wording: a totals summary that links RimZ to its repository, contributor bullets grouped by kind under `**Agents**`, and model bullets under `**Models**` as `` - `{model}` — {cost} · {token split} · {N} tok/s `` with the panel's names (`unknown` where none, throughput omitted without timing). Inside each group, `--md` folds members by kind: the team `role`, else the launch `profile` stripped of internal storage prefixes (`~name` and `<workflow>~name` display as `name`), else the provider name (`Claude`, `Codex`, and so on). Each kind renders as `` - **`{kind}`** — `{model}@{effort}` ``, adding ` × {N}` when more than one member shares the kind, listing distinct recorded `model@effort` labels in summed-cost order (falling back to `-` only when none of the kind's members recorded a model or effort), and appending ` ⚡ fast` when any member's counted own-session turns ran fast. Detail lines (`effort`, `subagents`, `activity`, `messages`, `tokens`) sum across the kind's members, with `subagents` merging nested per-task bullets (`{task}: {count} × · {duration} active · {cost}`, omitting unavailable parts and appending ` ⚡ fast` when any counted child turn in that task ran fast). Kinds rank globally across all groups by cost descending (unpriced last), then member count descending, then kind name, keeping the top 5; when multiple groups exist, each group with at least one kept kind carries its `` **`{team}` team** `` or `**Other agents**` caption and empty groups are dropped. Any omitted kinds close the `**Agents**` section with one summary line (`and {N} more kind(s) — {cost}`, omitting the cost when unpriced), rendered as a final bullet for a single group or as a standalone line after the last group, while the `<summary>` totals and `**Models**` cover every counted agent. Kind labels, team names, model labels, and Models row names sit in code spans, so none of them mentions a GitHub user in a pasted footnote. It omits the `branch` and `since` labels, and an empty scope emits nothing.

The `--json` document has the keys `schema` (`10`), `generated_at`, `rimz_version`, `scope`, `groups`, `models`, and `totals`. A missing active-time, cost, or throughput figure is `null`, never a placeholder zero or wall-clock time. Lists arrive in rendered order.

| Object | Fields |
| --- | --- |
| `scope` | `selector`, `channel`, `branch` (the applied filter or `null`), `worktree`, `since` (RFC 3339 boundary or `null`) |
| group | `team` (`name` and launch-ordered `roles`, or `null`), `totals`, `members` |
| member | `handle`, `role`, `name`, `kind`, `provider`, `model`, `effort`, `fast` (whether any counted own-session turn ran fast, excluding children), `presence` (`live` or `exited`), `me`, `launch_ordinal`, `sessions`, `registered_at`, `last_activity`, `active_secs`, `asks`, `asks_answered`, `tool_calls`, `compactions`, `messages`, `tokens`, `cost_usd`, `subagents`, `models` |
| `messages` | `from_user`, `from_teammates`, `to_teammates` |
| `tokens` | `input`, `output`, `cache_write`, `cache_read` |
| subagent group | `task`, `count`, `fast` (whether any counted provider-native or launched child turn in the kind ran fast), `cost_usd`, `active_secs` (retained pane-backed child time only) |
| model row | `model` (`null` when unnamed), `tokens`, `cost_usd`, `tokens_per_sec` (report-scoped response throughput) |
| `totals` (group and document) | `agents`, `active_secs`, `wall_clock_secs`, `cost_usd`, `asks`, `asks_answered`, `tool_calls`, `compactions`, `messages`, `tokens` |

Member and total `cost_usd`, `tokens`, and `active_secs` are all-in; asks, tool calls, compactions, and messages count the member's own seat. Subagent rows split the included child effort, never add to totals. `sessions` counts the seat's own sessions, never children. A member's `models` splits that member's figures; the document's `models` is the list the panel and `--md` render, and groups carry none. Active time comes from per-session sidecars that `rimz gc` removes after its runtime retention (`gc.older_than`, 7 days by default); a seat or subagent kind with no retained active-time records keeps its other figures with `active_secs` set to `null`.

#### `top`

`rimz agents top` ranks live pane-backed agents, with launched children nested under their parent, by the resources their pane's process tree uses.

```console
$ rimz agents top --once
4 agents · 143.0% CPU · 1.9 GB MEM · 3M spent
AGENT             NAME           STATUS     CPU     MEM    IO/S  PROCS  CTX  SPENT  AGE
@coder            @round-binder  running  96.0%  892 MB  4 MB/s     12  33%     1M  0s
  └ @swift-otter  -              running  44.0%  600 MB  2 MB/s      8  62%     2M  1s
@planner          @stable-haven  waiting   2.0%  410 MB       -      6  42%   200k  2m
@reviewer         @quiet-otter   idle      1.0%   50 MB       -      4   3%    12k  15m
```

| Flag | Effect |
| --- | --- |
| `--once` | Take two samples 500 ms apart, print one table, and exit. Without it, `top` refreshes until you quit. |
| `--interval <DURATION>` | Refresh interval (`500ms`, `2s`, `1m`, or bare seconds). Default 2 seconds. |
| `--all` | Every channel in the room instead of the current channel. |
| `-w, --worktree <NAME>` | One worktree or channel, with an optional leading `#`. Conflicts with `--all`. An unknown lane fails with the same refusal as `list`. |

The `AGENT` column uses the same paste-ready addresses as `list`, even when the table is filtered, and `NAME` follows it as in `list`: the name written as an address when it differs from the handle, `-` when it does not. Children indent under their parent, whose rank uses their combined CPU; a child without a parent in scope stays at top level. `AGE` uses the same cache-clock origin as `list`. Resource columns read `-` where process metrics are unavailable for the platform or pane; the summary's CPU is `-` until any row has two samples, and `IO/S` is omitted when no row has an I/O rate. `SPENT` is provider-reported cumulative session usage, while `list`'s `TOKENS` shows window occupancy. The summary sums `SPENT` across the displayed sessions. In this example the parent's 1M and child's 2M together account for the 3M whole-seat spend in `show @coder`.

```console
$ rimz agents top -w '#nonsense' --once
error: no lane '#nonsense' in this workspace; lanes: #auth-refresh, #root
```

#### `focus`

`rimz agents focus <REF>` moves your multiplexer focus to the agent's pane and prints `focused <address>`, with the agent's name beside the address when the two differ (`focused @coder (@round-binder)`). The pane is the one the room's pane listing shows hosting the agent when the command runs: focus wakes it, reads the listing again, and focuses it only when the agent is still there. When live resolution misses, focus falls back to a live straggler (an ended session whose agent process still runs without a same-PID unended successor) whose process is contained in a listed work pane not bound to an unended session. An agent no listed pane hosts fails with `agent <name> has no bound pane`; an agent that left its pane while it was woken fails with `agent <name>: the agent left pane <id> while it was woken; nothing was focused`; a listing that cannot be read fails with `agent <name>: <error>; nothing was focused`. Each failure focuses nothing.

#### `fork`

`rimz agents fork <REF>` opens a new agent holding a copy of another agent's full conversation, under a new session id, and leaves the source untouched. It resolves a live agent in the current channel first, then a stopped agent in the audit record.

```sh
rimz agents fork @coder --name twin
```

The fork reuses the source profile's launch posture (system prompt files, model, effort, permission flags, and profile arguments), rendered from current configuration as `restart` does. A fork of a launched child keeps resolving in `subagents/` across every later restart, fork, molt, and resume, with the [team-role exception](../../internals/harness/fleet.md#posture). It remains a top-level agent. A profile that no longer resolves forks without it and warns; a profile that resolves to a different provider refuses on the terms [restart](#restart) does. The fork keeps the source's account and channel, not its team or role, so the role handle stays unique. Prompt caching is up to the provider and may start cold. A fork refuses when the account fails the [account check](#the-account-check-at-launch), and when a definition it replays failed to load, as [restart](#restart) does.

The fork always opens in the source agent's worktree. From a user shell it takes over the current pane by default; `--new-pane` splits the current tab, `--new-tab` opens a new one right after the caller's tab (or at the end when run from outside the room), and `--bg` splits and keeps focus where it is. Agent callers split by default and preserve focus under the [focus rule](#channel-worktree-and-placement). `-n, --name <NAME>` sets its handle. Success prints `forked <kind>:<source-name> (<source-session-id>) → @<name>` on stdout, once the new pane or tab opens, or just before the fork takes over the current pane. `rimz agents list` can show the fork under another handle, such as its profile, and then gives `@<name>` in its NAME column. It keeps the source's recorded `--isolation`, and `--isolation host|scoped|sandbox` replaces it. It also keeps the source's place in an [agent launch chain](../../guide/configuration.md#agent-launch-chains), whoever runs the fork: a fork of an agent that `max-chain-length` stops from launching peers is stopped the same way, and the limit never refuses the fork itself. A fork takes no prompt: send the first instruction with `rimz message` once it opens.

| Agent | Native fork command |
| --- | --- |
| Claude | `claude --resume <id> --fork-session` |
| Codex | `codex fork <id>` |
| Droid | `droid --fork <id>` |
| Grok | `grok --resume <id> --fork-session` |
| Pi | `pi --fork <id>` |
| OMP | `omp --fork <id>` |
| Qwen | `qwen --resume <id> --fork-session` |
| Qoder | `qodercli --resume <id> --fork-session` |

Other kinds, including OpenCode and plugins, cannot fork.

#### `molt`

`rimz agents molt [NOTE] [--stdin] [--harness <HARNESS>] [--model <MODEL>] [--effort <LEVEL>] [--when-idle <REST>]` moves the calling agent into a fresh session that keeps its handle, opened beside its own pane without taking focus, with the note as its first prompt. When the agent has children still running or unreported, waits it armed itself, queued messages, or prompts sent but not yet confirmed, a `From: @rimz` section after the note lists them and names `rimz subagents list`, `rimz shell list`, `rimz watch list`, and `rimz message list`. Once the replacement's wrapper binds, molt prints its receipt and books the old session's close: when its turn ends, or once it has rested `--when-idle` (`3m`, `1h`) after its turn ends, RimZ closes its pane, ending the old session. A prompt typed into the old pane withdraws the close, so that session stays open. The receipt reads `molted @<handle> into a fresh session beside this one; this session closes when this turn ends` (or `closes after <rest> idle once this turn ends`) with `rimz agents show @<handle>` as the next command. It runs only inside an agent: only the session holding the context can write the note. From your shell, type `/rimz-molt` in that agent's pane, or send `rimz message @<agent> '/rimz-molt'`. Subagents cannot molt; they finish and report to their caller.

The positional note and `--stdin` follow `rimz message`: either supplies the note, or the positional instruction comes first and stdin follows inside `<stdin>` tags. Empty notes are refused. Put `--` after all flags before a note starting with `-`.

Without `--harness`, `--model`, or `--effort`, molt replays the saved launch settings, including the recorded model, effort, fast mode, harness pin, and tier stamp, with the current profile, role, and team prompt layers, and takes code mode from the current profile (recording that value on the new session); it does not count another tier fallback. A launch that named no model molts with none, even when its profile or team role has since gained one. An in-session `/model` switch is not recorded and is **not carried**. Passing `--harness`, `--model`, or `--effort` instead builds the same profile and role fresh with those overrides, as on an ordinary launch (for a fork of a launched child or a `--subagent-profile` launch, resolving the stored profile under the [doorway rule](../../internals/harness/fleet.md#posture)); it does not replay the old record's model, effort, or fast mode. Because that override molt is a fresh launch and `molt` has no `--tier`, `--harness` requires `--model` and refuses harnesses that take no per-launch model (such as `droid` and `deepseek`), failing before opening a replacement pane. Any tier routing is fresh, with one fallback assist for a moved replacement once its wrapper binds. The predecessor's stamped permission mode and recorded isolation still carry over. The replacement is saved for the agent's later restart or molt. Like restart, molt refuses a declared team prompt layer its seat cannot receive, and a replacement on Antigravity with no system prompt whose `tools` or limiting `mcps` list only an agent file could carry, leaving the old session untouched.

The fresh session keeps the agent's handle, launch, generation, launcher, report policy, team, role, channel, and launch ordinal, so messages, waits, and `@role` reach it as they reached the old one; a same-kind molt keeps the source's account, while a cross-kind molt takes the room's account for the replacement kind. Repeated molts do not count toward `max-chain-length`. Its note turn creates no peer-report run; an existing leader's open team run moves to it.

Molt replaces the pane the room's pane listing shows hosting the caller, read before the swap is reserved: a caller no listed pane hosts refuses with `molt needs the caller's own pane; nothing was changed`, one that leaves its pane while it is woken refuses with `the agent left pane <id> while it was woken; nothing was changed`, a caller whose pane the listing gives to another session of its launch (two live sessions after a revival) refuses with `another session of the agent, <session>, holds its pane <id>; nothing was changed`, and a listing that cannot be read refuses with `<error>; nothing was changed`. Molt fails, and the caller keeps running in its own session with nothing owed to it touched, when the replacement does not start: its pane cannot open, or its wrapper does not bind within 30 seconds. When `rimz agents stop` ends the agent while its replacement is starting, molt instead says that a stop ended the agent and exits 1. It refuses, naming the agent, while another restart or molt of the same agent is still starting, and when the calling session no longer holds the agent. Once the replacement has bound, a failure to release the old session or book its close prints a `warning:` line, and molt still exits 0. The close leaves the pane open when the listing, read when it falls due, shows the agent's current session in it. [`rimz stats`](./stats.md#the-assist-timeline) records the molt once the replacement binds.

#### `wait`

Immediately after a prompted peer launch, `rimz agents wait @peer` resolves the pending launch run even before provider registration. Once that run has ended, a later `rimz agents wait @peer` reads that run (its stored answer, status, and cost) while the peer is at rest and has closed no turn since; after a turn the run does not describe, it waits on the peer's turn as for any agent. After a later launcher message, a wait started while that prompt is queued for the peer or inside its delivery hold waits on the turn it opens; a wait started once that hold has passed, before a prompt-correlated turn-start hook enrolls the new run, prints the previous run's answer. A person's or an agent's prompt queued for the target before it rests keeps that rest from counting as a finish, and its run parked, so the wait returns at the end of the turn the prompt opens, with both turns' answers. A prompt sent after the target's run already finished does not hold that finished run: a wait started right after such a send, before the message lands, can print the target's previous answer. A turn-start hook without prompt text acknowledges delivery but opens no reportable turn.

An agent whose every reference names a run it launched that reports to it (a subagent, a `--stay false` run without `--report=false`, or a prompted peer launched with `--report`) is not held: this launcher's join polls once and returns. In the order typed, it prints each settled run's report row in the [fleet report's format](./subagents.md#the-fleet-report), writing the response file first, and `- @<name>: still running (<elapsed> so far); it will be in your report` for each other run. It exits with the code below when every run has settled, and `75` while any runs; with `--any`, with the code of the first named run that has settled, or `75` when none has. A printed row marks its answer read under the rule below, and a still-running run's answer reaches the launcher in its `AGENT_REPORT` or `SUBAGENT_REPORT`. `--timeout` has no effect, and `--stream` is refused before anything streams. With `--json`, a settled run's entry carries `response_path`, `response_tokens`, and `response_lines` in place of `last_message`, and a running run's entry is `status: "running"` with `exit: 75`. A due [message stop](#wait) still writes its stderr line and exits `75`. Any other join (from a person, on a no-report run, on a run another agent launched, on an interactive agent's turn, or from an agent identity with no live card) blocks as follows.

`rimz agents wait <REF>...` blocks until supervised runs finish or interactive agents finish a turn: `idle`, `success`, or `failed` after a turn has opened. A non-pausing provider error, or a provider pause the card shows as `failed` (once auto-continue has run out of retries on it, or once a rate or spend limit's account has no exhausted window left after a reset), ends the wait with exit `1`; a pause that can still recover keeps waiting. An agent with an armed one-shot wait keeps the wait blocked, even when its card displays working, as does a freshly registered agent that never opened a turn, and an agent resting with a person's or an agent's prompt queued for it. Hibernation does not change turn completion. A reference is a run id, a pet name, or any address. `--filter` or `-` waits on a [selection](#act-on-a-selection), as on its addresses typed in order; more than one needs `--all`, and `--any` still returns on the first. Since the selection is a join, a selected address that resolves to nothing refuses the whole wait before any waiting, as a typed reference does.

With one reference, `wait` prints the final assistant message: a run's answer (every turn of a [parked run](./subagents.md#launch-one-child) in order), or the message that closed an interactive agent's turn. A printed run answer is marked read, so no `AGENT_REPORT` or fleet report repeats it when the run reports, when `wait` runs from a user shell or from the run's launcher during the launcher's open turn; from any other agent it prints and a reporting run stays owed to the report. When a completed turn left no message, stderr says so and stdout stays empty. `--json` prints the same result map described below, with one entry keyed by the reference as typed. For the full run record, use `rimz agents show <ref> --json` and read `run`. `--stream` tails assistant text as it lands, `--stream --json` emits NDJSON run events, and `--from-start` replays the transcript from the top before tailing.

Several references form a join. Text mode prints each final answer in completion order under a `--- <ref as typed> (<outcome>) ---` header, rendered by the [agent-prose rule](../cli.md#agent-prose); stderr diagnostics carry the same header. `--json` prints one compact map after every target settles, `{ref: {name, status, exit, cost, transcript_path, last_message, error, cancel_reason}}`, keyed by the reference exactly as typed. `name` is the pet name, falling back to the session id for an unnamed agent or the run id for an unnamed run. `cancel_reason` is `parent_ended` on a run RimZ canceled because its parent agent ended. Optional fields with no value are omitted. Identical references are deduplicated before resolution. `--stream` accepts one reference.

When a target is blocked rather than running, stderr explains why once when the reason appears or changes, including in JSON mode. Reasons include waiting on a person (with the current ask and an `answer` command), sleeping (with its pending wakes), a wake in flight, a message queued (its rest is not its finish), paused, and no turn started. The diagnostic uses an address resolvable from the caller's channel.

When an agent is held in a blocking wait (`agents wait` or [`teams wait`](./teams.md#wait-for-a-cohort-to-finish)) and a person or another agent queues a prompt for it, the wait stops within one poll and exits `75` (`EX_TEMPFAIL`): a parked message reaches an agent only when its turn ends, and an agent blocked in a wait has not ended it. stderr carries one line saying how many messages, from whom, that they arrive when the caller ends its turn, and that what it waited on is still running; it never prints the message text. Results that settled first print as usual. Each unfinished target is reported as at a deadline with `running` in place of `timed out`: `--- <ref as typed> (running) ---`, or `status: "running"` and `exit: 75` with `--json`. `--stream` stops as at a deadline, with no timed-out line and no NDJSON `end` event. The targets keep running and nothing they owe is marked read. Only a prompt that is queued and deliverable now counts: its `--schedule` time passed and every `--after` or `--when` met, sent by a person or an agent (not with `--no-from`, and not a RimZ notice), and not a command. The wait stamps each prompt it announces once (`announced_at`), so a wait started after the stop waits as usual while that prompt stays queued. A person's shell, and an agent whose card has ended, never stop this way. When the deadline and a message fall in the same poll, the wait exits `75`. Each such message costs the waiting agent a wait exit, a turn end, the turn the message opens, and a second wait. It can read the text early with `rimz message show`, and the text is still pasted at its turn end. The launcher's join above (`subagents wait`, a launch's `--wait`, and `agents wait` on runs that report to the caller) is never held: it prints its rows and still-running lines at once, and when some target is still running, a due prompt adds the same stderr line to the exit `75` that join returns anyway. A join whose targets have all settled, or a `--any` join with one settled, exits with the settled code and prints no such line.

| Flag | Effect |
| --- | --- |
| `--any` | Return when the first target finishes, successfully or not, printing its answer block (or a one-entry map with `--json`). The other targets keep running. Conflicts with `--stream`. |
| `--timeout <DURATION>` | Cap the whole wait. On expiry `wait` exits `124` (or `75` when a message for the calling agent arrives in the same poll) and leaves the targets running; text mode names each unfinished target on stderr as `--- <ref as typed> (timed out: <reason>) ---`, omitting the reason when running. JSON mode marks them `timed_out`, with `name` and a `reason` when blocked rather than running. A single reference reports the same way, its `--json` being the one-entry result map. |
| `--stream` | Tail the transcript while waiting. One reference only. |
| `--from-start` | With `--stream`, replay from the top first. |
| `--json` | Labeled result map; with `--stream`, NDJSON run events. |

The exit code is `0` when every target completes; otherwise it is the status code of the first target, in argument order, that did not complete ([exit codes](#supervised-runs--p)). With `--any`, it is the winner's code. [`rimz subagents wait`](./subagents.md) runs the same join restricted to the caller's own children.

#### `refresh`

`rimz agents refresh [REF]` re-reads card context now instead of waiting for the next change. It re-reads the transcript tail, re-checks a Codex turn that looks dead against its live pane, starts the kind's rich-context helper when one exists, and wakes the sidebars. With a reference it refreshes exactly one agent; without one, every live root agent in the current channel; with `--all` (no reference), every live root agent in the workspace. `--filter` or `-` refreshes a [selection](#act-on-a-selection) and never asks for `--all`; `--all` with `--filter` reads the query over the room. `--all` refuses a reference other than `-`, beside which it changes nothing. Each refreshed agent prints its own line, and a failure exits `1`.

#### `stop`

`rimz agents stop <REF>` stops an agent, or, for a reference that names a supervised run, cancels the run and stops the run's agent the same way, a completed run kept open with `--keep` included. When live resolution misses, `stop` also resolves live stragglers (ended, unreplaced agent rows whose process still runs without a same-PID unended successor, including panes held open with `--keep`) by handle, session id, or `<pane_id>` through process-containment lookup. It closes the pane the multiplexer lists for the agent when the stop runs, never one a record remembers, and refuses with `the multiplexer could not be read: <error>; nothing was stopped` when it cannot list the room. After closing the whole tree, it waits up to 3 seconds total for the closed agents' processes to exit, sends start-token-verified SIGTERM once to each process still running of an agent whose pane it closed, whose run it cancelled, or that is a proven unhosted straggler, and waits up to 3 seconds more; it never sends SIGKILL, and never signals an unended unhosted process whose pane it did not close. An agent counts as stopped when no pane hosts it and its process is gone, or, for a process RimZ does not know, its end is recorded. Anything else exits 1 with `<label> was not stopped: <reason>`: the pane that still hosts it, the pid still running after SIGTERM, the pid of a live process RimZ found in no pane of this room and did not signal, a foreign-PID-namespace owner whose exit cannot be confirmed from a private namespace, or that RimZ could not confirm its process is gone. The provider's session files stay on disk. When the provider supports resuming that session, the receipt of a stopped agent prints its [resume](#resume-agents) command.

Success prints `stopped <address> (<kind>)`, the address carrying a differing name (`stopped @coder (@round-binder) (claude)`). A resumable solo agent's receipt, or a resumable team seat outside a RimZ worktree's own lane (at the project root, in a named lane, or outside a managed worktree), adds `; resume: rimz agents resume @<pet-name>` (session id when unnamed); a resumable team seat in a RimZ worktree's own lane whose name maps back to its path points to `rimz agents <team>.<role> --continue -w <name>`. A failed stop offers no resume command. Children and sessions the provider cannot resume get no resume clause. A stop that names a run prints `stopped <name-or-run-id> (run)`, after any children's lines; a run whose agent RimZ cannot find is stopped once cancelled. When the multiplexer cannot be read after the cancel, it exits 1 with `<name-or-run-id> was not stopped: <name-or-run-id>: the run is canceled, but the multiplexer could not be read: <error>; no pane was closed`. The address is resolved before the stop, from the caller's channel.

A pane staying open, or a process surviving after its pane closes, fails the stop. A failed stop that closed nothing keeps the agent's loop rows and pending idle stop; rerunning it retries the stop. A close that returned an error still counts as stopped when the final read finds no pane hosting the agent and its process gone, even without a session-end record. A launch stopped before it ever started is cancelled after the wait; a launch already recorded failed is stopped without another record. A launch that starts during the wait is judged as the agent it became, not cancelled as an unstarted launch. When the agent stopped but something else failed (a child did not stop, or the session's rows could not be retired), the stop exits `1` with `<handle> stopped, but: <failures>`. Each failure starts with the handle it concerns.

An interactive peer still takes the pane-close path when it has a launcher-opened run, whether that run is open or already terminal. An open reporting turn reports failure to its launcher when session-end or the backstop observes the stop; an idle peer with no open turn (or a no-report peer) reports nothing.

Stopping a parent first stops its live children launched with `rimz subagents`, including when [`rimz teams stop`](./teams.md#drive-a-live-team) reaches the parent. Without `--all`, the reference must match one agent. With `--all`, `stop` acts on every match, or on every agent a [selection](#act-on-a-selection) names, one at a time, waiting for each agent's processes before the next; a child an earlier stop in the set already stopped is not stopped again. It prints `stopped <address>` for each stopped agent and `error <address>: <failures>` for each one with a failure; an agent that stopped while a child or its retirement failed gets both lines. These addresses follow `list`'s reader-relative rule, without a resume clause. It exits `1` if any agent had a failure.

`rimz agents stop <REF> --when-idle [DURATION|off]` asks for the same stop later, once the agent is finished rather than now. It records the request, prints one line, and returns at once with exit `0`; the room stops the agent after it has rested for the duration with nothing owed to it. An agent can pass `@me` to end its own session when its work is done. `rimz agents --stay <DURATION>` and an `agent` tool call with a `stay` duration book the same request at the end of the agent's first turn, requested then.

| Form | Does |
| --- | --- |
| `--when-idle` | Stop after `3m` of rest. |
| `--when-idle 10m`, `--when-idle=10m` | Stop after the given rest: a whole number with `s`, `m`, `h`, or `d`. `0s` stops at the first check that finds nothing owed. |
| `--when-idle off` | Withdraw the pending request; with none pending it says so and still exits `0`. |

`rimz agents stop --when-idle @me` and `--when-idle=@me` also request the default `3m`. An `@` reference in the flag plus a positional reference is a usage error (exit `2`), as is omitting the reference entirely; use `rimz agents stop <ref> --when-idle <duration>`. `--when-idle` conflicts with `--all` and `--filter`, refuses `-` with exit 2, and needs one live agent; an ended one refuses with `rimz agents resume` as the fix. A reference that resolves only to a run refuses and names the plain `stop`, and a provider's own subagent refuses because it ends with its parent. A second request for the same agent replaces the first, and its clock starts over.

The receipt names the booking, `stop booked: @coder closes after 3m idle, once nothing holds it. A prompt from the user withdraws it.` (`you close ... holds you` when you book your own stop), with ` (replaces the pending 10m request)` after the duration when it replaced one. Below it come the rows [Started](#show--inspect) lists, read after the booking was written, under `holding its stop`, `closing with it`, and `still running after it closes` (`holding your stop`, `closing with you`, and `still running after you close` for your own stop); an empty group prints nothing. When that read fails, a warning on stderr says so and the stop stays booked with exit `0`. `--when-idle off` prints only its one line.

The agent stops only when all of this holds at one check:

- its turn has ended cleanly, and it is not waiting on your input, parked on a budget or provider limit, compacting, or running background work;
- nothing is owed to it: no armed wait or wake sent but not yet taken up by a turn, no subagent, reporting peer or team, or workflow run it started without `--detach` still to report, no continue owed after a [compaction](#compact), no open or armed raised ask awaiting the user, no message queued or scheduled for it, no prompt from a person or an agent sent and still inside its delivery hold, and no open supervised run or peer turn, so a soft stop never cancels a run;
- every live `rimz subagents` child the stop would close with it, at any depth, passes those same two checks. A child needs no rest of its own, but a message queued for a child you kept holds its parent until the message lands. A provider's own subagent is not checked: its row can read as working after it finished;
- stopping it and those children would not cancel a run that is still open;
- for a team seat, the team's board reads `Done`. A seat whose checkout has no board is held;
- no hook event from an agent of its kind, stamped after the request, is still waiting to be applied;
- it has rested for the whole duration, never a fraction of a second less, measured from the latest of the request, its last turn end or interruption, the provider marker that settled a turn no hook closed, and the session's last recorded event. A RimZ-delivered turn before then restarts the clock, and so does a compaction that failed.

Timing is best effort. The check runs on the room's refresh, which a running sidebar drives, so the stop comes after the duration, never at a wall-clock instant. While pending, the request shows as `idle_stop` in `rimz agents show` (naming what holds it, from [Started](#show--inspect)), in the `show` and `list` JSON, and as a `stop` entry under the card's `⧖ waits`. It ends with the session: a plain `stop`, any `restart` (one that resumes the same session included), or the agent exiting removes it, [`rimz reset`](./maintenance.md#reset-a-wedged-room) drops every pending request so a resumed agent never inherits one, and a stop that leaves the agent's pane open keeps it armed for the next check. A stop that closed the agent but failed elsewhere, on a child's pane for one, removes it with the session. Each attempt is recorded as an `idle_stop` assist in [`rimz stats`](./stats.md#the-assist-timeline).

A prompt from the user that starts a turn after the request was made withdraws it for good: text typed into the agent's pane, or `rimz message` from the user's shell without `--no-from`. The turn in which the request was made never withdraws it. A human message queued before the request and delivered afterward also withdraws it, since the rule follows the turn start. Answering a native ask opens no new turn and does not withdraw. RimZ deliveries (waits, loop fires, stage flips, subagent and team reports, an agent's `rimz message`, `--no-from` messages, idle compaction, and auto-continue) and Claude's background-task notices only restart the rest clock. Supervised subagents do not withdraw. A withdrawal removes the pending row and records an `idle_stop_withdrawn` assist in `rimz stats --assists`; book again to restore the stop.

A soft-stopped agent comes back like any stopped one: `rimz agents resume` reopens its place and resumes the provider session. Nothing else revives it: a message or a team stage flip addressed to a stopped solo agent or team seat does not reopen it. A stopped `rimz subagents` child is the exception, since [a message from its parent](./subagents.md#follow-up-messages) resumes its session where the provider supports it.

#### `restart`

`rimz agents restart <REF> [--account <NAME>] [--no-continue]` restarts one live agent in its own pane: it runs every check, stops the provider, and resumes the session there. The agent keeps its handle, launch, and pane, and the layout stays as it is. A reference that matches several agents refuses and offers `--all`, which restarts every match; `--filter` or `-` restarts a [selection](#act-on-a-selection), one agent at a time, each with the same flags. From a user shell it focuses the pane first; an agent caller leaves the focus alone, under the [focus rule](#channel-worktree-and-placement). A [hibernating](../../guide/configuration.md#agent-hibernation) agent, one left by a refused start included, restarts the same way, with no provider to stop. An agent can restart itself: its command ends with the provider, and the wrapper in its pane carries the restart out.

The command waits until the provider reports its start, then prints the receipt. A provider that reports no start on a resume counts as started once it has run for ten seconds. When a provider that does report has said nothing after 30 seconds and still runs, the receipt ends with `; it is running but has not reported yet, so look at its pane <id>` and the command exits 0.

When the provider refuses to start, the agent is left hibernating in its pane with its session, its queued messages, and its open run. The command exits 1 with `restart refused: <the provider's words>; @<name> is asleep in its pane <id>, and RimZ tries again in <time> if that pane has focus or a message waits`. A later try, by RimZ or by a key in the pane, keeps what the restart asked for: its `--account`, its continue, and its run. A restart is never held back by an earlier refusal, and one that is refused counts as another refusal towards the [next automatic try](../../guide/configuration.md#agent-hibernation).

An agent whose wrapper is gone, that you started by hand, or whose pane still runs an older RimZ that drops the restart, has nothing in its pane to carry the restart out. Its restart opens a replacement pane beside the old one, wakes the agent there, and closes the old pane as soon as the new one holds the agent, so the two can overlap for a moment. A refusal leaves the agent hibernating in the new pane. That restart fails with the agent still running in its old pane when the new pane cannot open or does not bind within 30 seconds, and a cleanup step that fails after the bind (the old pane will not close, its hibernation or idle stop cannot be withdrawn) prints a `warning:` line naming what was left undone. The old pane stays open, with a warning, when the room's pane listing still shows the agent in it or cannot be read.

Restart exits 1 with `@<name> ended while its provider was starting in pane <id>` when a stop ends the agent meanwhile. It refuses while another restart or molt of the same agent is still under way (a start that never bound or reported stops counting after two minutes, and one of a provider that reports no start on a resume after ten seconds), and when the session it resolved no longer holds the agent. The pane it restarts is the one the room's pane listing shows hosting the agent, read once the login's hooks check passes and again after the folder-trust and process checks: an agent no listed pane hosts refuses with `agent has no bound pane; nothing to restart` before those checks run; an agent that moves during the checks refuses with `the agent moved from pane <id> to pane <id> during the restart's checks; nothing was restarted`, or `the agent left pane <id> during the restart's checks and is in no pane now; nothing was restarted`; a session whose launch's pane the listing gives to another of its sessions (two live sessions after a revival) refuses at either read with `another session of the agent, <session>, holds its pane <id>; nothing was restarted`; and a listing that cannot be read refuses with `<error>; nothing was restarted`. Every check runs before the provider is stopped, so each of these refusals leaves the agent as it was.

An agent stopped mid-turn gets one continue once its session resumes. Restart reads the card once, before it stops the provider: running, paused, or waiting on its own prompt counts as stopped mid-turn. The resumed agent then has `resume.auto_continue_text` queued as a system message for the agent's next turn boundary (Codex takes it on its `codex resume` command line instead, and submits it once the session has resumed, unless the text starts with `/` or messages to the agent are held for a refused model), unless a team stage re-wake reaches it first and stands in for the continue. An agent at rest or restarted fresh gets none, except a team's leader whose session resumes while its board has no open stage: it gets the continue at rest too, and at rest no spend check runs for it ([the owner's notice](./teams.md#the-owners-notice)). `--no-continue` reopens the agent at rest, and blank text counts as `--no-continue` throughout: no continue is queued, no spend check runs, and a child's open run takes the `--no-continue` fate below. The receipt ends with `; continue queued` when a continue was asked for. A restart that would send a continue refuses, before the provider is stopped, when the account reads as spent for the agent's model; the refusal names the account, its reset when known, and the ways out: `--account <other>` (omitted when the provider has no named accounts or no other declared account in the session's history pool exists) and `--no-continue`. When the provider refuses the agent's model on that account with no reset coming (a recorded model refusal), the refusal says so, naming the model and the account instead of a reset. A missing reading or usable credit lets the restart proceed.

Without `--account`, restart reopens the agent on its own recorded account, even after the room switches. `--account <NAME>` moves this one agent onto another account of its own provider, a bare name as for a launch's [`--account`](#shared-launch-params). The room's selection stays untouched, and the moved session keeps the new account on later restarts, resumes, forks, and rebirth. An unknown name refuses with the account error. A resumed session refuses an account outside its history pool, naming the session's account and the flag's, since a standalone account keeps its history apart; a fresh restart launches on the named account. The chosen account then passes the [account check](#the-account-check-at-launch) and the folder-trust check, and when `--account` was passed the receipt ends with ``; on account `<NAME>` ``.

A peer's open launcher-requested turn is failed as its provider is stopped (becoming eligible for its launcher's fleet report when the peer reports). The restarted peer does not continue that turn's run.

A restart renders the agent's profile from current configuration, including its isolation default, then replays its saved effort and harness pin (a legacy `LaunchRecord.agent` is kept only when it names a same-kind runtime, and otherwise discarded with a diagnostic event). If no effort was saved, it takes the current profile's effort and saves it for later relaunches. A kind without effort support drops either value on replay, without a new warning. A team seat keeps its role and team prompt layers, composed as on a fresh launch. Pi and OpenCode keep the native session's model; other providers replay the saved launch model, and a launch that named no model restarts with none even when its profile or team role has since gained one (a fresh launch takes that model, as does a [`--continue`](#continue-a-cohort) resume with `--model` once the agent is stopped). It keeps its role, team, channel, permission mode, and recorded `--isolation`; passthrough arguments do not carry over. A profile that resolves to a different provider still restarts on the session's own provider when it builds there, and makes restart refuse and point to an explicit fresh launch only when it cannot; a session with neither a launch record nor a tier stamp refuses whenever its profile resolves to a different provider. Restart refuses with the file's error when a definition it replays failed to load: the agent's profile or the session's harness base ([validation and failures](../definitions.md#validation-and-failures)). Restart also refuses, leaving the agent as it was, when the account fails the [account check](#the-account-check-at-launch), and when a fresh relaunch of an Antigravity seat has no system prompt and a `tools` or limiting `mcps` list that only an [agent file](../../internals/agents/adapter_antigravity.md#the-agent-file) could carry.

A restarted team role whose profile chain and harness base supply no base system prompt for the team prompt layer to compose onto makes restart refuse before touching the pane or session; supply a body on the profile or its harness base (`agents/<kind>.md` under the machine definitions root). Only this seat is checked for a base prompt, not its teammates. A missing profile, role, or team definition instead warns and relaunches as the bare provider.

A launched child's profile resolves from `subagents/`, or from `agents/` for a child launched from a team role whose profile is defined only there. A fork of a launched child keeps that namespace through restart and every later fork, molt, or resume, under the [profile-table doorway rule](../../internals/harness/fleet.md#posture), but stays a top-level agent. A restarted launched child stays a child: it receives the child reminder, no team context or subagent catalog, and no delegation skill or native subagent tool. Its pane closes when the provider exits instead of dropping to a shell. A child's open supervised run carries on when its session resumes: the run stays open, a refused start included, its parent's report carries the restarted child's answer, and once the child has started the parent gets one `SUBAGENT_RESTARTED` notice naming the child and the account it now runs on, unless the parent ran the restart itself. A fresh restart, or `--no-continue` (or a blank `resume.auto_continue_text`) on a child stopped mid-turn, cannot carry the turn over, so the run fails before the provider starts again and its fleet report row reads `restarted fresh (<reason>); its session did not resume`, `restarted with --no-continue; its interrupted turn was abandoned`, or ``restarted with a blank `resume.auto_continue_text`; its interrupted turn was abandoned``. A child whose run had already settled stays unbound from it.

When the provider has not reported the agent's session yet, has no resume command, or has no recorded conversation, restart launches fresh under the same handle and prints `restarted @<name> fresh — <reason>`. When the agent has children still running or unreported, waits it armed itself (a team signal binding or a loop task that targets it stays armed and is not listed), queued messages, or prompts sent but not yet confirmed, the fresh session starts with a `From: @rimz` section listing them, which names `rimz subagents list`, `rimz shell list`, `rimz watch list`, and `rimz message list`; with nothing outstanding it starts without a prompt.

A restart keeps what belongs to the agent: waits it armed for itself, its loop and team bindings, and its messages stay with it, whether its session resumes or it starts fresh.

Restarting the launch of a step a workflow run still holds keeps the step with the restarted agent. When the conversation cannot resume, or `--no-continue` would abandon an interrupted turn, the restart refuses, naming `rimz workflow cancel <run>` and then `rimz workflow resume <run>`. [`rimz teams restart`](./teams.md#drive-a-live-team) takes neither flag, carries no run over, checks no spend, and starts a fresh member with no `From: @rimz` section; its only continue is the leader's while no stage is open.

#### `compact`

`rimz agents compact <REF> [INSTRUCTION] [--no-continue | --hard]` queues the agent's native context-compaction command and delivers it at a turn boundary: at once for an idle agent, or when a running or waiting agent's turn ends, ahead of any prompts waiting in the agent's queue. Without `--hard`, `rimz agents compact` itself waits for the turn boundary (on Antigravity, steering a queued compaction with `rimz message steer <id>` while a turn is open folds it with its continue onto one `/compact <continue>` line, and on Claude it steers the command alone into the turn). An agent compacts itself with `rimz agents compact @me`.

When the agent requests its own compaction (by `@me`, its own handle, or the MCP `self_compact` tool) while holding an open turn and the command queues, RimZ also queues a continue behind it: the [`[resume] auto_continue_text`](../../guide/configuration.md#resume) prompt, typed once the compaction has ended if nothing else is waiting for the agent, so the agent picks its work back up. A waiting message delivers ahead of the continue instead and settles it when that turn starts. `--no-continue`, or a blank `auto_continue_text`, queues the command alone. Someone else's request for a busy agent (a person or a peer) without `--hard`, and a request on an agent at rest, queue no continue, and `--no-continue` changes nothing there.

`--hard` compacts a busy agent now instead of at its turn's end: it ends the turn for the compaction and queues the continue behind the command. On a kind whose compaction command is verified to steer into a running turn, it presses the kind's send-now keys after the command: Claude takes the command alone, and Antigravity takes the command and its continue folded onto one `/compact <continue>` line, its receipt ending `with its continue on the same line`. RimZ sends the same compaction to a busy agent at a RimZ-enforced `auto-compact` ceiling ([provider support](../agent-support.md#auto-compaction-window)). On every other kind it presses the interrupt keys, types nothing until the stop arrives or the interrupt confirmation window ends, then types the command and submits it either way. While that continue is owed, a stop the agent reports records as a clean turn end: the continue stays owed, and a [supervised run](#supervised-runs--p) parks on it instead of holding or ending canceled. An Escape you press in that window reads the same way. If the command is typed but never confirmed, its continue is withdrawn when the command times out. `--hard` compacts at the turn's end like a request without it, and prints a second line `--hard did not end @handle's turn: <reason>`, when the busy agent asked for itself, when it is waiting on an answer, when `auto_continue_text` is blank, or when the compaction already queued for it, which the request joins, was queued under a premise or idle decision that can withdraw it once the turn ends (such as a team stage flip's hand-off compaction or an idle compaction); on a resting agent it is the ordinary compaction. When the command cannot be typed now (someone typing in the pane holds it, or the interrupt is withheld before its keys), `--hard` leaves what the request without it leaves: the command waits for the turn's end, no continue is owed past a stop, and the receipt is the one the request without it prints. When the interrupt keys were pressed and the command still is not typed (a permission prompt raised while RimZ waited for the stop, say), the command waits for the turn boundary that stop makes and the continue stays owed behind it: the receipt is the queued line ending `then continues it if nothing else is waiting`. `--hard` with `--no-continue` exits `2`.

An agent has at most one compaction waiting. When one is already queued for it (a hand-off compaction, an earlier request), the command queues no second one: it joins the queued command, adds the continue behind it when the request is the agent's own (without `--no-continue`) and nothing follows it yet, prints the queued command's id (reporting whether a continue follows), and exits `0`. A `--hard` request that joins queues its continue in place of one that an interrupt would withdraw, and types the queued command now as above; when it cannot, the continue it replaced is queued again.

| Output | Meaning |
| --- | --- |
| `compacting @handle (msg_...)` | Sent. The command was submitted; compaction may still be running. |
| `compacting @handle now (msg_...), then continues it if nothing else is waiting` | Sent by `--hard`, ending the turn, with a continue queued behind it. |
| `compacting @handle now (msg_...) with its continue on the same line` | Sent by `--hard` on a kind whose command takes the continue as its next prompt (Antigravity), ending the turn, with the continue typed on the command's line. |
| `queued compaction for @handle (msg_...) — @handle is <status>; delivers at its next turn boundary, then continues it if nothing else is waiting` | Queued until the turn ends, with a continue queued behind it. |
| `queued compaction for @handle (msg_...) — @handle is <status>; delivers at its next turn boundary, with no continue after` | Queued until the turn ends, with no continue. |
| `compaction msg_... is already queued for @handle; delivers at its next turn boundary, then continues it if nothing else is waiting` | Joined the compaction already queued, with a continue behind it. |
| `compaction msg_... is already queued for @handle; delivers at its next turn boundary, with no continue after` | Joined the compaction already queued, with no continue. |

The continue is withdrawn (`Canceled`) when you interrupt the agent (except a `--hard` continue), when it runs `/clear`, when a prompt you type opens a turn before the continue lands, when any message or RimZ notice opens a turn after the compaction or typed compaction command (a RimZ notice landing before the compaction withdraws nothing, and neither does a cache keepalive), or when the provider compacts the agent on its own mid-turn and the turn carries on. It is also withdrawn when its compaction command ends without being typed (canceled, expired, or errored), and a `--hard` continue also when its command is not typed at once and no interrupt key was pressed for it, or times out unconfirmed. The compaction command itself is withdrawn untyped once the agent has compacted after it was queued, by the provider's own auto-compaction or otherwise. While the continue is owed, a [supervised run](#supervised-runs--p) stays open and a [`--when-idle`](#stop) stop waits. If the continue cannot be queued, the command prints the reason, exits `1`, and leaves the compaction queued.

Without `INSTRUCTION`, the command uses the [`[harness] compact_instruction`](../../guide/configuration.md#smart-compaction) brief. An instruction replaces that brief on adapters that accept trailing text (Claude, Grok, Droid, MiniMax, OMP, Qoder, Hermes), and `""` sends the bare command. Other adapters refuse any instruction, including `""`; rerun without one.

This is an explicit command, separate from the seat's [`smart-compact`](../definitions.md#smart-compaction) policy, which reminds a busy agent to run this command on itself unless its turn finishes its work, and also compacts before messages to resting agents.

Put `--` after all flags before an `INSTRUCTION` starting with `-`.

The command refuses, printing the reason on stderr with empty stdout and exit `1`, when the agent:

- is compacting now, has a compaction being typed or awaiting its compaction, or has taken no user turn since its last compaction;
- already has a compaction queued and you passed an `INSTRUCTION`, since the queued command's text is fixed when it is queued;
- has no bound pane or no native compaction command;
- has no native turn-start hook (a plugin that declares no `turn_start` event), because RimZ could not guarantee a compaction never follows a compaction; use the native command in the agent's pane.

Each compaction is recorded as a message and an audit event, as an operator action rather than an automation assist.

#### `hibernate`

`rimz agents hibernate <TARGET>` hibernates one resting agent to free memory: it stops the provider, leaves RimZ's wrapper holding the pane, and prints the reclaimed bytes. The next [wake](../../guide/configuration.md#agent-hibernation) resumes the same session, or starts a fresh one when the saved conversation is gone.

Manual hibernation skips only the idle rest-duration threshold; it refuses with the reason and exits `1` when hibernation is disabled in config, or when the agent is already hibernating or still waking, is waiting for input, compacting, busy (a pending wait or a background command counts), or parked on a spend budget, is focused (an unreadable client view counts as focused), kept warm, or on remote control, has a message or a wake owed to it, has no live RimZ wrapper in its pane, has no session recorded yet or one that cannot be resumed, is a launched child, supervises a run, runs with session persistence disabled, or fails the check that its session would start again.
