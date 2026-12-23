# Subagents

Your agents already delegate. Claude hands a search to its `Agent` tool, Codex spawns a helper, and the parent gets back a summary instead of a window full of grep output. That is the right move: a filling context window costs more per turn and reasons less sharply, and a bounded side task is the cheapest thing to push out of it.

The provider's own subagent runs headless inside the parent's process. It has to be the parent's provider, it has no pane you can look at, and when it stalls or stops on a permission question, nothing reaches you. It has no deadline you set, and its work vanishes with the turn.

`rimz subagents` gives your agents the same move with a full agent on the other end. The parent hands a bounded prompt to a child and keeps working; the child runs in its own pane in your room, on any provider you have configured, under a deadline, with a card nested under its parent in the sidebar. When the work ends, the pane closes, the answer comes back to the parent, and the run record and transcript stay on disk.

RimZ offers one delegation route at a time where the provider supports it: an agent that can launch RimZ subagents, through the callable `rimz-subagents` skill or the `subagent` MCP tool that replaces it, and has at least one child it may launch has its native delegation tool switched off. A subagent profile and a [harness base](../reference/definitions.md#harness-bases) each count as a child. A launch on the [built-in harness base](../reference/definitions.md#harness-bases), such as a bare `rimz agents claude` with no base of your own, keeps the provider's route as its official program does. To keep the provider's own route, give the agent an explicit skills list without `rimz-subagents`. On Claude, Codex, Antigravity, OpenCode, Pi, and Grok, which RimZ hands its MCP server, the agent also needs an explicit [`mcps`](../reference/cli/mcp.md#the-mcps-profile-key) list that names none of `rimz-subagents`, `rimz`, or `*`, because an agent with no `mcps` is served the tool; `[agents] rimz-mcp-server = false` does the same for every agent. An agent whose profile writes `capabilities:` needs only to leave `rimz-subagents` out of that list. Naming `Agent` in `tools:` beside a blanket RimZ grant also keeps the provider's route, with a warning ([native tools and RimZ capabilities](../reference/definitions.md#native-tools-and-rimz-capabilities)).

Your agents run `rimz subagents`; you mostly do not. Your part is deciding which children exist and which agent may launch which, then watching and stopping them like any other agent in the room. This page covers that part in that order. Every flag the parent uses is in the [`subagents` reference](../reference/cli/subagents.md).

## What a launch does on your machine

A parent's `rimz subagents codex "map the auth call path"` uses the supervised background runner from the [scripting guide](./scripting.md#what-a-run-does-on-your-machine), with the flags chosen for the parent, the child tied to it, and time reserved for reporting at its deadline. In order:

1. It checks that the caller is an agent RimZ launched and not itself a child, that the parent's profile allows this child, that the child's reporting hooks are installed and trusted (for a [plugin agent](../reference/agent-plugins.md), that its manifest declares the turn events it needs), that the child would not start in your home directory (a parent started in `~` passes its home to the child; pass `--cwd <DIR>` or start the parent in a project), and that no provider folder-trust screen (Claude, Codex, Qoder, Antigravity, or Grok) will block the task. An inherited undecided project or a Codex folder saved as untrusted refuses; an explicit undecided Claude or Codex `--cwd` instead starts privately with file access to the target; a Codex projectless folder without a saved decision passes. RimZ never changes a saved-untrusted decision: trust the folder in Codex before a supervised launch. It also checks the room's daily cap and the provider account's day or month cap ([budgets](./budget.md)). A failure stops here, before a record or a pane exists.
2. It writes a durable run record under `~/.rimz/ws/<workspace-dir>/owned/runs/`.
3. It opens a pane running the child's own CLI, by default in the parent's checkout and channel, whatever directory the parent's shell has moved to. The first child splits to the right of the parent's pane (beside the whole stack when the parent's pane is in a stack, on either backend) and later ones stack beside it; a team member's children open in a `#<channel> subagents` tab after its own, in one collapsing stack. A sidebar jump expands that child's member. The stack keeps taking children while the expanded member can retain at least 10 content rows, then overflows to the next numbered companion tab. Pre-upgrade grids drain without taking new children. Overflow and unavailable placement use the same companion name. On the root channel the name is `<view> subagents`, or `subagents` when the caller's view is unavailable.
4. It prints the child's petname, such as `calm-fox`, and returns. The parent keeps working.
5. If the child's CLI exits with an error before it opens a session, RimZ waits three seconds and launches it again in the same pane, under the same petname and deadline, up to three times ([startup relaunches](./configuration.md#startup-relaunches)). Configuration refusals (exit 78), including OpenCode model checks, are reported without startup relaunches; explicit `--retries` still retries failed runs. A child whose parent has ended is not relaunched. The parent hears of a failure only when the last launch dies the same way, and `rimz stats` counts each relaunch as a `Launch retry`.
6. When the child's work ends, its pane closes. A child that can write files is told at launch to write its whole result to `<petname>.output` in its parent's temp directory, and RimZ takes that file as its answer when the work ends (a turn that ends with nothing in it gets one reminder in the child's pane, and the next such end answers `no response`); a read-only child (plan mode, or a `tools:` list without `Write`), and one on a provider that gets no [launch reminder](../reference/agent-support.md#the-wiring-matrix), answers with its final message instead. If it reaches its deadline, RimZ tells it to stop and report, allows five more minutes by default, then stops it and preserves its result so far as a partial response: the result file as it then stands, or a final-message child's last available assistant message. RimZ writes the first turn's non-empty response to `out/<parent>/<petname>.output` in the room's state directory as that child settles, even while siblings still run. Follow-up turns use `<petname>.2.output`, `<petname>.3.output`, and so on, so earlier answers stay readable. Once every child the parent launched has settled, RimZ parks one report for the parent's next turn boundary ([how results come back](#how-results-come-back)).

Nothing else moves. The child's session file lands where its CLI always writes it, and `rimz agents show @calm-fox` and `rimz transcript @calm-fox` read the run back after the pane is gone.

Children share their parent's checkout by default. No worktree separates their edits from each other or from the parent, so give an editing child files no one else is touching, or have the parent use `rimz agents -p --worktree` ([choose the right tool](#choose-the-right-tool)).

When a child needs files from another directory but should keep its current instructions, add `--add-dir <DIR>`. Claude and Codex grant file access without trusting that folder or loading its configuration. Repeat the flag for several directories. Antigravity opens each directory as an agy workspace, which loads its instructions and runs its hooks, and warns. Other kinds warn and launch without the grant; Codex refuses a directory you saved as untrusted. The child's reminder names the added paths, and follow-ups keep them.

A researcher may need no project instructions at all. Set `empty-dir: true` in its definition to give it a directory of its own under `~/.rimz/empty/`, keeping it in the parent's channel. On its first eligible launch, RimZ grants an undecided account's folder trust automatically if it can trust just that empty root. The profile flag is your consent; the stderr line names the account and provider file, and `rimz stats` keeps the grant. A saved-untrusted decision, an unwritable trust setting, a grant that would cover a wider folder, or a provider whose folder trust matches each directory separately outside Git (Grok) stays manual: RimZ prints an `empty-dir ignored:` notice and uses the parent's checkout. A failed write also falls back, naming its file and error; a dirty empty root refuses. The directory survives the child's exit and is reused for follow-ups, which never grant automatically. For an explicit one-off directory, pass [`--cwd <DIR>`](../reference/cli/subagents.md#launch-one-child), which overrides the profile setting. Or require the empty start with `--empty-dir`, even without the profile key: it refuses instead of falling back when the empty root is unusable. Beside `--cwd X`, it keeps X's lane but does not add X for file access unless `--add-dir X` is also passed. A Codex folder saved untrusted still refuses. The child stays in the same room either way.

## Give your agents children to launch

A parent can launch a bare harness (`rimz subagents codex "..."`) with no profile at all. A child profile is what makes delegation deliberate: a file under `~/.rimz/subagents/` that fixes the child's model (or sets `model: inherit` to follow the parent's provider and current model), effort, tools, and craft prompt, so the parent picks a job rather than composing a launch. Write `~/.rimz/subagents/explorer.md`:

```markdown
---
description: Maps the code a change will touch and reports paths, invariants, and test commands. Read-only. For wide searches the caller wants out of its window.
harness: codex
model: luna
effort: medium
tools: [Bash, Read, Grep, Glob]
---

Map the code the brief names and change nothing. Report each finding with its path and symbol.
```

```sh
rimz agents validate          # check every definition, subagents included
rimz subagents profiles       # what a child can be launched from
```

The format is the one direct profiles use ([profiles](./fleet.md#profiles-shape-an-agent-for-one-job)), with three differences. A child profile selects its runtime with `harness:` and a parent with `extends:`, where `extends:` accepts another child profile or a profile from `agents/` (checking `subagents/` first, and dropping `subagents`, `idle-compact`, and `keep-warm` when following a direct profile). A child profile may also set `model: inherit` (with or without `harness:`) so the child runs on its parent's provider and current model (supported for Claude, Codex, and Pi parents when a model is held; a parent holding no model runs on its harness base on any kind; unsupported parent kinds holding a model refuse with the fix to pass `model` at launch, and effort stays the profile's own). And the harness base still lives in `agents/`: a Codex child takes `~/.rimz/agents/codex.md`, or the built-in base without one, exactly as a direct Codex profile does. Every key and inheritance rule is in the [definition reference](../reference/definitions.md#chains-and-defaults).

Write the `description` for the parent, because it is how the parent chooses. The list RimZ gives the parent carries each profile's name and description and nothing else, since a model codename and an effort level do not tell it which child is cheaper or stronger. Say what the child does, what it will not do, and when to pick it.

A repository can also ship child profiles as Markdown files under `.rimz/subagents/<name>.md` ([project config](./configuration.md#project-config)), each gated by its own `subagent:<name>` trust item; once granted, repository callers and top-level `--subagent-profile` launches resolve them ahead of home and pack definitions while machine definitions keep seeing only machine subagents.

## Decide who may delegate

By default every agent may launch every child. A `subagents:` list on a direct profile narrows that:

```markdown
---
description: Read code and propose a plan
harness: claude
model: fable
tools: [Bash, Read, Grep, Glob, AskUserQuestion]
subagents: [explorer]
---
```

Omit the field and delegation is unrestricted; `subagents: [explorer]` allows only `explorer`; `subagents: []` allows none. A launch whose positional profile sits outside the list is refused before any record or pane exists; passing `--harness` (paired with `--model` or `--tier`) on a listed profile is allowed. A profile that sets any `subagents:` list cannot also grant the native `Agent` tool, so each agent delegates through one doorway or the other, and a child profile cannot set the field at all.

An agent that accepts [launch reminders](../reference/agent-support.md#the-wiring-matrix), including Qoder, learns its list at launch when its [skill policy](./configuration.md#skills) makes `rimz-subagents` callable: the children its profile allows, with their descriptions. When no entries are available, the reminder says no subagent profile is configured for it and tells it to do the work itself. An agent whose `subagents:` list is `[]` is neither offered `rimz-subagents` nor served the `subagent` MCP tool, and gets no Subagents paragraph. The paragraph points the agent at `rimz-subagents` for how to launch and collect; without that callable skill it gets no Subagents paragraph. Other providers get no paragraph and learn their list from `rimz subagents profiles`, which applies the same filter when an agent runs it.

## Share code navigation

A native language-server tool starts a full index for every agent and child, so a parent with three children can hold four copies of the same index over one checkout. A [shared language server](./lsp.md) gives them one instead: configure it once, launch as usual, and it starts at launch, or on the first query, if memory permits. A child joins its parent's shared server, including while dormant, and its launch reminder names it only when the child has the MCP `lsp` tool or its own [skill policy](./configuration.md#skills) makes `rimz-lsp` callable. Its queries can wake that server rather than starting a private index.

## Watch and answer children

A child is an agent in your room, so the [sidebar](./sidebar.md#the-agent-card) treats it as one, nested one level under its parent. The parent's card adds `⧉ subagents (N)` to its subagents and waits line, counting every retained child on the card, working or finished, of any round, with `✓ done (N)` (whenever at least one entry is finished) and what every child has cost pinned right; click it to list each working child with its state, the task it was given, and a second line with its model, tokens, elapsed time, and `↻ N` compactions when known. Each child's type wears the color of the provider running it. Once a child finishes, it draws on one line with its lead, name, headline (recovering the first usable prompt when no description or task remains), and cost only. A paneless launched child whose recorded session can resume (a real session id rather than a launch placeholder, a recorded worktree, and a provider that resumes that id) keeps a muted headline and reopens into the parent's subagent zone on click; provider-native children and paneless children whose session cannot resume draw dimmed and inert, so clicking one falls through to the parent card. The current round's finished children list unasked below the working bands (up to ten, newest finish first); overflow past ten, and resting children of earlier rounds once you send the parent a new prompt, sit in a done pile behind a `▸ +N done` line at the bottom of the open list; click it to list ten more, newest finish first. Once the current round is empty, the selected card keeps the same subagents and waits line with `✓ done (N)` and lists the ten newest unasked. Working children (including finished turns with background work running) always list. The parent's dollar figure already includes its children's spend, a launched child's from any round.

A child that stops on a permission prompt or a question flips to `? waiting` and reaches you the way any agent does: the cockpit counts it and your [notification handler](./notifications.md) fires. Answer in the child's pane. Its permission mode starts with its profile's `mode:`, a permission-mode cell, or auto. RimZ compares it with the parent's recorded mode after mapping both to the child provider's [supported modes](../reference/agent-support.md#permission-modes); an unrecorded parent counts as auto. Ask and plan parents therefore cap Claude and Codex children at that same mode. Pi has no permission system, so RimZ cannot restrict what Pi runs: under an `auto-approve` parent it clamps a Pi child's default to `auto-approve` (preserving the recorded ceiling for further children while still launching Pi without permission flags), and under any other parent mode it does not clamp Pi. RimZ prints a note when it lowers a higher supported default.

When an unattended child needs the same bypass of permission prompts as its parent, the parent can pass `rimz subagents codex "finish the task" --yolo`. This works only when the parent's recorded mode is yolo, normally selected with `--yolo` or a `mode: yolo` definition; Pi parents record yolo by default. Changing modes inside the provider does not change the recorded grant. Otherwise the launch refuses with that fix. A follow-up that would resume an ended child above the parent's current child-provider-mapped ceiling also refuses and asks for a new child. The [reference](../reference/cli/subagents.md#launch-one-child) lists the flags and the scoped-isolation note.

From your own shell:

```sh
rimz subagents list              # every child in the current channel, with its parent
rimz agents show @calm-fox       # one child's activity, context, and recent transcript
rimz transcript @calm-fox        # last 20 entries, after the pane has closed too
rimz transcript @calm-fox -n 0   # the whole run
```

`list` from a shell outside any channel shows every child in the room. It needs the room running, takes `--filter` terms as [`rimz agents list`](../reference/cli/agents.md#filter-the-list) does, and `-q` prints just the addresses. A child silent past the stall window reads `failed` there while the sidebar shows it under its parent's card, with how long it has been silent under its row. A child parked on a provider usage limit reads `paused` there while it can still resume, with the provider's message under its row. Once the park is spent, it reads `failed`; `RUN` reads `failed` once RimZ fails the run, which for most rate and spend limits follows within one sidebar refresh, and an overload park's run stays `running` until its deadline ([status reference](../reference/cli/subagents.md#list-children)). A reset alone does not guarantee continuation; automatic continuation depends on the configured [resume policy](./loops.md). Channel and `@all` transcript views leave children out, so read a child by its handle.

To try a subagent profile before any agent delegates to it, launch it as an ordinary agent:

```sh
rimz agents websearcher --subagent-profile -p "What changed in the Zellij 0.44 plugin API?"
```

RimZ reads the provider, model, effort, tools, and prompt from `subagents/websearcher.md`, opens the agent in a pane of its own, and prints its answer in your shell, as any [`rimz agents -p`](../reference/cli/agents.md#supervised-runs--p) run does. `rimz subagents websearcher` itself stays agent-only. The run tests the definition, not delegation: no parent card holds it, no parent permission mode caps it, the definition's `timeout` sets no deadline, no answer comes back to a parent, and the agent gets none of the reminder text a child gets, so its answers can differ slightly from a delegated run's. The [reference](../reference/cli/agents.md#launch-a-subagent-profile) lists what the flag refuses.

A child runs one prompt and is not built to read messages mid-run. To change what a child is doing, stop it and let the parent relaunch.

## How results come back

An [interactive peer launched by an agent](./fleet.md#manage-a-running-room) with `--report` (or a one-task `--stay false` peer without `--report=false`) reports through the same fleet message, while a staying peer keeps its pane afterward. Only its launcher's requested turns join the fleet. An open requested turn delays sibling results; a turn you type in an otherwise idle peer does not.

Each child's response file is available when that child settles, including when the parent checks on it with `rimz subagents wait`. A child that ends a turn with its report while it still waits on something (a `rimz shell` or `rimz watch`, its own children) keeps that report: a result-file child's file is taken once, as it stands when the work ends, and a final-message child's response file holds the report, then whatever the child said when it resumed work, even after a cache keepalive rather than a wake. The parent does not need to poll for a report: once every child it launched has settled or is held on a provider limit, RimZ parks one message for its next turn boundary:

```text
Type: SUBAGENT_REPORT
From: @rimz
Content:
All 3 subagents settled, responses total ~5.1k tokens, 96 lines:
- @naming: completed in 4m12s, task: "map spec/profile surfaces", response: /home/me/.rimz/ws/myrepo-f89e/out/planner/naming.output (~4.2k tokens, 84 lines)
- @runtime: completed in 5m3s, task: "inspect runtime behavior", no response
- @slow-reviewer: timed out after 33m; provider did not stop, task: "review correctness", partial response: /home/me/.rimz/ws/myrepo-f89e/out/planner/slow-reviewer.output (<1k tokens, 12 lines)
```

The report carries status and a file path per answer, never the answers themselves, so the parent decides how much of each to read into its window. Follow-up answers get their own rows and elapsed times; an earlier answer is not lost when a child answers again before its siblings finish. A parent that wants to know sooner where a child stands runs `rimz subagents wait <petname>`, which returns at once with the child's report row, or a still-running line while it works. Only an answer whose row it prints drops out of the report, while stopping a child dismisses all its answers. The path is the host path under every isolation; a scoped parent reaches it too. Every field of the report is in the [reference](../reference/cli/subagents.md#the-fleet-report).

While the parent rests waiting for that report, RimZ [keeps its prompt cache warm](./loops.md#wake-a-running-agent) with facts-only pings.

For a follow-up, the parent sends [`rimz message @child "next question"`](../reference/cli/subagents.md#follow-up-messages). The child answers in a new turn of the same session, and that answer comes back in the next report like the first one. A message that reaches the child's queue before it ends its current turn keeps that turn's run open instead: the child answers it in the same run, and the report carries both answers. A message sent after the child's run finished opens a new answer, and a [`rimz subagents wait <petname>`](../reference/cli/subagents.md#join-results-with-wait) started before the child opens that turn can print its previous row.

A parent that is itself a supervised run (`rimz agents -p`, or a scheduled task) can end its turn while its children work. Its run stays open and your script keeps blocking until the report arrives and the parent finishes.

## Deadlines, stopping, and cleanup

Every child has a work deadline: 30 minutes unless the parent passes `--timeout` or the child's definition sets `timeout:` (a reviewer that always needs longer can carry `timeout: 90m`), and the defaults are yours to change ([subagent launches](./configuration.md#subagent-launches)). Supported providers receive warnings ten and five minutes before it, so they can finish what is in flight instead of starting another investigation. At the deadline RimZ asks the child to stop and report. Five minutes later, a child still running is stopped and reports as `timed out`, with its result file as it then stands, or a final-message child's last available assistant text, marked as a partial response. The room enforces that limit whether or not anyone is waiting. Warning and stop delivery depend on the provider's hooks; the [deadline reference](../reference/cli/subagents.md#configure-the-deadline-ladder) lists support and overrides.

A child parked on a provider usage limit is not finished. While its park can resume, it has not failed and reads `paused` in `rimz subagents list`; a spent park reads `failed` ([status reference](../reference/cli/subagents.md#list-children)). With [auto-continue](./loops.md#auto-continue) on and the limit refilling within `harness.cache_keepalive_max` (default 6h), its run is held open until the refill, its deadline moved by the pause, and auto-continue resumes it then. A refill further out fails the run at once. Otherwise the run waits 10 minutes after the stop, so the child or you can continue it, then fails. A held child does not hold back its siblings' report, which carries a line saying when it refills. A failed run keeps why it stopped, and the parent's fleet report prints the provider's error, the refill time when RimZ knows it, and what the parent can do next ([reference](../reference/cli/subagents.md#a-child-paused-on-a-provider-limit)). A parent that messages the failed child before its limit refills, when nothing else stops the child resuming, gets the refusal back, naming when the limit refills, and nothing is sent ([follow-ups](../reference/cli/subagents.md#follow-up-messages)). The [parent's card parks too](./sidebar.md#the-agent-card). If you enable [auto-continue](./loops.md#auto-continue), it resumes the child, not a parent whose card is paused only because of that child.

A Claude Console API usage cap (`You have reached your specified API usage limits`) is not a park: the child reads `failed`, and its parent gets no `SUBAGENT_STALLED`. Its run fails at the error, so the parent hears through the run's report then, subject to the [fleet report's sibling and delivery rules](../reference/cli/subagents.md#the-fleet-report).

A launched child silent mid-turn, or still waiting to start its first turn, past the [stall window](./configuration.md#sidebar-rendering) shows `!` with `silent Nm` under its parent and stops counting as the parent's work, so the parent shows its own status; time it spends waiting on your answer or delegating to a live child of its own is not silence, a mid-turn child on a spent login window shows `paused`, and the count restarts when you answer. With [`harness.stall_nudge`](./configuration.md#stalled-team-nudge) on (the default), a mid-turn silent child gets one automated `STALL_INTERRUPT` at the stall window, and if it is still silent 60 seconds past the window its parent gets one `SUBAGENT_STALLED` message saying RimZ interrupted it once and when (or that it is still silent when no interrupt ran). A child whose first turn never started, or one stopped on a turn error that nothing will retry (one showing `failed`, or paused on an overloaded provider while auto-continue is off), draws `SUBAGENT_STALLED` at the stall window instead, distinguishing a first turn that never started or quoting the reason it shows. Setting `harness.stall_nudge = false` disables both the interrupt and the parent notice while keeping the sidebar mark. If the run ends before delivery, the notice is withdrawn and reads `canceled` in `rimz message show <id>`. RimZ interrupts a silent turn at most once and never stops a child's run because it is silent; the deadline and explicit stop still apply ([notice and once-per-run rule](../reference/cli/subagents.md#a-child-silent-past-the-stall-window)).

Interrupting a child in its pane (Escape) does not end its run at once: the run stays open for 60 seconds, and a prompt you type in that time continues the same task on the same deadline. With no new turn by then, the report lists the child as `canceled`; after the child's deadline stop has gone out, it runs to the kill instead and reads `timed out`. A Claude child's interrupt reaches RimZ when the RimZ mod reports the end of its turn, a moment after the Escape. In a session without the mod it waits for the sidebar's next read of the child's transcript or for Claude's next statusline run, whichever comes first; the statusline runs at the account's `statusLine.refreshInterval` when one is set and otherwise at Claude's next render trigger. Its 60 seconds count from the Escape either way, but without the mod they may end later.

To stop a child yourself, stop it like any agent. The parent's report lists it as `canceled`:

```sh
rimz agents stop @calm-fox
```

Stopping a parent, with `rimz agents stop` or `rimz teams stop`, stops its live children first. A parent that ends any other way takes its children with it: each child watches its parent and cancels itself when the parent's session ends, and the room sweeps up any child still running ten minutes after its parent ended. Either way the child's run reads `canceled`, with `its parent agent ended` beside it in the report, `rimz subagents list`, and `rimz subagents wait`.

For work that must outlive its launcher without reporting back, use a [no-report peer run](../reference/cli/agents.md#supervised-runs--p): `rimz agents <spec> "<prompt>" --stay false --report=false`.

A child launched with `--keep` holds its pane after it finishes, for you to read, until its parent ends. Press Ctrl-C in the held pane to close it sooner without declining the answer. While the provider is running, Ctrl-C remains the provider's own interrupt.

What remains after a child ends is its run record under `~/.rimz/ws/<workspace-dir>/owned/runs/` and the session file its CLI wrote, so `rimz agents show` and the parent's `rimz subagents wait` still read the outcome. The answer files outlive the room; `rimz gc` removes one once it is 7 days old and no run record names its agent, and `rimz reset --hard` at once. There are no `subagents restart` or `subagents resume` verbs. [`rimz agents restart @child`](../reference/cli/agents.md#restart) restarts a live child from the profile it launched with, in its own pane, and it is still a child that [cannot delegate](#children-cannot-delegate). When the session resumes, the child's open run carries on, so its parent's report carries the answer it gives after the restart, and the parent gets one `SUBAGENT_RESTARTED` message unless it ran the restart itself. A fresh restart, or `--no-continue` (or a blank `[resume] auto_continue_text`) on a child stopped mid-turn, fails the run with a reason instead. [`rimz agents resume @child`](../reference/cli/agents.md#resume-one-closed-session) reopens an ended launched child into its live parent's subagent zone without queuing a message (or focuses it if it is already live). Its parent can also continue an ended child's session by [messaging it](../reference/cli/subagents.md#follow-up-messages), where the provider supports resuming. Beyond that and the [startup relaunches](./configuration.md#startup-relaunches), RimZ does not relaunch ended work: to run the task again, the parent launches the same profile and prompt. [Rebirth recovery](./configuration.md#resume) restores root agents but not children, and reports a child whose run was cut off as canceled to its parent.

## Children cannot delegate

A child does its assignment itself. RimZ refuses any `rimz agents`, `rimz teams`, or `rimz subagents` launch from a child, tells the child so in its prompt, and switches off the provider's own delegation where it has a verified switch: Claude's `Agent` tool is denied, Codex's native agents are disabled, and OpenCode's built-in subagent tool is removed. Other providers keep their native tools. The child's [skill view](./configuration.md#skills) also withholds model invocation of `rimz-subagents`, `rimz-agents`, and `rimz-teams` where supported, even without a profile skill list.

That keeps delegation one level deep. A parent's children are the whole family, the sidebar shows them all under one card, and stopping the parent reaches every one. For the same reason `[agents] max-chain-length` does not count subagent launches; it limits agents launching peers, below.

## Choose the right tool

- **A provider's own subagent is right for a quick lookup you never need to see.** It is fast, runs inside the parent's process, and costs no pane.
- **`rimz subagents` is right for a bounded task you want visible or durable.** Reach for it when the task should run on another provider, needs a deadline, might stop to ask you something, or produces a result worth keeping after the turn.
- **`rimz agents -p` from an agent is right when the child needs a control `subagents` leaves out.** A separate worktree, `--stdin`, `--verify`, and `--retries` are there ([scripting](./scripting.md)). The result is an independent peer with its own top-level card, joined with `rimz agents wait`, and it counts toward the launch chain, which stops at three successive agent-started launches by default ([`max-chain-length`](./configuration.md#agent-launch-chains)). A `--stay false` background peer left unjoined comes back in the parent's report unless `--report=false` drops it. To replace your own session rather than delegate, use `rimz agents molt`: it keeps the generation and is unavailable to subagents.
- **A [team](./teams.md) is right when the work needs rounds.** A child answers once and is finished; team members keep their windows open and talk back and forth.
- **[`rimz message`](./messaging.md) is right when the task belongs to an agent already running.** It hands the work over without starting a fresh turn.

## See also

- [Subagents CLI](../reference/cli/subagents.md): every flag the parent uses, the `fanout` task format, the report fields, and the pane placement rules.
- [Definition reference](../reference/definitions.md): every key a child profile accepts, and the `subagents:` list rules.
- [Scripting](./scripting.md): the supervised run every child is, and the `rimz agents -p` peer launch.
- [Sidebar](./sidebar.md#the-agent-card): how children render under their parent's card.
- [Subagents internals](../internals/harness/subagents.md): parentage, the watchdog, and how the report is composed.
