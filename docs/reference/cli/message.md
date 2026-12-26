# Message CLI

`rimz message` types text into a running agent's pane and keeps a durable record of every send, so you can inspect, edit, force, or cancel it until it lands. `rimz msg` is a visible alias for the command and all its subcommands. By default a message parks until the agent's current turn ends; `--steer` writes into the live turn now, and `--schedule` holds the message until a time. The [messaging guide](../../guide/messaging.md) teaches the workflow, and [message internals](../../internals/harness/messaging.md) explain the delivery engine.

```sh
rimz message @swift-otter "Add focused tests for the parser."        # park, or deliver now if the agent is free
rimz message --steer @claude "Inspect the failing test now."          # write into the live turn now
rimz message --on any @codex#cli-docs "If the run failed, capture the error first."
rimz message --schedule 14:30 @planner "Restart the review."
rimz message @coder --after @planner "Read plan.md when the planner finishes."
rimz message @codex --when '@codex idle 58m' "Keep the prompt cache warm."
git diff main | rimz message @reviewer --stdin "Review this change."
rimz message                                                          # inbox for the current lane
rimz message show msg_…
rimz message edit msg_… --text "Use the cache key from config."
rimz message steer msg_…
rimz message cancel msg_… msg_…
rimz message clear @claude-2#cli-docs
```

## Send a message

A send takes one target and the text: `rimz message <TARGET> "<TEXT>"`. Flags may come before, between, or after them. Pass the text as one quoted argument. Put `--` after all flags before `TEXT` starting with `-`.

Bare `rimz message` lists the current lane. Any send flag without a target is an invalid command line (exit 2), with the intended send form and a list hint. For inbox flags, use `rimz message list --json`, `rimz message list --all`, or `rimz message list --channel <NAME>`; on the send form `--all` and `--channel` mean fan-out and recipient scope, and `--json` is not a send flag. Bare words and message ids in place of a target also exit 2. `rimz message cancel` requires at least one message id and exits 2 without one.

The target follows the [address grammar](./agents.md#addressing-agents), including `@me` for the calling agent and `@leader` for the team cohort's live leader. A bare word that is not an address fails: `rimz message msg_…` suggests `rimz message show msg_…`, a word carrying text to deliver names the sigil (``agent target `codex` must start with `@` (try `@codex`)``), and a word with nothing to deliver lists the subcommands. An address that matches no agent prints the error followed by the live agents (or `no agents are running`), and exits 1; `@leader` refusals instead print their specific cause and fix without listing unrelated agents.

The text comes from one of three sources:

| Source | How it is read |
| --- | --- |
| Inline argument | Trimmed. `\n` becomes a soft newline in the agent's composer and `\\` a literal backslash; every other backslash is kept, so `\d+` and `C:\tmp` arrive unchanged. |
| `--file <PATH>` | Sent as written, with no escape processing; only the trailing line endings are dropped. Conflicts with inline text and `--stdin`. An empty file is refused. |
| `--stdin` | Read to EOF, with the surrounding whitespace trimmed and no escape processing. With inline text too, the inline text comes first and stdin follows inside `<stdin>` and `</stdin>` lines. Conflicts with `--file`. |

Piped stdin without `--stdin` is ignored, with a warning on stderr.

## When a message lands

A send to a [plugin](../agent-plugins.md) agent that declares no `turn_start` event is refused in every mode, without typing or writing a message record. A send that names only such agents exits 1. A [fan-out](#targets-and-fan-out) skips each refused agent with a `warning: not sent to` line on stderr and delivers to the rest. Type in the agent's pane instead.

An accepted send writes a `queued` record first. The mode decides when RimZ types it into the pane:

| Mode | Flag | Behaviour |
| --- | --- | --- |
| Park | default | Delivers now if the agent can take it, otherwise waits for the next turn boundary that `--on` allows. |
| Steer | `--steer` | Writes into the live turn once the typing hold clears. It waits for any RimZ write already in progress to that pane. With no live pane yet, it parks the record. RimZ presses the agent's send-now keys after the text ([message keys](../agent-support.md#message-keys)). On Claude Code and Antigravity `--force` covers this steer alone: a retry, or a steer that parks with no live pane or resumes an ended child, waits for an open prompt, and the record's `force` reads false. Conflicts with `--on`, `--schedule`, `--after`, and `--when`. |
| Interrupt | `--interrupt` | Presses the agent's interrupt keys to stop the live turn, waits up to five seconds for the stop, then types the text and presses its send-now keys ([message keys](../agent-support.md#message-keys)). Codex's expanded question editor takes the text as an answer instead. Conflicts with `--steer`, `--on`, `--schedule`, `--after`, and `--when`. |
| Schedule | `--schedule <DUR\|HH:MM>` | Always parks, and the record cannot deliver before that time. After it comes due, the park rules still apply. |
| Lifespan | `--ttl <DUR>` | Withdraws the message if it is still undelivered that long after the send. Takes `s`, `m`, `h`, or `d`. Conflicts with `--steer` and `--interrupt`. |
| Unless prompted | `--unless-prompted` | Withdraws the message if the agent takes any other prompt before it is delivered, a prompt RimZ types included. Conflicts with `--steer` and `--interrupt`. |

A withdrawn message ends `canceled` with the reason in `message show`, and its sender gets no undelivered notice. A lifespan ends at its deadline through the room's sweep with no delivery attempt; an unless-prompted message is withdrawn when the agent's next prompt starts its turn, or at the pane write if that prompt lands first.

`--schedule` takes a duration with `s`, `m`, `h`, or `d` (`90s`, `60m`, `2h`, `1d`), or a 24-hour `HH:MM` time in the configured timezone. A time already past today means tomorrow. Zero is rejected. The room must be open, because its sidebar host wakes due messages.

Recent input to the receiving pane holds message writes until 30 seconds after the last counted input (or, on Linux under Zellij, briefly while an uncorroborated input is checked). On Linux, terminal input-read times count only when observed with a viewer, exclude advances within eight seconds after an arrival or a RimZ write, and keep the hold after the viewer leaves. On other platforms, the same attached client must currently view the pane and have recent input. Linux timing is coarse; see [the timing gaps](../../guide/messaging.md#park-steer-interrupt-or-schedule). The held record stays queued, prints a receipt with its id and local retry time, and the room's sweep retries it after the pause. A held steer or interrupt retries in its original mode, even while the agent is running. `--steer --force` still waits; only `--interrupt --force` and a cache keepalive's forced fire, 30 seconds before the cache expires, bypass the typing hold. `[harness] typing_hold` changes the duration, or `"off"` disables it. A draft left untouched longer than the hold can still be joined to the message; RimZ never reads the composer to detect drafts. `pane send` and an `answer` to a native prompt are explicit input and do not wait; an `answer` to a raised ask dispatches a message and waits.

The receiving card's `✎` pen (`󰏫` with Nerd Font glyphs) shows the live typing-hold window; `↧ N` counts due messages, even while a different gate below still holds them.

A parked message delivers once all of these hold, checked in this order:

1. Any observed typing hold has expired. The live input check can extend it before writing.
2. Its `--schedule` time has passed, and every `--after` and `--when` condition is met.
3. It is first in line for that agent, and no earlier prompt to it is still waiting for the agent to pick it up. Messages to one agent deliver oldest first, except that a cache keepalive's forced fire goes first, a queued compaction command goes ahead of waiting prompts, and a compaction continue goes last; scheduled and condition-held messages step out of line until they are ready. A compaction waiting on a closed gate still holds older `--on any` and `--force` prompts behind it; `rimz message steer <id>` types the held prompt.
4. The agent still exists and has not ended, it is not compacting its context, and its status opens the `--on` gate: `idle`, `success`, or `sleeping` for `done` (the default), plus `failed` for `any`. With `--force`, an agent waiting on input in its pane also opens either gate. A recoverable provider limit or overload reads [`paused`](./agents.md), which opens neither gate. The card shows a provider pause as `failed` once auto-continue has run out of retries on it, or once a rate or spend limit's account has no exhausted window left after a reset, even if auto-continue is about to resume it; that status opens only `any`. A RimZ budget park stays `paused`.
5. No open prompt in the agent's pane reserves its input, unless the message has `--force`.
6. A live pane can receive the text.

Parking needs turn-end reporting to trigger delivery: installed and trusted hooks for a built-in kind with a managed hook installer, or `turn_start` and `turn_end` declared in `emits` for a [plugin](../agent-plugins.md) agent (alongside the required `session_start`). A send that would park for a target without them (or without a durable session, or with an unknown named account) is refused; a [fan-out](#targets-and-fan-out) skips each refused target with a `warning: not sent to` line on stderr and delivers to the rest, exiting 1 only when every target is refused. `rimz message show <id>` names the first unmet condition.

Interrupt presses no interrupt keys when the agent is already resting: the text opens a fresh turn. A native prompt waiting for input is refused unless `--force` is passed; that prompt then receives the interrupt keys and the text. A live pane without a durable session is refused; a durable session without a live pane parks the message. When the agent leaves its pane, another session of it takes the pane, or the pane listing cannot be read, before the interrupt keys or after the stop wait, RimZ types nothing more and the message stays queued with no attempt spent (`not interrupted: <cause>` before the keys, `interrupted, text not sent: <cause>` after them). A message canceled during the stop wait, or a prompt the agent raises then, is read again after the wait as before the keys, so neither gets the text unless `--force` covers the prompt. An interrupt that pressed its keys never compacts first. Escape puts text the agent had queued back into its composer on Codex, Pi, and Antigravity, so the interrupt's text can be sent joined to it.

Interrupt requires an existing recipient and refuses `--create`.

After the interrupt keys, RimZ waits up to five seconds for the agent's card to show the stop: its turn closed, or another started. `RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS` sets this window in milliseconds (default 5000), separately for each target. If the stop does not show, RimZ types the text anyway; the stdout receipt stays unchanged and the command still exits 0. A stderr warning says the interrupt was not confirmed within the window, that the turn may still be running, suggests `rimz pane capture @coder`, and names the other possible cause: the stop went unreported, as from an untrusted Codex Interrupt hook (`rimz doctor` shows it). Confirmation proves the stop, not that the text started a fresh turn.

### Receipts

The send prints one line per target. A receipt names the target by its address, with the agent's name beside it when the two differ (`sent to @coder (@round-binder) (msg_…)`); every command it prints carries the bare address. The rows below show a target whose name and address agree:

| Output | Meaning |
| --- | --- |
| `sent to @coder (msg_…)` | The text reached the pane: park mode found the agent free, `--steer` wrote into the live turn, or `--interrupt` stopped the turn first if the agent was mid-turn and then wrote it. This receipt alone proves neither a stop nor a fresh turn. The record is `sent` until the agent acknowledges it and it becomes [`delivered`](#message-statuses). |
| `held for @coder (msg_…) — someone is using the receiver's pane; retry at <local time>` | The typing hold deferred the write, without spending a delivery attempt. Input can move the retry later. |
| `queued for @coder (msg_…): delivery deferred; send now: rimz message interrupt msg_…` | Interrupt could not deliver, for example because the pane was absent. |
| `queued for @coder (msg_…) — not interrupted: the receiver left its pane; send now: rimz message interrupt msg_…` | Interrupt typed nothing, because the agent left its pane before the interrupt keys. The cause reads `another session of the receiver holds its pane now` when another session of the agent took the pane, or `the receiver's pane could not be read`. |
| `queued for @coder (msg_…) — interrupted, text not sent: the receiver left its pane; send it: rimz message steer msg_…` | The interrupt keys went, and the agent left its pane during the stop wait, so the text was not typed. The causes read as in the row above. |
| `queued for @coder (msg_…) — @coder is running; send now: rimz message steer msg_…` | Parked because of the agent's status. |
| `queued for @coder (msg_…) — @coder is resuming; delivers once its provider starts or the provider-start hold ends; send now: rimz message steer msg_…` | Waiting for a resumed provider to start, for at most one delivery window after the resume. |
| `queued for @coder (msg_…) — @coder is hibernating and its last wake was refused; tries again in 2m (<UTC time>)` | The provider refused to start on the last wake. The message stays queued, spends no attempt, and is tried again at that time. Followed by `  see why: rimz agents show @coder`. |
| `queued for @child (msg_…) — @child is resuming; delivers once its provider starts a session; fails if none has started by <UTC time>` | A parent's follow-up queued before resuming its ended child, when the child's kind reports its provider's start on resume (Claude, Amp, Grok, Kimi, Pi, DeepSeek, or a plugin that declares `reports-start-on-resume`). Nothing is typed into the child's pane until its provider reports its own session start; the receipt is independent of the three-second pane-bind check. |
| `queued for @child (msg_…) — @child is resuming; delivers one delivery window after its pane comes up; fails if it has not come up by <UTC time>` | The same follow-up to any other kind (Codex, Kiro, OpenCode, MiniMax, Antigravity, Muse, Copilot, Droid, Hermes, OMP, Qoder, Qwen, or another plugin): it is typed one delivery window after the resumed pane comes up, or sooner when its provider reports. |
| `queued for @coder (msg_…) — @coder has a prompt open and will not read this until it is answered` | Followed by `  see it: rimz asks show @coder      answer it: rimz answer @coder <choice>`. |
| `queued for @coder (msg_…) — @coder ended its turn on a provider error; its pane is held until its next activity in case a background approval is still open` | A pane held after a turn-ending provider error, as the paragraph below the table explains. Followed by `  check it: rimz pane capture @coder      send now: rimz message steer msg_… --force`. |
| `queued for @coder (msg_…) — the provider refuses Fable 5.2 on claude@default: "<the provider's sentence>"; it goes in once the agent's model changes or a turn on that model and account succeeds` | The provider refuses the agent's current model on its account. Every kind is held, `--steer`, `--interrupt` and `--force` included; `rimz pane send` and `rimz answer` still type raw. A held steer or interrupt goes in later as an ordinary turn-boundary message. |
| `queued for @coder (msg_…) — the provider refused the receiver's last request on Fable 5.2 on claude@default: "<the provider's sentence>"; it goes in once the agent's model changes or after the agent's own next turn` | The provider refused the agent's last request on its current model and account, and a turn on that model and account has since succeeded elsewhere, clearing the refusal record. The agent itself stays failed, and held as above, until its own next turn or a model change. |
| `queued for @coder (msg_…) — the provider refused the receiver's last request; RimZ is waiting for the account's usage read` | The agent's last request stopped on a provider limit under ten minutes ago and no usage read has seen its account since, so RimZ cannot yet tell an ordinary limit from a refused model. |
| `queued for @coder (msg_…) — opens <time>` | Scheduled. The time includes a relative interval and UTC timestamp, as in `message show`. |
| `queued for @coder (msg_…) — after @planner` | The first unmet `--after` condition. |
| `queued for @coder (msg_…) — when @coder idle 58m` | The first unmet `--when` condition. |
| `queued for @coder (msg_…) — behind msg_…` | An earlier-ranked or older queued message (including a queued compaction command), an in-flight write, or a prompt the agent has not yet acknowledged blocks delivery. |
| `queued for @coder (msg_…) — no live pane` | No pane can receive the text (park mode or a single-target steer). |
| `queued for @coder (msg_…) — receiver in pane <found>, not its bound pane <bound>` | The pane listing shows the agent in another pane than the one it is bound to; a listing that cannot be read prints `— receiver pane unreadable: <error>` instead. Any mode, `--interrupt` included, prints it with no `send now` hint, since that command would refuse with the same cause. |
| `queued for @coder (msg_…)` | A live attempt deferred delivery without reporting a cause. |
| `compacted @coder` | Printed before the delivery line when `--smart-compact` fired. |
| `compacting @coder; queued msg_… (delivers when compaction completes)` | The compact command landed; the prompt follows once compaction ends. Steer prints `queued for @coder (msg_…; waiting for compaction)`. |

A status in a receipt comes from the agent's last recorded state and does not prove its pane is still live. A steer that reaches several agents prints one summary instead: `sent 2 agent(s): @claude (msg_…), @codex (msg_…); queued: …; compacted: …; waiting in pane: …`, with empty parts left out; it exits 1 when every target is skipped, and 0 when at least one is sent or queued. A typing-held member reads `@codex (msg_…; held: someone is using the receiver's pane; retry at <local time>)` in the queued part. A single `--steer` to an agent with an open prompt fails with `@coder (msg_…) is waiting on your input in its pane; answer it or pass --force`. Unless the rollout shows that the asking Code Mode cell finished and closes the ask, during Codex's first 60 seconds of automatic permission review steer and interrupt still refuse without `--force`, but explain that the provider's automatic review may occupy the pane and suggest retrying shortly instead of asking for your answer. Once that turn ends on a provider error, the ask is closed and neither refuses on a recorded Auto, Auto-approve, or Yolo row. In other modes, including unknown mode, an ask still unanswered at the error keeps pane input reserved until the agent's next activity, because a background Code Mode approval may still be live: steer and interrupt still refuse without `--force`, with `@coder (msg_…) ended its turn on a provider error, but a background approval may still be open in its pane; check the pane or pass --force`, and auto-continue does not nudge the pane ([Codex asks](../../internals/agents/adapter_codex.md#asks-and-answers)).

## Conditions

`--after` and `--when` hold a parked message until something happens to another agent. Both are repeatable, and every condition must be met. They combine with each other, `--schedule`, `--force`, and a fan-out recipient. Both conflict with `--steer` and `--create`. `rimz message steer <id>` delivers past unmet conditions.

**`--after <ADDR>`** waits until that agent has finished its ready queued work: its status opens the message's `--on` gate and it has no undelivered message that is due. A failed turn, including a provider pause the card shows as `failed`, keeps it waiting under `--on done` and releases it under `--on any`, so under `--on any` the condition can be met between a limit's reset and auto-continue resuming that agent; a recoverable provider pause or a RimZ budget park keeps it waiting under both.

| Rule | Behaviour |
| --- | --- |
| Target | Exactly one existing agent with lifecycle state. A fan-out address, or the message's own recipient, is refused. |
| Already satisfied | An agent that is idle with no ready work meets the condition at send time, and it stays met. Queue the upstream work before the message that waits on it. |
| Watched agent ends | While the condition is unmet, the message is archived with the reason, and an agent sender gets an undelivered notice. |

**`--when '<ADDR> <STATUS> <DURATION>'`** waits until one agent has stayed in a status continuously for the duration, for example `--when '@coder running 2h'`.

| Rule | Behaviour |
| --- | --- |
| Target | Exactly one existing agent with lifecycle state. A broadcast is refused; the recipient itself is allowed, which makes keep-warm messages work. |
| Status | `running`, `waiting`, `idle`, `success`, or `failed`. These are raw statuses: a completed turn reads `success`, and the derived `paused` and `sleeping` are rejected. |
| Duration | `s`, `m`, `h`, or `d`; zero is rejected. |
| Once met | The condition stays met, even if the watched agent changes status before the recipient takes the message. |
| Watched agent ends | While the condition is unmet, the message is archived with the reason. |

Codex automatic permission review is the exception to raw status matching: during the first 60 seconds it matches `running`, not `waiting`. A `waiting` dwell starts at the 60-second visibility instant, not at hook arrival. If the rollout proves that the asking Code Mode cell finished, the ask closes and neither `waiting` nor its dwell matches.

## Targets and fan-out

An address that matches several agents is an error that lists the handles, unless the send opts into fan-out:

| Form | Reaches |
| --- | --- |
| `@all` | Every agent in the channel. Sent by an agent, it skips the sender (even with `--no-from`), and with no other agent it fails with `no other agents in the current channel`. Address the sender's exact handle to message itself. |
| `--all @codex` | Every agent the address matches, the sender included. |

Each fan-out delivery starts with the typed selector, such as `@all, ` or `@codex, `, so every recipient reads a group message. Deliveries go out one after another, and an agent that cannot take the message now does not stop the rest.

`rimz message --filter QUERY <TEXT>` and `rimz message - <TEXT>` send to a [selection](./agents.md#act-on-a-selection): the agents a filter matches, or one address per line on stdin. Under `--filter` the text is the only positional; put it after `--` when it starts with `-` or is a subcommand's name (`rimz message --filter QUERY -- list`), since a selection beside a subcommand refuses with exit 2. More than one recipient needs `--all`, which then acts as consent rather than widening an address. Each recipient gets the text with no group prefix, and it reaches the sender too when the selection names it. Each address resolves on its own, after the selection, to exactly one agent, the one selected; one that names another agent, several, an ended one, none, or a target that fails a per-target preflight or pane send prints `error <address>: <reason>` while the rest receive the message, and any miss exits `1`. With `-`, the body comes inline or from `--file`, since stdin carries the addresses: `--stdin` refuses with exit 2, as does `--create` with either form.

| Flag | Effect |
| --- | --- |
| `--channel <NAME>` | Match only agents in that named channel. Same as an inline `#NAME`. Conflicts with `--worktree`. |
| `--worktree <NAME>` | Match only agents in that worktree, by name or path. Conflicts with `--channel`. |
| `--create` | When the address matches no agent, launch one from a kind (`@codex`) or profile (`@planner`) with the text as its first prompt. From an agent, the created peer sends no report: read its first answer with `rimz agents wait`, and mark later messages `--reply-wanted` when you want a reply (`--reply-wanted` is refused with `--create`). `--worktree <NAME>` launches in that worktree; an inline `#NAME` or `--channel <NAME>` launches into that lane, and is refused when a worktree already owns the name. A pet name, an ordinal, or `@leader` cannot create (`@leader --create` refuses before dispatch and points to `rimz teams <team>#<lane>`). Conflicts with `--schedule`, `--after`, and `--when`. |

When `--create --worktree NAME` finds an existing unoccupied RimZ-owned tree, it uses the [worktree entry check](./agents.md#relaunch-into-a-named-worktree). A tree holding no work is entered; one holding work refuses with the facts and a `rimz agents <spec> -w NAME --existing` command carrying the message text.

## Delivery options

| Flag | Effect |
| --- | --- |
| `--on done\|any` | Which turn outcomes release a parked message. Default `done`. |
| `--force` | Deliver even while an open prompt in the agent's pane reserves its input. |
| `--smart-compact <PCT\|TOKENS>` | When a resting agent's context is at least this full, send its compact command first. Boundary delivery waits for compaction to end; steer and interrupt paste the prompt after the command without waiting for completion. A busy agent gets no compact command. Takes a percentage (`70%`, at most 100) or an occupied-token count (`120000`, `180k`, `1m`). A context below the threshold sends the message alone. Unset, the recipient's session [`tune`](./agents.md#tune) override wins, then its role or profile-chain [`smart-compact`](../definitions.md#smart-compaction), then `[harness] smart_compact` (default `258k`); `off` stops inheritance. A bare pane bound to an agent uses that agent's policy; an unbound pane uses the harness setting. `[harness] compact_instruction` rides agents whose compact command accepts guidance. The flag overrides only this delivery, not the mid-turn trigger; queued messages retain their enqueue-time line. |
| `--no-from` | Send the text with no message header, recorded as RimZ's (`rimz`) rather than yours. From a user shell the pasted text is the same as a default send, which carries no header either. |
| `--reply-wanted` | End the header's `From:` line with `, wants a reply`, so the receiver knows you want a message back. RimZ does nothing else with it. Refused with `--no-from` and with `--create`, which deliver no header to carry it, and from a user shell, which has no inbox a reply could reach. `message list --json` and `message show` print it as `reply_wanted`, and `message requeue` keeps it. |

## The message header

A send from an agent, and every RimZ notice, starts with a three-line header before the text. A send from a user shell, and `--no-from` text, carry none: the receiver reads it as the user's own words, as if typed in its pane.

```text
Type: AGENT_MESSAGE
From: @swift-otter (planner)
Content:
Read plan.md when the planner finishes.
```

| `Type` | Sent for | `From` |
| --- | --- | --- |
| `AGENT_MESSAGE` | A send from an agent, whether RimZ launched it or only saw it running | Reply address: role, else explicit name, else pet name; kind only when no role or name exists. Adds `#channel` when crossing channels, then the profile (else kind) in parentheses unless it repeats the handle base. A `--reply-wanted` send ends the line with `, wants a reply`: `From: @swift-otter (planner), wants a reply`. |
| `SUBAGENT_REPORT` | The status digest sent once all of an agent's [subagents](./subagents.md) settle | `@rimz` |
| `AGENT_REPORT` | The status digest for a fleet containing solo agents that report to the launcher: `--stay false` runs without `--report=false`, peers launched with `--report`, and booked loop fires | `@rimz` |
| `TEAM_REPORT` | The leader's final response, sent to the agent that launched a reporting [team](./teams.md#team-reports) (with `--report`, or through a booked loop fire) when its board reaches `Done` or the cohort ends before `Done` | `@rimz` |
| `WORKFLOW_REPORT` | How a [workflow run](./workflow.md#starters-and-depth) ended (`done` with the value its script returned, `failed` with its reason, or `canceled`), its checkout and branch, and its `rimz workflow show <run>` command (naming the failed step when the failure carries one), sent once to the agent that started it without `--detach`; none when that agent has ended | `@rimz` |
| `SUBAGENT_RESTARTED` | A [subagent restarted](./agents.md#restart) with its run still open, queued for its parent once per restart unless the parent ran it; withdrawn if its run ends before delivery | `@rimz` |
| `SUBAGENT_STALLED` | A [subagent silent mid-turn 60 seconds past `agents.attention.stalled_after_secs`, or not yet started or stopped on a turn error nothing will retry past `stalled_after_secs`](./subagents.md#a-child-silent-past-the-stall-window), queued for its parent once per run when [`harness.stall_nudge`](../../guide/configuration.md#stalled-team-nudge) is enabled; withdrawn if its run ends before delivery | `@rimz` |
| `STALL_INTERRUPT` | An agent silent mid-turn past `agents.attention.stalled_after_secs` (default 15 minutes), sent once per turn as an unforced automated interrupt when [`harness.stall_nudge`](../../guide/configuration.md#stalled-team-nudge) is enabled; withdrawn at once when no key was pressed | `@rimz` |
| `TEAM_STALLED` | A [stalled-team nudge](../../guide/configuration.md#stalled-team-nudge) (on by default), queued to the last-active teammate once an unfinished stage stalls past `agents.attention.stage_stalled_after_secs`, once per unfinished stage visit | `@rimz` |
| `MESSAGE_UNDELIVERED` | An agent-sent message ended without delivery, sent once to its live sender | `@rimz` |
| `MESSAGE_QUEUED` | An agent-sent message remains queued past five minutes with a receiver not working, or twenty minutes with a busy receiver, sent once to its live sender | `@rimz` |
| `DEADLINE` | A [deadline](./subagents.md#configure-the-deadline-ladder) warning or stop request, sent to the subagent; a stop left queued is withdrawn if its run ends, or its deadline is set again (on a reopen, or when a run parked on a message resumes), before delivery | `@rimz` |
| `WAIT` | A [`rimz shell`](./shell.md) or [`rimz watch`](./watch.md) delivery, or a loop delivery row not triggered by a signal | `@rimz` |
| `CACHE_KEEPALIVE` | A facts-only prompt-cache ping for a sleeping agent | `@rimz` |
| `SIGNAL` | A delivery to a team's [signal binding](../../guide/configuration.md#team-signal-bindings) | `@rimz` |
| `STAGE` | A [team stage](./teams.md) opening | `@rimz` |

When one delivery carries several queued messages, the user-shell sends come first, in the order they were queued, then the other messages in theirs, separated by blank lines. Text before the first header is the user's, or text RimZ records as its own with no header, such as an agent's `--no-from` send.

Agent senders receive at most one `MESSAGE_UNDELIVERED` and one `MESSAGE_QUEUED` notice per message. A queued notice does not expire or resend the message. Unmet `--schedule`, `--after`, and `--when` conditions suppress queued notices. Notices go to the sender's live card and appear in `rimz message list --system`.

| Environment variable | Default | Controls |
| --- | --- | --- |
| `RIMZ_MESSAGE_QUEUED_NOTICE_IDLE_MS` | `300000` (5 min) | Queued-notice delay when the receiver is not working, in milliseconds |
| `RIMZ_MESSAGE_QUEUED_NOTICE_BUSY_MS` | `1200000` (20 min) | Queued-notice delay when the receiver is busy in a turn or compacting, in milliseconds |
| `RIMZ_MESSAGE_REGISTER_TIMEOUT_MS` | `120000` (2 min) | Registration limit for a child's resume, in milliseconds from the follow-up that opens its pane; joining follow-ups share that deadline, and a registered child waiting on a provider prompt does not expire |

Channel and room views of `rimz transcript` hide `@rimz` deliveries from human output; one-agent views (`rimz transcript @<agent>`, `rimz agents logs`) and `--json` keep them.

## Message statuses

| Status | Meaning |
| --- | --- |
| `queued` | Waiting to deliver. Open: editable, steerable, cancelable. |
| `claimed` | A delivery is writing it right now. Open, but edit and steer refuse it. |
| `sent` | RimZ typed it into the pane; the agent has not acknowledged it yet. |
| `delivered` | The agent acknowledged it: a turn started with the prompt, or compaction started for a command. |
| `timed_out` | The agent never acknowledged it. A command is never resent, because repeating `/compact` can discard context. |
| `errored` | Delivery could not happen, for example the address matched no agent. |
| `canceled` | `message cancel` or `message clear` stopped it, or RimZ withdrew it because a premise it was sent under broke first: a fleet digest or team result was fully joined, the run a notice, re-prompt, or deadline stop is about ended (or, for a deadline stop, had its deadline set again on a reopen or on resuming from a message park), a compaction's continue lost its premise (an interrupt, except one while a hard compaction's continue is owed (`rimz agents compact --hard`, or an `auto-compact` ceiling RimZ enforces), a `/clear`, a user-typed prompt, or any non-keepalive turn starting after the compaction or typed compaction command cleared it: `compaction continue cleared before delivery`; or its compaction command ended before it was typed: `compaction msg_... <status> before it was typed`; a `--hard` continue also when its command was not typed at once and no interrupt key was pressed for it, `compaction msg_... was not typed at once`, or timed out unconfirmed, `compaction msg_... timed out unconfirmed`), a ceiling compaction's turn ended or fell below the ceiling before delivery, a stall interrupt's turn moved, closed, or lost its mark before delivery (or its attempt pressed no interrupt key), an idle compaction's agent took a turn after its idle decision, a stage-flip compaction's agent was no longer over the hand-off limit or its prompt cache had gone cold while it rested with the command at the front, the agent took another prompt (an auto-continue, budget continuation, cache keepalive, stalled-team nudge, restart continue or recovery notice, or an `--unless-prompted` send), a team stage was left (a stage notice or stall nudge), a provider-limit park closed (an auto-continue), the message a "still queued" warning is about left the queue, or a `--ttl`, stall-interrupt, or cache keepalive lifespan ended. `message show` prints the broken premise as `withdrawn`. No canceled message sends its sender a notice. |
| `abandoned` | Delivery attempts failed repeatedly before anything reached the pane. |
| `expired` | An automatic command other than a stage-flip compaction remained queued for ten minutes without delivery, or a resumed child's provider did not start a session by its follow-up's deadline. Automatic commands stop blocking later messages even before the next sweep records expiry; registration expiry is recorded only while the card is absent, ended no later than enqueue, or resumed without a session start from a provider whose kind reports one on resume. In that last case every message queued on that card expires with it (other prompts and operator commands included), and the reason ends with the fresh launch to run instead (`launch a fresh child with rimz subagents <profile> <task>`, with `<profile>` left for the sender to fill in). Other prompts and operator commands have no ten-minute validity window and otherwise do not expire. |
| `archived` | The recipient, its channel, or a watched `--after` or `--when` agent ended first, or a resumed child's provider exited before it took the follow-up its resume was opened for. |

The last seven are final. A final record keeps its text in `audit/messages/<bucket-start>.jsonl`, subject to [`gc.transcript_retention`](../../guide/configuration.md#garbage-collection), which defaults to `forever` and governs transcript history too. `show`, `list`, and `requeue` read the room's newest 500 final records, so they display or resend a final message while it is among those and still retained. Requeueing an expired automatic command starts a fresh ten-minute window. Steer and interrupt cannot deliver an expired queued command.

## Inbox and queue verbs

`rimz message interrupt <id> [--force]` pushes a queued record with the interrupt policy above, overriding its delivery gate and conditions. Claimed and finished records are refused, as with `steer <id>`. A typing-held interrupt retains its mode for the sweep; an interrupt parked for another reason follows ordinary delivery at the next boundary, without the interrupt keys.

### List messages

Bare `rimz message` is `rimz message list` for the current lane. A shell at the project root lists `#root`: the messages recorded under the lane `root`. A message recorded with no lane shows in no lane view.

| Flag | Effect |
| --- | --- |
| `[TARGET]` | Only messages to that agent. An inline lane (`@coder#auth`) scopes the list like `--channel auth`; with `--all`, it only selects the agent. A conflicting `--channel` is refused. |
| `--all` | Every lane, including archived messages. |
| `--channel <NAME>` | One known lane. `root` always selects the root lane, with or without a target; the project's directory name and the root path are ordinary lane text. An unknown explicit channel, including an inline lane, exits 1 and lists up to 20 known channels. Message history, live agents, and owned worktrees supply the names. The ambient lane is not checked. |
| `--status <STATUS>` | Exactly one status. Also accepts `pending`, `cancelled`, and `removed`. Selecting `archived` shows archived messages. |
| `--system` | Include system traffic: waits, signals, subagent digests, stage notices, automatic compaction commands, and `--no-from` text. |
| `--limit <N>` | At most N rows in human output, a folded repeat counting as one row, or N messages with `--json`, newest first. Default 200; `0` shows all. |
| `--json` | Emit one entry per message as a JSON array, without folding repeats. |

The list shows conversation by default: sends from you and from agents. Archived messages are hidden unless `--all` or `--status archived` asks for them. Each row is two lines, the header then the text clipped to the terminal width with `$HOME` shown as `~`:

```text
user → @coder  queued  3m ago  msg_…
  Read plan.md when the planner finishes. · after @planner
```

Conversation never folds. With `--system`, only cache keepalives, restarted or stalled child notices with the same recorded run id, and automatic compaction commands can fold. Adjacent messages within each channel must also agree on sender (including notice kind), recipient, body kind (`prompt` or `command`), and status. Other notices and system prompts, including `--no-from` text, keep their own rows. A folded row quotes only the newest message or reason. Its header keeps that message's id and age, with `×N` after the status. When the folded messages span at least one second, the text line starts with the enqueue span; a burst inside one second keeps `×N` without a span:

```text
@rimz → @coder  delivered ×6  18m ago  msg_…
  over 14m · newest keepalive
```

The limit keeps whole folded rows. Use `show <id>` to inspect an individual message, or `--json` for every record. Unmet-condition markers and the fold span stay whole when the text is clipped, provided they fit the terminal width.

An unfiltered empty lane reports counts from other lanes, not their rows. These counts exclude archived messages and, unless `--system` is passed, system traffic. Only queued messages count as not yet delivered, so the number matches what `--status queued` lists. The hint offers `rimz message list --all --status queued` when any are undelivered, otherwise `rimz message list --all`. A target or status filter keeps the scoped empty-state line, and JSON stays an array of the selected lane's rows. A row whose text is no longer retained and has no reason or condition shows `(text no longer kept)`. An invalid status lists all accepted status names.

The sender reads `user` for a user shell, the handle for an agent, `@rimz` for RimZ notices, and `rimz` for `--no-from` or workflow step-command text. A handle drops `#channel` when the list is already scoped to that channel. A final message whose text was not retained shows its terminal reason instead. With `--all`, rows group under `#channel` headers, lanes with the newest message first. Root-lane messages sit under `#root`, and a message recorded with no lane sits under no header. Previously recorded recipient addresses retain their original spelling; JSON `channel` values are the stored lane names, `root` for the root lane.

Trailing lines report what the view left out:

| Line | When |
| --- | --- |
| `... N older messages hidden (--limit 0 for all)` | N messages fall beyond the shown rows, counting every member of each hidden fold. At 1 it reads `message`. |
| `... N system messages hidden (--system shows them)` | System messages matched the lane, status, and target filters. Printed even when no conversation rows remain. At 1 it reads `message`. |
| `no messages in #cli-docs — rimz message list --all shows every channel` | Nothing matched. It reads `no messages in #root` at the project root, bare `no messages` with `--all`, and names the status with `--status` (`no queued messages …`). |

`--json` applies the same filters and prints no hidden counts. Each row carries `message_id`, `kind`, `agent_id`, `sender`, `body` (`prompt` or `command`), `gate`, `force`, `status`, `enqueued_at`, `updated_at`, `attempts`, and `unconfirmed_sends`. `gate` is `done`, `any`, or `resume` (an auto-continue RimZ queues for a `paused` agent, which opens only while the agent reads `paused`; budget continuations queue with `done`). When set, a row adds `about_run` (the run a subagent restart or stall notice, a subagent deadline stop, a verify re-prompt, or a signal forwarded to a workflow step's leader, is about), `address` (the recipient's handle at send time), `agent_name`, `channel`, `text`, `pane_id` (the pane a delivery attempt wrote to; a queued row carries none, so delivery writes to the pane the agent holds then), `register_by`, `last_attempt_at`, `last_error`, `delivered_at`, `not_before`, `after`, `when`, `retry_after`, `auto_compact`, `soft_compact` (`wrap_up` for the mid-turn compaction reminder an older binary steered, or `continue` for the continue queued behind a compaction command), `compacted_context_tokens`, and `premises` (each an object whose `premise` is `lifespan`, `not_prompted_since`, `stage_visit`, `provider_park`, `still_queued`, `over_hand_off_limit`, `over_ceiling`, or `still_stalled`).

### Show one message

`rimz message show <id>` (alias `status`) prints the record's fields (a `premises` row lists what must still hold for the message to be delivered, and a withdrawn message prints the premise that broke as `withdrawn`), its full text by the [agent-prose rule](../cli.md#agent-prose), and its event timeline. For an open message it adds a `DELIVERY CHECK` with rows for an active `typing hold`, `schedule`, `after`, `when`, `fifo`, `agent`, `gate`, `ask`, and `pane`, a verdict naming the first blocker, and the command that clears it when there is one. When every row passes and the pane carries an agent session, it lists the room's panes once, as delivery does before it claims, and the verdict is `ready: delivery conditions pass` only when the agent is in its bound pane; otherwise it is the wait delivery would reach: `stuck: no live pane`, `stuck: receiver in pane <found>, not its bound pane <bound>`, or `stuck: receiver pane unreadable: <error>`, each followed by `for @coder`:

```text
DELIVERY CHECK
  …
  waiting: @coder is running; gate 'done' opens at next turn end
  force now: rimz message steer msg_…
```

A scheduled message suggests `rimz message edit <id> --no-schedule` as well. An open prompt points to `rimz asks show @coder` and `rimz answer @coder <choice>`, just like the send receipt. A pane held after a turn-ending provider error shows `ask: held after a provider error` and points to `rimz pane capture @coder` and `rimz message steer <id> --force` instead, since `rimz asks` lists no ask for it. A receiver whose model the provider refuses, whose own last request it refused (after a success elsewhere cleared the record, or once a usage read confirms the refusal before RimZ records it), or whose refusal awaits its account's usage read, shows `held: @coder: <the receipt's reason>` with no action hint, since no `rimz message` mode goes in, and a message queued behind it shows the same reason on a `hold` row of its delivery check, again with no hint; `delivery.check.hold` in JSON carries `hold` (`refused` or `refused_last`, each with `model`, `login` and `label`, or `unconfirmed` with `until`). `--json` prints `{"message": <row>, "timeline": [{"method", "at", "attempts", "reason"}], "delivery": {"check", "verdict"}}`, with `delivery` present only for open messages. Every sender class is reachable, including system messages the list hides.

A typing-held record adds a `typing hold` delivery row naming the retry time; `delivery.check.typing_hold` in JSON carries `until` and, for held live sends, `replay` (`steer` or `interrupt`) and its `force` flag (omitted when false). It is omitted when no stored hold is active. `message steer <id>` during the hold prints the held receipt and exits 0 without writing, retaining the requested live mode and force for the retry.

During automatic permission review, `delivery.check.ask.permission_review` is `true`; it is omitted otherwise. While a turn-ending provider error leaves pane input reserved, `delivery.check.ask.turn_ended` is `true`; it is omitted otherwise. The raw `ask.waiting` can therefore remain true while the gate's status reads `running` during review, or `paused` or `failed` after a provider error: the provider may still own pane input.

Adjacent `queued` timeline events fold when they agree on attempt number and on whether they carry a reason. A folded row adds `×N` to EVENT, keeps the newest event's WHEN, and starts NOTE with `over <span>` followed by the newest reason, if any. Events inside one second omit the span. The original reasonless enqueue stays separate from later requeues with reasons. Other events keep one row each, since their reasons name different conditions or edited fields. `--json` keeps one timeline entry per event, without folding.

A follow-up waiting for a resumed child says `waiting for @child's resumed provider to start a session`, with its absolute UTC deadline. The JSON message row and delivery check include `register_by` while it waits. Registration expiry applies only while the card is absent, ended no later than enqueue, or resumed without a session start from a provider whose kind reports one on resume; once reconciled, `show` names the registration failure instead. A later end shows the ordinary receiver-ended reason.

### Change a queued message

Each `<id>` is a message id as receipts and rows print it: `msg_` and the last 8 characters of the stored id. The stored 16-character id that `--json` prints as `message_id` works too, a short id that several messages share selects the newest of them, and an id of any other length is a usage error (exit 2).

| Command | Accepts | Prints |
| --- | --- | --- |
| `message edit <id>` | A `queued` message | `edited msg_… (<fields>)` |
| `message steer <id> [--force]` | A `queued` message | `sent to @coder (msg_…)` |
| `message requeue <id>` | A final message whose text was retained | `queued for @coder (<new id>)  (from <old id>)` |
| `message cancel <id>...` (alias `remove`) | Open messages | `canceled msg_…` or `msg_… cannot be canceled`, per id |
| `message clear [TARGET]` | Every open message for one agent, or in a lane | `canceled N message(s) for @coder: msg_…, …` |

`edit` changes only how a message delivers. The recipient, channel, and sender are fixed, so retarget by canceling and sending again. `edit` and `requeue` take the same flags, and `edit` with none is refused:

| Flag | Changes |
| --- | --- |
| `--text <TEXT>`, `--file <PATH>` | The text. The two conflict. |
| `--on done\|any` | The gate. |
| `--schedule <DUR\|HH:MM>`, `--no-schedule` | Set or clear the earliest delivery time. Setting a new schedule replaces a typing-held live send with boundary delivery at the new time; fresh input can hold it again. |
| `--force`, `--no-force` | Whether an open prompt blocks delivery. |
| `--smart-compact <PCT\|TOKENS>`, `--no-smart-compact` | Set or clear the compaction threshold. |

`steer` delivers now, past the schedule, conditions, queue order, and gate, but still honours the typing hold. An open prompt still blocks it without `--force`, which on Claude Code and Antigravity leaves out the Enter before the chord ([message keys](../agent-support.md#message-keys)), and a missing agent or pane fails with the reason. A receiver the pane listing shows in another pane, or a listing that cannot be read, fails with the record's blocker, `stuck: receiver in pane <found>, not its bound pane <bound>` or `stuck: receiver pane unreadable: <error>`, and the message stays queued. A `claimed` message is refused with `delivery in progress; retry in a moment`, a `sent` one is refused because only queued messages can be steered, and a final one points to `requeue`.

`requeue` writes a new queued message with a new id. It keeps the recipient and delivery settings unless flags override them, and re-arms every `--after` and `--when` condition. An older binary's smart-compaction reminder is refused: it is steer-only and never requeued. Any other message that is still queued is refused with a pointer to `edit` or `steer`, and a `sent` one must settle first.

`cancel` processes every id, then exits 1 if any was not open. `clear` with a target cancels that agent's open messages. Without one, it cancels open messages in the lane from `--channel`, `--worktree`, or the current channel, and fails when there is none. Both reach system messages the list hides, and canceled records keep their text for `requeue`.
