# Design

RimZ is the harness layer for agentic coding: one human, a fleet of coding agents, one room per project. The room is a Zellij or tmux session with a sidebar that reads the whole fleet at a glance. Underneath it, one CLI carries every event into a durable store, so the room survives detach, reload, reboot, and reattach from anywhere.

Leverage over a raw model call accrues in layers: prompt engineering, context engineering, harness engineering, loop engineering. A harness is everything wrapped around one agent run: the tools, guardrails, feedback loops, and observability that make it reliable. A loop is the control structure above that: act, observe, decide, repeat, driving runs toward a goal unattended.

RimZ supplies the primitives those two layers build on (fleet observability, one uniform interface over every agent, durable messaging, supervised runs, scheduled wakeups) and touches nothing else. Your terminal, your multiplexer, the stock agent CLIs, and the official apps all keep working as they are. The harness and loops you compose on those primitives stay yours, with their own policy and credentials.

The problem RimZ answers is attention. A fleet emits far more than one person can read (prompts, tool calls, completions, failures, token burn, rate-limit stalls). RimZ turns that wall of activity into "this pane, right now, needs you," and otherwise stays quiet. A good harness spends your attention only where a run needs a human, and a good loop removes the need for it between runs; every choice below serves that economy.

> **Invariant.** RimZ routes your attention: it surfaces which agent needs you and takes you straight to its pane, where you answer in the agent's own UI.

## Triage at a glance

The sidebar is a presence and attention map: one row per live pane, enriched from the store, grouped by worktree. One glance answers what is working, what is blocked, what errored, and what it is costing, and keeps answering as the fleet grows.

- The column arrives triaged. Inside a group, asks and failures lead newest first; calm and parked cards follow in hot, cooling, and archived bands, newest birth or recovery first within each. Prompts, clean finishes and read receipts do not change that ordering stamp. A row turns unread the moment it needs you (`waiting`, `failed`, `paused`, `success`) and stays marked until you focus it. Exactly one row is ever in motion, so the eye lands where to go next.
- Two symbols carry every call for attention: `?` needs your answer, `!` needs a look. They differ by shape, so the signal survives `NO_COLOR` and color-blind eyes; color only reinforces. The fixed cockpit line (`? 2  ! 1 …`) compresses the fleet: a row of zeros means nothing needs you, skip the scan.
- Five states cover every agent (`running`, `waiting`, `idle`, `success`, `failed`), plus the display-only `paused` for provider-limit parks and `sleeping` for an agent at rest on a wait, with short-lived heads (thinking, compacting, delegating) riding `running`. A context meter, token totals, live dollar cost, diff stats, and last-activity age ride the rows; the provider dashboard carries the pace, its 5h/7d budget bars draining in real time.
- Presence is live and facts are durable. A row exists because a pane runs right now and clears itself when the agent exits; everything the agent did stays in the store. Stats enrich display; the store and explicit events decide state and correctness.

The glyph legend and rendered frames live in [the interface reference](./docs/interface/sidebar.md), the ranking and presence mechanics in [sidebar.md](./docs/internals/sidebar/sidebar.md), and the reader's guide to the column and its ranking in [the sidebar guide](./docs/guide/sidebar.md).

## Answering in the agent's own UI

The moment an agent asks to run a command is the moment a human can stop something destructive. RimZ keeps that moment in the agent's own UI and spends its effort getting you there fast. A blocking prompt (a permission request, a plan approval, a question) reaches RimZ through the agent's hooks and sets the agent's `waiting` state. The hook returns the agent-native neutral no-op, so the prompt stays on screen exactly as the agent rendered it. The sidebar then routes you there: the row turns `?`, notifications fire, and focusing the row lands you in the pane. Your answer clears the state through the same lifecycle channel, and the transcript keeps the question and the answer. An opt-in, local-only `auto-approve` mode on eligible adapters keeps the same neutral hook and, while a room's sidebar host is running and once a fixed 5 minutes have elapsed since the latest of the prompt's open time, host observation start, and (on Linux) last pane focus (with no pane input since it opened, and off Linux with no client visit while it is open), presses once-allow through the shared pane-answer path, recording an assist and a RimZ-origin transcript answer. The delay outlasts Claude's own 2-minute refusal of an unattended safety-check prompt, so that refusal comes first. The state machine and clearing edges live in [model.md](./docs/internals/agents/model.md).

## A fleet run like a team

A channel is a named lane where a human and a few agent colleagues work one line of work. It is backed by a bare name, a Git worktree, a team launched in place (named after the team), or the room's directory itself (`root`). Spawning separates three independent choices: agents (which tools), layout (the shape on screen), and channel (which lane). So a planner-and-reviewer pair in any lane is one command.

- A member is addressed as `@handle#channel`: `@claude` the kind, `@planner` the role, `@swift-otter` the one instance, `@all` the lane. Addresses resolve against live presence: one match delivers, many list the handles to pick from (or `--all` fans out), and `--create` launches the member straight from its address. Identity stays light on purpose, enough to name who needs you; the weight is on the cooperation inside the lane.
- `message` reaches a member in either tense: `--steer` types into the live pane now, the default delivers at the next open turn, `--schedule` sets a delivery floor, and `--on done|any` picks the boundary gate. Every mode routes through the one pane-send primitive and records an audit event that omits the message text.
- Automation is a teammate. `rimz agents … -p` drives one member headless: cron, CI, or a script launches the turn, reads the answer or a stream, and branches on the exit code, through the same hooks, store, and pane path an interactive member uses.

The launcher and address grammar live in [fleet.md](./docs/internals/harness/fleet.md), the delivery gates in [messaging.md](./docs/internals/harness/messaging.md), and the supervised-run machinery in [scripting.md](./docs/internals/harness/scripting.md).

## A programmable room

Everything reaches the room through one CLI, and agent hooks are simply its primary callers: `rimz message` reaches any member, `rimz agents -p` runs a supervised turn and returns its answer, and `rimz pane capture` and `rimz pane send` read and type into any pane. Anything you do by hand, a script can do through the same commands: a CI gate messages a reviewer agent, a cron job launches a nightly turn and branches on its exit code, a notification handler wakes a command the moment a row needs eyes. This surface is where harness engineering lands. Permission posture, guardrails, and self-correction wire up as your own commands over these primitives, enforced by the room rather than asked of the model.

Loop engineering composes those primitives into a routine. `rimz loop` runs a command, often an agent launch, on a clock (interval, cron, or once at a time), on a signal, or when a condition on the room's state holds. Notification handlers turn `waiting` and `failed` rows into desktop alerts, bells, or command wakeups you build on. The message system carries text between members, by default at safe turn boundaries. The intelligence behind a loop is yours: a bounded script, a smarter model, or another agent through the same harness ([loops.md](./docs/internals/harness/loops.md)).

## Built on what you already run

- Zellij and tmux own panes, sessions, attach/detach, and scrollback. RimZ drives them through a thin backend seam, and its room keymap is yours to pick and rebind ([keymaps](./docs/reference/keymaps.md)). The store, CLI, and sidebar model are identical on both backends; core behaviour uses only primitives both share.
- Durable state is a directory of flat files written with atomic temp-file-plus-rename: no daemon, no database, no schema to migrate. It survives detach, reload, and reboot, travels over SSH, and reads with `cat`.

## Invariants

Each line is a decision a reader might challenge, with the reason on the same line.

- **Only agents ask.** Whatever reaches the user is an agent asking in its own pane: urgent through the agent's own question or failure (`?`, `!`), deferred as a living agent left idle. Automation never holds the user's attention itself: every workflow edge ends the run or leads to an agent, and `workflow validate` refuses one that reaches the user. No automation surface moves, with two named exceptions:
  - The banked reset-credit marker in a provider block may breathe, only while an agent on that account is stopped on a limit and a credit is worth redeeming. What it points at is a command the user runs (`rimz accounts redeem`).
  - The paste upload row above the sidebar footer may move, only while a transfer the user started from `rimz remote connect` runs. Its one hint is the user's own cancel key.
- **Shared language servers are on-demand enrichment.** Off until configured, one server serves each checkout/server key read-only, bounded by agent leases, memory pressure, and idleness. Required policy gates launch admission, not agent survival after a server stops ([language servers](./docs/internals/lsp.md)).
- **One root, one room.** A workspace root (a git repo whose worktrees group inside the room, a project-marker directory, or any directory, `$HOME` and `/` included) maps to one workspace, one mux session, one store, and one live backend. A room is held while a sidebar pane or a live supervisor lives: a second birth is refused regardless of backend or session name, even when the other backend cannot be queried. Once neither lives, the room is unheld; an attach relaunches its sidebar only if no other room holds the workspace. Separate RimZ homes are separate room domains. Ten agents across five branches stay scannable as one room, and a headless box with no source control gets the same room.
- **A pane's workspace is the session it lives in.** Session birth pins the workspace identity into the mux environment, and commands honor the verified pin before re-deriving from cwd, so an agent in a nested repo still writes to the room's store. Overlapping rooms are legal, and a deliberate per-repo room stays one `rimz start` away.
- **The store owns durability.** Agent state and event history outlive detach, sidebar reload, sidebar crash, and no-client mode; the sidebar renders the store, and correctness lives one layer down.
- **A reborn room offers its fleet back.** After a reboot or mux crash, RimZ offers to re-seed prior agents from the durable rollup, each in its own tab and a named team in its layout, restored idle (`claude --resume`, `codex resume`, `pi --session`). The prompt defaults to recovery, non-interactive starts recover, and agents you closed deliberately stay closed. Continuity is RimZ-owned: the transcript with asks and answers is durable, and the provider's own resume rides on top as best-effort enrichment.
- **One default account per provider per room.** A room launches each provider's new agents under one account: pinned by `rimz accounts use` or `rimz start --account`, or followed live from the trusted project's selection, then the machine's, then the provider's own home. `rimz agents --account` runs one fresh launch on another. Every recorded session keeps its own account across restarts, resumes, forks, and room rebirth; only an explicit `--account` moves a session, and a resumed conversation never crosses outside its history pool. The provider's own account and every shared account read one history, so `--account` can move a conversation between them; a standalone account keeps its transcripts in its own home.
- **One view-model, many renderers.** The `rimz sidebar snapshot` JSON is the shared view-model; the native pane and CLI listings are projections of it, and any future renderer joins the same way. None owns state; none gates correctness.
- **Degraded frames say so.** The sidebar keeps the last good snapshot and pins a labeled banner with cause and age. Banners, the trust state, and `rimz doctor` are where RimZ reports what it cannot currently vouch for.
- **Interactive attach is opportunistic.** `rimz` enters the mux only when stdin/stdout are TTYs and the caller is not already inside it; non-interactive callers get a printed attach command, and explicit flags override.
- **Loop engineering is explicit.** A notification handler or scheduled loop runs only where you wire it, and owns its own credentials and policy. Handlers and machine loops live in per-machine config; a project loop travels with the repository and stays inert until trusted and enabled on that machine.
- **Pane I/O is explicit, and it enriches rather than decides.** `pane capture` and `pane send` are public primitives for humans and scripts, and `message` routes human-authored text through the same send path, delivering by default at an open turn boundary and held while the agent waits on your answer. Pane contents and transcripts decorate rows; the store, hooks, and explicit events decide permissions, state, and correctness.
- **Official launches are recognized.** A provider's official program reads as its agent whether the user types it in a room pane or RimZ launches it through its wrapper, because RimZ can only route attention to an agent it sees, and a user should never have to launch through RimZ, or rename a binary, to be seen ([recognizing a hosted CLI](./docs/internals/agents/instances.md#recognizing-a-hosted-cli)).
- **Headless works.** Hooks and `rimz agents -p` run with no sidebar and no attached client; the sidebar is a UI over a workspace that runs fine without one.

## Non-goals

- A cloud control plane or cross-workspace orchestrator: one project, one room.
- An agents-only control surface: humans and scripts drive the room through the same CLI an agent's hooks use.
- Built-in answer policy: RimZ gets you to the prompt; outside the opt-in, local-only `auto-approve` delayed once-allow mode, anything that answers for you is yours to build on the public primitives.
- Process resurrection across host restart: the store survives a reboot; running sessions belong to tmux-resurrect, Zellij resurrect, systemd, or another supervisor.
