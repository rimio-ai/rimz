# Messaging

To hand work to an agent that is already running, you switch to its pane and type, or you script the same keystrokes: `tmux send-keys -t %3 'rebase on main first' Enter`. That works, and it leaves two gaps. You have to know which pane holds which agent, and the text arrives the moment you send it, landing in the middle of whatever the agent was doing.

`rimz message` writes into the same pane through the same primitive and closes both gaps. You address the agent by handle, and you choose when the text lands: when its current turn ends, right now, or no earlier than a time you name.

Every send becomes a durable record before a byte reaches the pane. A busy agent, a room you close and reopen, or a failed write all leave a record you can read back, with the outcome on it, so nothing you send disappears quietly.

For a [plugin](../reference/agent-plugins.md) agent that does not declare turn starts, type in the agent's pane: `rimz message` refuses to send there, because RimZ cannot confirm that a message arrived.

Messages also wait for recent input to the receiving pane, until 30 seconds after the last counted input (or, on Linux under Zellij, briefly while an uncorroborated input is checked). On Linux, RimZ uses the terminal's input-read time, counts an advance only while a client views that pane, and keeps the hold after you leave it. On other platforms, the hold follows the last input of clients currently viewing the pane. The receipt says `held`, names the message and retry time, and `rimz message show <id>` explains the hold. Steer and interrupt wait too and retry as themselves after the pause; `--steer --force` still waits, while `--interrupt --force` goes through, and so does a cache keepalive sent 30 seconds before the cache expires. Set `harness.typing_hold` to another duration or `off`. A draft untouched longer than the hold can still be joined to the message: RimZ never reads your composer. Explicit `pane send` and `answer` do not wait.

Linux terminal times are coarse, in eight-second blocks. RimZ excludes advances within eight seconds after a client arrives or RimZ writes to the pane. Switching panes, losing or regaining terminal focus, and opening or closing RimZ's palette without typing do not raise the pen. A pane or terminal-focus round trip between observations (about a second), a popup you open yourself, or a Zellij focus report within about a second after real input can still count. A first key after quiet can take up to eight seconds to count; continuous typing immediately after an arrival or a RimZ write can take up to about sixteen seconds (about twelve on average). A message can land during that gap. With the default hold, protection ends about 22 to 30 seconds after the last key.

```sh
rimz message @claude "add coverage for the expiry edge cases"     # parks: lands when @claude's turn ends
rimz message --steer @claude "stop: the parser test comes first"  # writes into the live turn now
rimz message --schedule 60m @codex#feat-a "run the smoke test"    # no earlier than an hour from now
rimz message @all "freeze new work; I'm cutting a release"        # everyone in your channel
```

The same command serves you, your scripts, and the agents themselves: a running agent hands work to a teammate with the line you would have typed. `rimz msg` is a shorter spelling of it, and of every subcommand below.

If you leave the target off a send, RimZ refuses it and shows the command to use instead. Bare `rimz message` still reads your lane's messages; put inbox flags after `list`, as in `rimz message list --json`, rather than on the send form.

When an agent messages a [peer it launched](./fleet.md#manage-a-running-room) with `--report` (or `report: true`), the new turn reports its result back automatically; a peer launched without `--report` stays silent on later turns too (use `--reply-wanted` when you want it to message back on its own, or `rimz agents wait` to read its answer). A steer into an already-running turn opens no separate report. Text you type during a launcher-requested turn becomes part of that turn's final answer; if the peer was waiting for its own children, your turn can finish that pending request too. A provider that omits prompt text from its turn-start hook cannot start a new report from that message.

## Address an agent

An address is `@handle[#channel]`. The handle names who; the optional `#channel` names which group of agents. Leave the channel off and RimZ uses the one your pane sits in.

A handle resolves through the shortest unique name for a running agent:

- **`@codex`** is a kind. It reaches the one Codex in your channel, and is ambiguous only when several share it.
- **`@planner`** is a profile or team role you defined in Markdown, so it reaches the right member wherever its pane sits.
- **`@leader`** is the live leader of the team cohort in your channel (or `@leader#feat-a` in another channel), without needing to know what role or profile leads that team. It always resolves to one live member and never fans out or creates.
- **`@swift-otter`** is the pet name RimZ gives every launch. A handle column shows it in place of a kind that is not unique enough, and receipts, refusals, and warnings print it beside a handle it differs from, as `@coder (@swift-otter)`, and tables such as `rimz agents list` show it in a `NAME` column beside the handle; either one addresses the agent. The ordinal `@codex-2` remains typeable too; either names one specific instance.
- **`@all`** is every agent in the channel, minus the caller when an agent sends the message.

The `@` sigil is required, so a stray word never reaches an agent: `rimz message coder "…"` fails with ``agent target `coder` must start with `@` (try `@coder`)`` rather than guessing. A raw pane id (`tmux:%1`, `zellij:terminal_3`) is the one address that needs no sigil. Handles are minted when an agent launches, and [the agents guide](./fleet.md) covers how kinds, profiles, and team roles become them.

**Reach across channels with `#channel`.** `@codex` reaches the Codex in your current channel; `@codex#feat-a` reaches the one working the `feat-a` worktree from anywhere in the workspace. Use `rimz message @codex#root "…"` to reach the project's root channel. An agent keeps its card's channel even when it runs a command from the main checkout, so changing directory does not accidentally address another channel. The flags `--channel <name>` and `--worktree <name>` are the same restriction in flag form, and conflict with each other.

## Channels

A channel groups the agents working one line of work inside a room. The sidebar honors an agent's channel first; unstamped panes join the place they work in, including a marked worktree's channel from any subfolder. An address targets a channel with `#channel`, and RimZ keeps that channel when it restores the room, opening each non-team agent in its own tab and each named team in its declared layout. Your pane always sits in one, which is why a bare `@codex` scopes to it and you only reach across when you name another.

A channel is never created or removed on its own: it is derived from what backs it, and it exists for as long as that does. A `#name` comes from one of four places:

- **A Git worktree.** Every agent working an isolated worktree shares that channel, named for the worktree ([worktrees guide](./worktrees.md)).
- **An explicit `--channel`.** A launch with `--channel design` puts its agents in `#design`, a lane with no branch and no directory behind it. It lasts while agents run in it.
- **A team in place.** A named team launched at the room root gets a channel of its own, named after the team: `rimz teams forge` at the root runs in `#forge` ([teams guide](./teams.md)).
- **The checkout.** Agents with no other channel take their checkout's own channel: `#root` anywhere under the project root, a worktree's channel anywhere inside it, and a group of its own for a directory outside both. `#root` is the root's only name: the project's directory name is an ordinary channel name and does not reach the root's agents.

An agent's channel is decided once, when it launches, and it keeps it through restarts, forks, and resumes. A child launched without flags joins its parent's channel; launched into another checkout with `--cwd`, it joins that checkout's lane instead.

```sh
rimz agents claude --channel design "draft it"   # launch straight into #design, in a tab of that name
rimz message @planner#design --create "plan it"  # reach into it; --create launches one if none is there
rimz agents list --all                           # every lane that has agents, with who is in each
rimz worktree list                               # every worktree lane, with or without agents
```

A `--channel` name takes ASCII letters, numbers, `_`, and `-`. Channels and checkouts share one namespace: `--channel auth` is refused while a worktree named `auth` exists, except inside that worktree, where it is the worktree's own channel; `--channel root` at the project root is the root channel and is refused anywhere else; a name live agents hold in another checkout is refused until they end; and both `rimz worktree new auth` and a launch that would create worktree `auth` are refused while live agents hold channel `#auth`. How channels render on screen, with their headers and groups, is [the sidebar guide](./sidebar.md); the launch flags are in [cli/agents.md](../reference/cli/agents.md#channel-worktree-and-placement).

## Park, steer, interrupt, or schedule

**Park for the next turn boundary.** This is what a send does with no flags at all. The text holds until the agent finishes the turn it is working on, then lands at the boundary, so it never types into a turn in flight. It does cut short one kind of work: an agent blocked in `rimz agents wait` or `rimz teams wait` has not ended its turn, so the wait stops with exit `75` and tells it a message is queued; it ends its turn and the text lands ([the message stop](../reference/cli/agents.md#wait)). Use it to hand off follow-up without watching for the agent to free up. The default gate, `--on done`, waits for a finished turn: one that succeeded, went idle, or ended with the agent waiting on a timer or watch it armed. `--on any` releases the text after a failed turn too. A recoverable provider rate limit, spend limit, or overload is `paused`, so both gates hold the text. Once that pause can no longer resume, the card shows `failed` and `--on any` releases the text; `--on done` still waits. A RimZ budget park keeps both gates closed. When the provider refuses the agent's model on its account, the card shows `failed` with the provider's sentence and every message waits, `--steer`, `--interrupt`, and `--force` included, until the agent's model changes or a turn on that model and account succeeds. Once another agent's success on that model clears the refusal, the refused agent itself still waits for its own next turn or a model change; `rimz message show` says which. `rimz pane send` and `rimz answer` still type into the pane.

```sh
rimz message @coder "open a PR summary once tests pass"   # waits for the turn to end, then delivers
rimz message --on any @coder "report back either way"     # also delivers after a failed turn
```

Either way you get a receipt. It says whether the text went in now or is queued, and when a busy agent caused the queue it names the status and hands you the command that overrides it:

```console
$ rimz message @coder#probe "open a PR summary once tests pass"
queued for @coder#probe (@spry-ridge) (msg_4foffo1a) — @coder#probe (@spry-ridge) is running; send now: rimz message steer msg_4foffo1a

$ rimz message @reviewer#probe "draft the follow-up plan"
sent to @reviewer#probe (@upbeat-ridge) (msg_n3h2s33g)
```

Nothing is locked in until it lands: `rimz message cancel msg_4foffo1a` stops a message still waiting, and `rimz message steer msg_4foffo1a` promotes that exact record past its gate.

Other receipts name the opening time, the first unmet `--after` or `--when` condition, the blocking message id, or the missing live pane. A resumed provider gets a receipt saying it is starting, and a hibernating agent whose last wake was refused gets one saying when it is tried again. A parent's follow-up to its ended child instead names the registration deadline and says it is queued while the child resumes; the three-second pane-bind check never discards it. When a prompt owns the input, the receipt says your text will not be read until that prompt is answered and points to `rimz asks show @coder` and `rimz answer @coder <choice>`. `message show` gives the same pair of commands for that blocker.

**Steer the live turn.** `--steer` writes into the live turn once the typing hold clears, so you can redirect it mid-thought without joining someone's active draft. If RimZ is already writing a command, message, or answer to that pane, steer waits up to 30 seconds for that write to finish, its submit key included, rather than inserting text halfway through it. The text goes in with the keys the agent reads as send now (Enter, then Ctrl+X and Ctrl+S a second later on Claude Code, Enter then Alt+M a second later on Antigravity, Enter then Enter a second later on Grok, Enter on the others), where a plain message waits for the turn to end. On Claude Code, Antigravity, and Grok the Enter submits the text before the send-now chord, so if the chord does nothing the message still waits behind the turn instead of sitting unsent in the composer ([message keys](../reference/agent-support.md#message-keys)).

```sh
rimz message --steer @claude "stop: rebase on main first, the parser moved"
```

Steering an agent that has no live pane yet parks the text instead of dropping it, and delivery follows once the pane appears.

**Stop work that is no longer wanted.** Typing a correction into a busy pane does not stop its current tool call. Use `rimz message --interrupt @claude "stop: the user changed direction"` when that work should be canceled: RimZ presses the agent's interrupt key (Ctrl+C on Grok, Escape on the others), waits up to five seconds for its card to show the turn stopped, then types your prompt and sends it as a fresh turn. Text typed before the stop can be lost, which is why the prompt waits for it. If the stop does not show in time, RimZ sends the prompt anyway and warns that the turn may still be running; [interrupt receipts](../reference/cli/message.md#when-a-message-lands) explain how to check. Escape puts text the agent had queued back into its composer on some agents, so your prompt can go out joined to it, and Codex's open question editor takes the prompt as its answer. An agent that is already resting just receives the prompt, with no interrupt key. Use `--force` to send the interrupt key and the text even at a native prompt waiting for input. Keep `--steer` for a correction that can wait behind the current tool, and plain `message` for follow-up at a turn boundary.

**Schedule a floor under delivery.** `--schedule` holds the text until a wall-clock moment: a duration in `s`, `m`, `h`, or `d`, or a 24-hour `HH:MM` time in your configured timezone, with a time already past today meaning tomorrow. The time is an earliest-delivery floor, not an appointment: once it comes due the message parks like any other and lands at the next boundary that takes it. A scheduled message stays out of the queue until it is due, so it never blocks later text to the same agent.

```sh
rimz message --schedule 90m @coder "kick off the nightly integration run"
rimz message --schedule 07:30 @planner "draft today's plan from the open issues"
```

**Let stale text lapse.** Some text is only worth reading soon, or only if nothing else reached the agent first: "if you are still idle, pick up the flaky test". `--ttl` gives the message a lifespan (`s`, `m`, `h`, or `d` after the send), and `--unless-prompted` withdraws it once the agent takes any other prompt, yours or one RimZ types. A withdrawn message never reaches the pane: it reads `canceled`, `rimz message show <id>` names the condition that broke, and no undelivered notice goes back to the sender. RimZ puts the same kind of condition on its own text, so a keepalive, a continue, or a stage notice that no longer applies is withdrawn rather than typed.

```sh
rimz message --ttl 30m @coder "if the build is still red, bisect it"
rimz message --unless-prompted @planner "nothing new from me; carry on with the plan"
```

## What a send does to your machine

Every delivery is the same short sequence against your own multiplexer. RimZ appends the record to `~/.rimz/ws/<workspace-dir>/records/messages/messages.jsonl`, resolves the handle to one live pane, and takes that pane's write lock so no other RimZ write interleaves. Then it pastes the text as one bracketed paste, marks the record `sent`, and presses the agent's submit keys as separate keys: Enter on most agents, the agent's own key where it queues or sends differently ([message keys](../reference/agent-support.md#message-keys)). `rimz pane capture @coder` shows you the result in the agent's own composer. Nothing reaches the agent by any other route: no API call, no provider-side injection.

A durable record is not a delivery guarantee, and the record is where a failure shows up. A delivery that fails repeatedly before anything reaches the pane ends `abandoned`. A prompt that reaches the pane but that the agent's reporting hooks never confirm is retyped up to three times and then marked `timed_out`; a compact command in the same state is never retyped at all, since repeating `/compact` can discard the context it was meant to save.

## Why a parked message is still waiting

The agent card's `↧ N` counts open messages that are due, from every sender, not messages guaranteed to send now. Future schedules and conditions not yet recorded as met do not count; other delivery gates can still hold counted messages. A `✎` on the same card means a message sent here now would wait for recent input to stop. These appear as `󱃚 N` and `󰏫` with Nerd Font glyphs.

A parked message delivers the moment the agent can take it, which means all of these hold:

- No recent counted input to its pane (or, on Linux under Zellij, pending input check) keeps the typing hold active.
- Its `--schedule` floor has passed and every `--after` and `--when` condition is met.
- It is first in line for that agent. Messages to one agent deliver oldest first, with three exceptions: a cache keepalive sent 30 seconds before the cache expires goes ahead of everything queued (so a held message cannot let the cache go cold), a queued compaction command goes ahead of waiting prompts, and a compaction continue waits behind every other ready message. Scheduled and condition-held messages step out of line until they are ready. A request the provider refuses for a usage limit, after a prompt typed or delivered or after a tool result, is no request: it leaves the cache's expiry where the last request that ran put it.
- The agent is not [compacting its context](#compact-before-the-message-lands), and its status opens the `--on` gate.
- No open prompt in its pane is holding the input. A question owns the agent's next input until it is answered, and `--force` sends past one.
- A live pane exists to receive the text, and the agent's [reporting hooks](./setup.md#install-agent-hooks) are installed and trusted (or, for a [plugin agent](../reference/agent-plugins.md), its manifest declares the turn events it needs), since a turn end is how RimZ learns the turn finished. A send that would park for an agent without them is refused up front.

`rimz message show` names the first unmet condition and the command that clears it, so you never have to guess why a message is still sitting there:

```console
$ rimz message show msg_4foffo1a
msg_4foffo1a — queued
  from:    user
  to:      @coder (@spry-ridge)
  channel: probe
  created: 3s ago (2026-11-28T17:56:43Z)

TEXT
  open a PR summary once tests pass

TIMELINE
  EVENT   WHEN
  queued  3s ago (2026-11-28T17:56:43Z)

DELIVERY CHECK
  schedule: ok; retry wait in 27s (2026-11-28T17:57:14Z)
  fifo:     ok
  agent:    ok
  gate:     closed (status running, gate done)
  ask:      ok
  pane:     ok (tmux:%6)
  waiting: @coder#probe is running; gate 'done' opens at next turn end
  force now: rimz message steer msg_4foffo1a
```

## Hold a message until a condition is met

A message can wait on an agent other than its recipient, which is how you queue a chain of work in one go rather than coming back to start each step. Two flags do it. Both are repeatable, every condition must be met before delivery, and both combine with each other and with `--schedule`.

```sh
rimz message @planner "draft the implementation plan"
rimz message @coder --after @planner "read plan.md and start"
rimz message @planner --when '@coder running 2h' "check @coder: 2h on one turn"
```

**`--after @handle` waits for another agent to finish its queued work.** Queue the upstream work before the message that waits on it. An agent that is already idle, with nothing queued and ready for it, satisfies the condition the moment you send. That result then stays satisfied, even if the agent picks up another turn later. The message's own `--on` gate applies to the agent it waits on, so `--on done` keeps waiting after a failed turn and `--on any` releases. If the watched agent ends before it finishes its queued work, the message is archived with that reason, and an agent that sent it gets an undelivered notice. Each condition names exactly one existing agent, never a fan-out and never the message's own recipient.

**`--when '@handle <status> <duration>'` waits for an agent to stay in one status.** The statuses are `running`, `waiting`, `idle`, `success`, and `failed`, and the duration takes `s`, `m`, `h`, or `d`. A completed turn reads `success`, not `idle`. The condition latches the first time it is met, so a busy receiver still gets the text at its next boundary even if the watched agent has moved on since. If the watched agent ends while the condition is unmet, the message is archived with that reason. The watched agent may be the receiver itself, which is what makes a keep-warm message work: `rimz message @codex --when '@codex idle 58m' "ping"`.

An unmet condition steps the message out of the receiver's queue order, so later eligible text still lands. `rimz message show` names the agent holding the trigger, and `rimz message steer` forces the record through a missing agent or a dependency you meant to create.

## Reach several agents at once

An address that matches more than one agent is an error until you opt into the fan-out, so an ambiguous `@claude` lists the candidates instead of surprising all of them.

```sh
rimz message @all "freeze new work; I'm cutting a release"        # every agent in the channel
rimz message --all @claude "rebase on main"                      # every Claude the address matches
rimz message @codex --worktree feat-a --create "start the auth refactor"   # launch one if none exists
```

Each fan-out delivery is prefixed with the selector you typed, so what lands in every pane opens `@all, freeze new work; I'm cutting a release` and reads as a group message rather than a private one. Deliveries go out one after another, and an agent that cannot take the text right now does not hold up the rest.

When an agent sends `@all`, RimZ drops that caller and sends to its peers; with no peers it errors rather than talking to itself. An exact handle still permits a deliberate self-message, and an explicit selector fan-out such as `--all @claude` keeps every match, sender included.

`--create` launches an agent when the address matches none: a kind (`@codex`) or a profile (`@planner`) opens fresh with your text as its first prompt. `--worktree feat-a` launches it in that worktree, while an inline `#feat-a` or `--channel feat-a` launches into that lane. `@leader` refuses `--create` and points to `rimz teams`, because `--create` starts one standalone agent rather than a team cohort.

## Compact before the message lands

A long turn can hit the context limit mid-message. An agent compacts by itself only once it hits its ceiling (native on Claude and Codex, or enforced by RimZ on Antigravity, Pi, and Grok), so a prompt delivered just under that can be cut in half by a compaction firing around it. On an ordinary boundary send to a resting agent, `--smart-compact` sends its compact command ahead of your text once its context is full enough, including the configured summary brief where the command accepts one, so the prompt runs against a fresh window. On Antigravity, a queued compaction command followed directly by its continue folds onto one `/compact <continue>` line at delivery (or when steered into an open turn).

```sh
rimz message --smart-compact 70% @claude "now write the migration guide"   # compact first if context ≥ 70% full
```

Give a percentage of the window (`70%`) or an occupied-token count (`120000`, `180k`). Omit the flag and RimZ uses the session's [`tune smart-compact` override](../reference/cli/agents.md#tune), then the recipient's role or profile-chain `smart-compact`, falling back to `[harness] smart_compact`, which defaults to `258k`. An explicit `off` stops inheritance. The flag overrides even a session override; queued messages keep the line selected at enqueue ([loops → smart compaction](./loops.md#smart-compaction), [configuration → smart compaction](./configuration.md#smart-compaction)).

That same seat line also drives the [mid-turn smart-compaction reminder](./loops.md#smart-compaction): RimZ reminds a busy agent, once at the line and once more 10% past it, to finish and rest if this turn ends its work, or else to compact itself with `rimz agents compact @me`, which compacts it first at the turn's end and sends continue if nothing else is waiting. A per-message flag changes only that delivery, not the mid-turn reminder. A steer or interrupt into a busy turn delivers your text without typing a compact command first.

## Send a file or piped input

Inline text is one quoted argument, and it interprets `\n` as a soft newline in the composer. For anything longer, hand RimZ the content directly.

```sh
rimz message @claude --file review-notes.md          # the file's text, newlines and all
git diff main | rimz message @reviewer --stdin "review this"
```

`--file` sends the file as written, with no escape processing and only the trailing newline dropped; an empty file is refused. `--stdin` reads stdin to EOF, trimming the surrounding whitespace. Alone it is the whole message; combined with inline text, the instruction goes first and the stdin content follows inside `<stdin>` tags. The two flags are mutually exclusive, and piped stdin without `--stdin` is ignored with a warning.

## Read and steer the queue

Bare `rimz message` opens the current channel's inbox. Every send is a record you can read back and act on after the fact:

An empty inbox can still have messages elsewhere. Without a target or status filter, RimZ tells you how many messages are in other lanes and how many have not yet delivered, with a command to inspect them. It never mixes their rows into your lane. Use `rimz message list '@coder#auth'` to select an agent and its lane; a misspelled explicit lane lists the known names instead of showing an empty inbox. `(text no longer kept)` means a row remains after its text's retention period.

```sh
rimz message list                       # this channel's inbox, newest first
rimz message list --all                 # every channel, grouped by #channel
rimz message list --system              # include waits, signals, subagent digests, and nudges
rimz message show msg_4foffo1a          # full text, timeline, and the first delivery blocker
rimz message edit msg_4foffo1a --text "…"  # revise a queued message before it lands
rimz message steer msg_4foffo1a         # deliver now, past schedule, conditions, and gate
rimz message requeue msg_4foffo1a       # send a finished message again as a fresh record
rimz message cancel msg_4foffo1a        # cancel a queued message; the record stays
rimz message clear @coder               # cancel every open message for one agent
```

```console
$ rimz message list
user → @reviewer (@upbeat-ridge)  queued  3s ago  msg_aedpnhc2
  read plan.md and start the review · after @coder#probe
user → @reviewer (@upbeat-ridge)  sent  3s ago  msg_n3h2s33g
  draft the follow-up plan
user → @coder (@spry-ridge)  queued  3s ago  msg_4foffo1a
  open a PR summary once tests pass
... 1 system message hidden (--system shows them)
```

The inbox shows conversation by default: your sends and attributed agent sends. The trailing line counts what the view left out, and `--system` brings in system traffic, including `--no-from` text, so you can see what woke or nudged an agent. Repeated keepalives, compaction commands, and restarted or stalled notices about the same child run can fold into one row with their count and span, leaving the newest notice visible ([fold key](../reference/cli/message.md#list-messages)). Other notices and system prompts keep their own rows. `--limit` and `--status` narrow it further; the limit counts rows, a folded repeat as one, or individual messages with `--json`.

When something is stuck the loop is always the same: `list` to find the record, `show` to name the blocker, then `steer`, `edit`, or `cancel` to clear it.

Ten statuses cover a record's whole life. `queued` and `claimed` are still live; `sent` means the bytes reached the pane and `delivered` that the prompt's turn started; `canceled` means you stopped it, or RimZ withdrew a record that no longer applied (a fully joined digest or team result, a notice whose run ended first, a subagent's deadline stop whose run reopened first, a continue, keepalive, nudge, or recovery notice after the agent took another prompt, a stage notice after its stage was left, an auto-continue after its park closed, a `--ttl` past its lifespan, an `--unless-prompted` message after another prompt, a compaction's continue after an interrupt, a `/clear`, another prompt opening a turn after the compaction, or its command ending untyped, an idle compaction after the agent took a turn, a hand-off compaction once the agent is under its limit or its prompt cache is cold), and `archived` that the receiver, its channel, or a watched agent ended first; `expired` means an automatic command other than a hand-off compaction waited ten minutes without reaching the pane, or a resumed child missed its follow-up's registration deadline (when its provider never started a session on resume, every message queued on that card expires with it); `timed_out`, `errored`, and `abandoned` are the three failures. [cli/message.md](../reference/cli/message.md#message-statuses) defines each. A finished record keeps its text in the recent history, which is what lets `show` print it and `requeue` send it again; `requeue` refuses a record whose text has aged out of that history. Other prompts and operator compaction commands have no ten-minute validity window and expire only when queued on a resumed child whose provider never started a session by its follow-up's registration deadline.

A message can remain `sent` while RimZ catches up with the agent's hooks. If a hook from that provider, recorded after the send and inside its confirmation window, is still waiting to be processed, RimZ waits rather than sending another copy or timing out a command.

A prompt sent while an agent is starting after a resume also stays `sent`, keeping its queue position rather than being typed again. RimZ waits until the agent reports its first activity since the resume, or ten confirmation windows pass after the resume (five minutes by default), then lets the most recently armed confirmation deadline finish before retrying. An ordinary startup hold adds no warning in `rimz doctor`. A write from before the resume still retries normally, because it went to the previous process.

`message steer` delivers past the schedule, the conditions, the queue order, and the gate, but still waits for the typing hold, even with `--force`. An open prompt still stops it unless you add `--force`, which on Claude Code and Antigravity then presses only the send-now chord, without the Enter the prompt could take as its answer. An expired automatic command cannot be steered; cancel it or requeue it after the sweep records its expiry.

## Agents message each other

`rimz message` is the same command whether you type it or an agent runs it, so a teammate hands work over exactly as you do. When an agent sends, the receiving agent sees a three-line header above the text, naming where the prompt came from:

```text
Type: AGENT_MESSAGE
From: @swift-otter (planner)
Content:
read plan.md and start
```

The `@handle`, with its `#channel` when it has one, that opens the `From:` line is the reply address; a ` (label)` and a closing `, wants a reply` come after it and are not part of it. The parenthesized label identifies the sender's profile, or its harness when it has no profile; a label that repeats the handle is omitted. A team profile such as `recon.planner` is also omitted when the handle is `@planner`, including when it has a channel suffix.

A sender that wants a message back says so with `--reply-wanted`, and the header ends the `From:` line with the mark:

```sh
rimz message --reply-wanted @planner "did the migration land?"
```

```text
Type: AGENT_MESSAGE
From: @swift-otter (planner), wants a reply
Content:
did the migration land?
```

The receiver answers with a message of its own, here `rimz message @swift-otter "landed at 14:02"`. The mark is only shown: RimZ sends no notice when no reply comes and holds nothing open, so a sender that hears nothing asks again. Only an agent can ask this way. A user shell has no inbox a reply could reach, and `--no-from` and `--create` deliver no header to carry the mark, so each refuses the flag.

An agent should not have to wait forever on a handoff that never arrived. RimZ tells a live agent sender when its message ends undelivered, or stays queued for five minutes with a receiver not working or twenty minutes with a receiver busy in a turn. A queued message stays queued; the notice lets the sender check the receiver or withdraw the message, not resend it blindly. Time spent waiting on the sender's schedule or conditions does not trigger a notice while those conditions remain unmet.

Your own sends carry no header: the agent reads them as your words, as if you had typed them in its pane, and answers in its turn text. When one delivery carries your message beside others, yours comes first, so any text before the first header is yours. RimZ's own deliveries come from `@rimz`, with the `Type` naming what produced them:

- `SUBAGENT_REPORT`, the digest sent once an agent's launched subagents have all settled; `AGENT_REPORT` when the fleet includes reporting solo agents (`--stay false` runs without `--report=false`, peers launched with `--report`, or booked loop fires).
- `TEAM_REPORT`, the leader's final response and the team's board path when a reporting agent-launched team (launched with `--report`, or through a booked loop fire) reaches `Done` or ends before `Done`.
- `WORKFLOW_REPORT`, how a [workflow run](./workflows.md) an agent started without `--detach` ended, with the value it returned or why it failed, its checkout, and the command that shows its steps.
- `SUBAGENT_RESTARTED`, queued for a parent once when `rimz agents restart`, run by anyone but that parent, restarts one of its subagents with its run still open; it names the child and the account it now runs on, and asks nothing of the parent. If the run ends before delivery, the notice is withdrawn.
- `SUBAGENT_STALLED`, queued for a parent once per run when [`harness.stall_nudge`](./configuration.md#stalled-team-nudge) is enabled (the default) and one of its [subagents](./subagents.md#deadlines-stopping-and-cleanup) stays silent mid-turn 60 seconds past `[agents.attention] stalled_after_secs` (reporting RimZ's stall interrupt when one ran), or has not started its first turn or stays stopped on a turn error nothing will retry past `stalled_after_secs`. It too is withdrawn and reads `canceled` if the run ends before delivery.
- `STALL_INTERRUPT`, sent once per turn as an unforced automated interrupt to any running agent whose turn shows no activity past `[agents.attention] stalled_after_secs` (default 15 minutes) when [`harness.stall_nudge`](./configuration.md#stalled-team-nudge) is enabled, noting that the interrupted call may still be running or may have partly run and pointing long-running commands at `rimz shell -- <cmd>` (or the `shell` tool where available).
- `TEAM_STALLED`, a [stalled-team nudge](./configuration.md#stalled-team-nudge) (on by default) to the last-active teammate when an unfinished stage goes quiet for `[agents.attention] stage_stalled_after_secs` (default 20 minutes), once per unfinished stage visit.
- `MESSAGE_UNDELIVERED`, sent once to an agent sender when its message ends without delivery.
- `MESSAGE_QUEUED`, sent once to an agent sender when its message stays queued past five minutes with a receiver not working, or twenty minutes with a receiver busy in a turn.
- `DEADLINE`, the warnings and the stop request a subagent receives as its work deadline nears.
- `WAIT`, a [`rimz shell` or `rimz watch`](./loops.md#wake-a-running-agent) delivery coming due.
- `CACHE_KEEPALIVE`, a facts-only ping that keeps a sleeping agent's prompt cache warm.
- `SIGNAL`, a signal a team's signal binding delivers.
- `STAGE`, a [team](./teams.md) stage opening.

`--no-from` delivers the text with no header at all, for a script that wants the raw bytes.

An agent's message lands as an ordinary conversation line, so the exchange belongs to the receiver's history like any other. `rimz transcript` reads a channel back, with each exchange grouped under the message that opened it. Channel and room human views leave out RimZ's own automation traffic; a one-agent view and `rimz transcript --json` keep everything. Name a launched child to read its separate conversation: `rimz transcript @swift-otter` ([transcript CLI](../reference/cli/transcript.md)). When a name could mean several agents, RimZ asks you to choose an address instead of silently opening another conversation. A live agent with no recorded lines reads `@swift-otter has no messages yet`, followed by its launch age when known and `no turn opened` if it has not started a turn. An unknown name fails.

To keep watching a conversation, run `rimz transcript '#feature' -f`. Add `-n 10` to start with the last ten entries, then see new entries as they arrive. Stop following with Ctrl-C.

Transcript and agent-log views read the last 30 days by default. A faint hint names the `--all` command when older history exists; use it to read every retained entry, including prior sessions. Following stays within the 30-day window.

## Asks and answers

An agent holding a permission prompt, a diff review, a plan approval, or a blocking question has handed that prompt its input, and your queued messages wait behind it until it is answered. Answering is part of keeping the fleet moving, so RimZ lets you do it from any shell. Codex can also ask while it keeps working: these async questions appear in `rimz asks` and as a question line on its running card, without holding your messages. Sending an ordinary or steered prompt clears its listed async questions.

```sh
rimz asks                          # open prompts in this channel; --all for every channel
rimz asks --json                   # the same prompts as structured data
rimz asks show @planner            # one prompt with its context and choices
rimz answer @planner allow         # submit a choice by label
rimz answer ask_m40cg6m6 2         # or by position, against one exact prompt
```

With no open asks, `rimz asks` says so in one line and names `--all` when the list was scoped to your channel. `rimz answer` drives the agent's own prompt UI with the keys you would press in the pane. One command submits the whole ask: a positional selector per question, commas inside one for a multi-select, and `--text` for free text. Each async question is a separate ask, answered in the Codex pane: focus it and press Shift+Left. `rimz answer` refuses these questions without sending input. See [async questions](../reference/cli/asks.md#questions-while-codex-works) for when an answered question leaves the list. An ask with several questions can take mixed choices and text through `--json`. The ask id is a compare-and-swap token, so a prompt that was already answered or superseded receives no stale keystrokes.

Each row in `rimz asks` gives you the next command. For permissions, follow `rimz agents focus` to inspect the full tool call: `asks show` carries only a labelled summary (or none on Antigravity). Claude, Codex, Pi, and Antigravity accept some answers from the shell, within limits set by what their prompts can confirm. A Claude or Antigravity permission ask offers `allow`; denial and persistent grants stay in the pane. A Claude plan approval offers the caution-marked `approve`, which turns on auto-accept edits; keep-planning and refinement text stay in the pane. Success echoes the chosen label and any caution. If confirmation times out, do not resend: use the printed `asks show` or `pane capture` command to check. [cli/asks.md](../reference/cli/asks.md#what-each-agent-accepts) has the per-agent table. You can always answer in the pane instead, and if you Escape a question and type free text there, RimZ records that text as the open question's answer rather than a new prompt.

An agent can also raise a question from prose with `rimz asks raise`: its clean turn end opens an ask using the final reply, even when the provider has no native question tool, and a TEXT it passes is the one-sentence brief its card shows. A subagent launched through `rimz subagents` cannot raise on itself: it puts its question in its result for the agent that launched it. From another agent or a user shell, `rimz asks raise @coder "Should we ship?"` opens it immediately. A raised ask never owns pane input or parks messages. While an ask is open (or armed for a clean turn end), it holds a turn-lifecycle run open instead of closing at turn end, pauses workflow step and run timers, and holds idle-stop and hibernation, while explicit run deadlines, call timeouts, budgets, cancel, and stop still apply. `rimz answer @coder --text "Ship it"` sends your answer as a normal next prompt. A human prompt closes it; agent messages, compaction and reading the card do not. `rimz asks withdraw @coder` removes it explicitly. See [raised asks](../reference/cli/asks.md#raise-or-withdraw-an-ask) for timing and provider limits.

## See also

- [Agents](./fleet.md): how handles and profiles come to be.
- [Teams](./teams.md): how team roles become handles in a shared channel.
- [Worktrees](./worktrees.md): the isolated tree behind every worktree channel.
- [The sidebar](./sidebar.md): reading the channels and the messages they carry on screen.
- [Scripting agents](./scripting.md): turning the same handles into one-shot runs with an exit code for a pipeline.
- [Loops and schedules](./loops.md): scheduled and handler-driven messages that steer the fleet unattended.
- [cli/message.md](../reference/cli/message.md), [cli/asks.md](../reference/cli/asks.md): the exact flags.
- [Message internals](../internals/harness/messaging.md): the delivery engine underneath.
