# Transcript CLI

`rimz transcript` prints a channel or one agent as a timestamped chat log, read from RimZ's own transcript log. RimZ records every prompt, answer, and inter-agent message itself, so the log still reads after an agent has ended and its provider's native session files have rotated away. The command only reads; it sends nothing to any agent. Reading a conversation back as part of everyday work is covered in the [messaging guide](../../guide/messaging.md), and the log itself (entry kinds, storage, retention) in [internals: the transcript](../../internals/harness/transcript.md).

```sh
rimz transcript                          # the current channel
rimz transcript '#cli-docs'              # one channel
rimz transcript @codex#cli-docs -n 4     # one agent, last 4 entries
rimz transcript run_0123456789abcdef0123456789abcdef   # a supervised run's agent
rimz transcript @all                     # every channel in the workspace
rimz transcript --all                    # all retained history, including prior sessions
rimz transcript --flat                   # arrival order, no threads
rimz transcript '#cli-docs' -f           # follow new entries
rimz transcript --json > /tmp/chat.json
```

## Choose what to read

The target names a channel or one agent, using the [agent-address grammar](./agents.md#addressing-agents).

| Target | Reads |
| --- | --- |
| none | The current channel. Outside a channel, every channel in the workspace. |
| `'#<channel>'` | That channel. |
| `'#root'` | The root lane, labelled `#root`. The project's directory name and its root path are ordinary channel text and do not select it, and an entry recorded with no lane is in no channel. |
| `@all` | Every channel in the workspace, with each handle suffixed by its channel. With `-w <channel>`, that channel. |
| `@all#<channel>` | That channel. |
| `@<handle>` | One agent, looked up in the current channel, or across channels when no running agent matches and only one channel holds a closed match. |
| `@<handle>#<channel>` | One agent, looked up in that channel. |
| `@me` | The calling agent's live session. |
| a pane id (`tmux:%110`, `zellij:terminal_3`) | The live agent bound to that pane. |
| a session id | That agent session, in whatever channel it ran. |
| `run_<id>` | The agent session bound to that supervised run. Fails with `run <id> has not bound an agent session yet` until the run's agent registers. |

`-w <channel>` sets the channel for a target that names none. A target whose `#channel` disagrees with `-w` fails with ``target `@codex#api` names channel `#api` but --worktree names `web` ``.

Quote a target that starts with `#`. An unquoted `#` starts a comment in bash, and in zsh with `interactivecomments`, so `rimz transcript #cli-docs` runs as `rimz transcript` and shows the current channel.

### Channel views

A channel view merges the transcript of every root agent in the channel into one chat log. Children launched through `rimz subagents` are not root agents: their conversations stay out of channel and `@all` views, in human and `--json` output alike. Read a child by targeting it.

### One agent

An agent view shows that agent's whole conversation, including RimZ deliveries, the output of turns RimZ opened, and the messages the agent sent as recorded in its peers' logs. Messages between agents in other channels are outside the view.

A one-shot read resolves the target to one agent session, in this order:

1. A `run_<id>` resolves to the run's bound session.
2. The live agent resolver runs, just as for `pane` and `agents show`. An exact session id wins across channels; other selectors use the [current channel](agents.md#addressing-agents). Several live matches refuse with addresses to retype. A resolved live agent owns the view even when it has no transcript lines. `@me` never falls through to step 3: from outside an agent pane, or for an ended or still-starting caller, it fails.
3. Only a live miss searches historical transcript identities. An exact session id wins across channels. Otherwise handle, provider kind, name, profile, role, or session-id prefix matches within the channel. When no running agent matched in any channel (an agent that has ended counts as not running, such as a closed subagent whose parent still runs), no explicit `#channel` or `-w` was passed, and the current channel holds no historical match, the search retries across every channel. Matches sharing one handle and channel select the latest transcript activity; distinct handles or channels refuse. Historical suggestions use `@handle#channel`, or the full session id when a roster entry shadows that address, so retyping selects the historical session.

No match fails with the live resolver's error, naming `rimz agents list` or the channel where the agent runs. This also applies when the log is empty. When the live miss found no agent of that name in any channel and the name is a configured launch profile, command, or team, the error says so: ``` `coder` is a launch profile, not a running agent; run `rimz agents list` to see live agents ```.

With `--follow`, that resolution runs once, on the first read, and the follow stays on the agent it found for the whole run, under the first read's channel and handle. It keeps that agent when it resumes in another channel, restarts fresh, or molts, and it never switches to a later agent that takes the same handle. The agent is identified by its launch id. An agent with none (a provider CLI started by hand in a room pane, or a record older than launch ids) is identified by its first session's id: a `/clear` in the same provider process and pane keeps that id, and so does a restart or molt that RimZ performs, so the follow stays with the agent across all three. A provider CLI started later in the same pane is another process and another agent, and the follow does not switch to it. When the followed agent's store rows or transcript entries are pruned, the follow keeps waiting until it is interrupted. A poll that fails to read the transcript log or the store's agent rows exits `1`.

Targeting a launched child shows the child's own conversation, with its launch brief attributed to the parent as `@parent → @child`. The parent's view leaves its children's conversations out.

### Channels in other workspaces

A channel named explicitly (`'#<channel>'`, `@<handle>#<channel>`, `@all#<channel>`, or `-w <channel>`) is looked up in the current workspace first. When the current workspace has neither transcript entries nor a live agent for it, RimZ searches every known workspace whose project root still exists, so the conversation reads from any directory. When several workspaces match, the command fails:

```text
#cli-docs has conversations in several workspaces: /home/me/api, /home/me/web; run from one of them or pass --root <path>
```

`--root <path>` pins the workspace and skips the search. The root lane (`#root`) is never searched for elsewhere.

## Flags

| Flag | Effect |
| --- | --- |
| `[TARGET]` | What to read; see [Choose what to read](#choose-what-to-read). |
| `-w, --worktree <channel>` | Channel used to resolve the target. |
| `-n, --last <N>` (alias `--tail`) | Keep the last `N` entries; `0` reads all entries. The human view defaults to `20`; JSON has no default bound. See [Tail with `--last`](#tail-with---last). |
| `-f, --follow` | Print the first view, then new entries in view order, checking once a second. A one-agent target resolves once and stays with that agent across resume, restart, and molt ([one-agent follow](#one-agent)); a channel or `@all` target resolves on every poll. An answer reprints its ask card. Conflicts with `--all`. |
| `--all` | Read all retained history, including prior sessions; see [Prior sessions](#prior-sessions). |
| `--flat` | Print entries in arrival order instead of grouping replies into threads. |
| `--json` | Emit JSON; see [JSON output](#json-output). |

`--color`, `--root`, and the backend flags are [global flags](../cli.md#global-flags).

## Prior sessions

The log is stored in weekly files. A default view reads every weekly file that overlaps the last 30 days, whole, so it can show entries up to a week older than that. When older weekly files were skipped, a faint line on stderr names a shell-quoted `--all` command that repeats your target, `-w`, and `--root`:

```text
⋯ older history exists — rimz transcript '#cli-docs' --all
```

The hint also appears for an empty scope: it says older workspace history exists, not that the selected scope has older entries. While following, the command always carries `--root <project root>`. When the prior-session note below prints, it already names the `--all` command, so the older-history hint is left out. `--all` reads every retained file. Channel discovery across workspaces uses the same 30-day window; pass `--root <path> --all` to read an older channel in a known workspace. Follow stays windowed and conflicts with `--all`.

By default a view starts at the current live cohort: the earliest registration among the live root agents in scope (or the targeted agent, for an agent view). After a same-name team or worktree relaunch, the view opens on the living conversation. A message written before that registration but delivered after it arrived in the living conversation, so it stays in the default view. Earlier entries stay in the log, and a note on stderr counts them:

```text
⋯ 12 earlier entries from a prior session (Fri, Sep 11 2026) — rimz transcript --all
```

`--all` prints the earlier entries first, then a faint rule before the current cohort's entries: `Live · earlier today · 14:02` when its first entry is from today, otherwise `Live · Fri, Sep 11 2026`. The note's date in parentheses takes the same two forms, for the newest earlier entry. When nothing in scope is live, or every entry predates the cohort, the scope within the chosen history window prints without a rule.

The suggested command repeats the target, `-w`, and `--root` you supplied, shell-quoted for pasting. The note is withheld when the tail (`-n` or the default bound of `20`) drops any current-session entry, and while following.

## Read the human view

This is a piped channel view: a user's prompt with the agent's reply threaded beneath it, then a hand-off that opens its own exchange.

```text
#cli-docs

 user  → @codex  14:02
Draft the transcript reference from the code.
│
│ @codex  14:09
│ Drafted docs/reference/cli/transcript.md. Asking @claude to review it.

@codex → @claude  14:09
Review docs/reference/cli/transcript.md against the transcript CLI code.
│
│ @claude  14:15
│ Two drifts: @all reads every channel, and --json drops focus for channel targets.
```

### Headers and grouping

A view of one channel, and an agent view whose agent has a channel, opens with a `#<channel>` line and drops the `#channel` suffix from handles. A view across channels (`@all`, or no target outside a channel) has no such line, and each handle keeps its suffix.

Each header names the sender, then `→` and the receiver when there is one, then the time as `HH:MM` in the configured [`timezone`](../../guide/configuration.md#sidebar-rendering), else the system zone. Human senders show as the `user` chip, and every RimZ-origin entry (system prompts, waits, and fleet or subagent reports) shows as the `rimz` chip. Consecutive entries from the same rendered sender to the same receiver share one header when they fall within 5 minutes of each other, on the same day, in the same margin or thread. A rule labelled `Today` or with the date (`Sat, Jun 27 2026`) marks a change of day.

A message's time is its creation time when known, otherwise its recorded time. When delivery trails creation by at least 60 seconds, the header reads `12:41 · delivered 12:45`. Delivery on a different local date includes that date, as in `23:58 · delivered Mon, Jun 29 2026 · 00:02`. Such a line gets its own header, and the next line cannot share it. Older entries without a recorded creation time keep their original timestamp.

Lines read in the order they arrived: a message sits where it was delivered, which is where the conversation it opens continues. Its printed time is when it was written, so a waiting message can show an earlier time than the line above it, and says `delivered` whenever that gap reaches a minute.

### Threads

Each conversation starts at the margin, with replies behind a `│` spine one level deep. A reply back to the sender continues the exchange only while it is the latest conversation; once another conversation's message, prompt, or flip intervenes, it opens at the margin. A hand-off to a third agent also opens its own exchange, as does a reply whose parent is outside the view. Messages, prompts, and flips keep their arrival order; turn output sits beneath the message that opened its turn, however late it ran. When one turn answers two opening messages, its output sits under the later opener without merging their threads. A thread entry on a different day from its first line shows the date in its header (`Mon, Jun 29 2026 · 00:02`).

Output with no recorded parent, such as the reply to a prompt typed directly into the agent's pane, threads beneath that agent's most recent opening message, which is the last one delivered before the output ran. It stays at the margin when that opener is hidden (see [What the human view hides](#what-the-human-view-hides)). `--flat` turns threading off and leaves the lines in arrival order.

### Bodies

On a styled terminal, bodies render markdown (headings, emphasis, links, lists, code, quotes, tables) wrapped to the margin or thread width. Piped output and `--color never` print the markdown as written; `--color always` forces rendering. `@agent` and `#channel` mentions are highlighted, and provider API errors print as the agent's lines in the error tone.

### Asks

A blocking question or plan approval prints as a card behind its own `│` spine: the question, each option as `○ <label>` with its description beneath, and the answer folded in as `● <label> — <answerer>`, followed by ` · “<note>”` when the answer carries a note. A choice outside the options prints as `● other: <text>`, and a question without options shows the answer text after `●`. An ask without structured questions prints its text, then the answer. A card with no recorded answer ends in `◌ unanswered`. A prompt the user submits while the ask is open counts as its answer and folds into the card. An ask continues the agent's preceding block on the same day even after the 5-minute window.

An answer stays with its ask, even when another channel's conversation intervenes. If the question is no longer in the log, the answer prints as its own card under a `user → @agent  HH:MM` header, with the recorded question and `● <chosen> — user`. An answer without recorded question text prints as a plain body instead. Following reprints the ask card when its answer arrives.

### Stage flips

A [`rimz teams flip`](./teams.md#flip-the-board-to-the-next-stage) prints inside the channel's conversation as a flip line:

```text
@claude  14:10
⇢ Explore → Plan  notes written
⇢ Plan → Implement  14:13
```

The transition prints in the accent tone and the note faint, with further note lines hanging beneath. A flip continues its flipper's most recent non-answer line in the same channel when that line is within 5 minutes and belongs to the latest conversation, adding its own `HH:MM`; otherwise it opens a block under its own header. A flip with no prior stage reads `⇢ Plan · opened`, and a flip to the current stage reads `⇢ Plan · re-opened`. Flips come from the [`team.stage` signal](./teams.md#the-teamstage-signal) in the active event log, so flips older than the last event-log rotation do not print.

## What the human view hides

Channel and room human views (`#<channel>`, `@all`, `@all#<channel>`, or no target) leave out RimZ's own deliveries, so a multi-agent conversation shows the work and not the wakeups that resumed it. One-agent views (`@<handle>`, `@<handle>#<channel>`, `@me`, `@leader`, `@leader#<channel>`, a pane id, a session id, or `run_<id>`) keep every one of them, rendering each RimZ-origin entry with the `rimz` chip and threading its turn's replies beneath it. `--json` keeps every entry in every scope.

| Hidden in channel and room views | Source |
| --- | --- |
| Fleet digest | The status-only `SUBAGENT_REPORT` from `@rimz` when an agent's launched subagents settle, or `AGENT_REPORT` for a fleet containing solo agents. |
| Wait | A [`rimz shell`](./shell.md), [`rimz watch`](./watch.md), or loop delivery-row delivery, signal, stage, keepalive, deadline, restarted-child, stalled-child, queued, undelivered, or unknown notice from `@rimz`. |
| `rimz` prompt or command | A prompt or command RimZ sent without a header, such as a nudge, a `rimz message --no-from` send, or a system `/compact`. A loop-spawned run's launch prompt is also hidden in channel and room views. |

In channel and room views, each hidden entry takes with it the agent's replies and error output in the turn it opened. Three things stay visible: an ask raised in that turn, the output of a turn that asked the user, and any message the agent sends. A turn opened by both a hidden entry and a visible message stays visible. Target one agent or pass `--json` to read those entries.

## Tail with `--last`

Without `-n`, the human view keeps the last `20` entries in display order, after any channel-view hiding runs (so in a one-agent view, RimZ entries count toward the bound). This bound also applies with `--all`, `--flat`, and to the first view when following. `-n 0` reads every entry; `-n N` chooses another bound. One entry is one message, however many lines its body takes; an ask card and its folded answer together count as one. An answer goes with its ask: a tail that drops an old ask also drops its answer, however recent. An answer to an archived ask likewise stays in the archive. The JSON tail keeps or drops the same pair. When the cut lands inside a thread, the tail widens back to the displayed thread's first line so the conversation keeps its opener. `--flat` keeps arrival order instead, so a cut that leaves an answer without its ask uses the answer-card fallback.

When the default bound hides entries, a separate faint line on stderr counts the displayed entries before and after the cut:

```text
⋯ last 20 of 42 entries · -n 0 for all
```

The count can exceed `20` when a thread keeps its opener. No bound note prints when nothing was cut or `-n` was supplied explicitly. The prior-session note never prints alongside it: that note appears only when the whole current session is shown, because it fits the bound or `-n 0` was passed. JSON has no default bound; an explicit `-n N` applies to it the same way.

## Empty results

All views, including `--json` and `--follow`, require an existing room. Outside a room the command exits `1` with ``no room at <root>: run `rimz start` there, or pass --root <room>`` before reading or following anything.

A resolved live agent with nothing to show exits 0 and prints `@handle#channel has no messages yet (launched 37s ago, no turn opened)` on stderr (without the suffix when it has no channel). The age uses its recorded launch time; once a turn has opened, the `no turn opened` clause disappears. Without a recorded launch time, it prints `@handle#channel has no messages yet`. An agent found only in history reads `No conversation for @handle#channel yet.`. When entries exist in a channel or room scope but the human view hides them all as RimZ automation traffic, it prints `<scope> shows only RimZ traffic: N entries hidden (--json shows them)` instead. A channel or room scope with nothing to show also exits 0: `No conversation for #<channel> yet.`, `No conversation for <target> yet.`, or `No conversation for this room yet.`; an empty log without an agent target reads `No conversation recorded yet.`. With `--json`, stdout gets `{"entries": []}`, plus `"older_omitted": true` when older weekly files were skipped. An unknown agent is an error, not an empty conversation.

With `--follow`, an empty first view prints nothing and waits. Following honours `-n` for the first view and keeps the selected channel and `--flat` rendering for subsequent entries, until interrupted or the output pipe closes.

## JSON output

`--json` prints one object with the selected entries in arrival order (`delivered_at` when it is there, otherwise `at`), hidden entries included. There is no default entry bound; pass `-n N` to bound the result explicitly.

With `--follow`, every entry is one JSON object per line, including the first view, without an envelope.

| Field | Present | Value |
| --- | --- | --- |
| `channel` | When the view has a channel | The channel name, without `#`. |
| `focus` | Agent targets only | The focal agent's handle. |
| `entries` | Always | The entries, described below. |
| `archived_count` | When prior-session entries are left out | How many entries read were from before the current live cohort and left out, including ones a channel or room human view hides. |
| `older_omitted` | When older weekly files were skipped | `true`; `--all` reads that older retained history too. Present even for an empty result, absent with `--all`. |

Each entry carries these fields. A field shown as optional is absent when empty or false.

| Field | Value |
| --- | --- |
| `from` | Sender identity: `user` for a human prompt or answer, `rimz` for a system prompt or command, `@rimz` for a harness notice, otherwise the agent's handle. |
| `origin` | Always present: `human`, `agent`, or `harness`. Classifies authorship independently of the sender's display handle. |
| `to` | Optional. The receiving agent's handle. Absent on agent output and flips. |
| `at` | The creation time when known, otherwise the recorded time, RFC 3339 in UTC. |
| `delivered_at` | Optional. The delivery record time when creation time is known, RFC 3339 in UTC. Included even for waits shorter than 60 seconds. |
| `text` | The body. For a flip, the note. |
| `message_id` | Optional. The id of the delivered message this entry records. |
| `reply_to` | Optional. Ids of the messages that opened the turn this entry belongs to. |
| `error` | Optional. `true` for a provider error. |
| `questions` | Optional. An ask's questions: `question`, `options` (a label string or `{label, description, caution}`), `multi_select`, `has_option_previews`. |
| `answers` | Optional. An answer's picks: `question`, `chosen` (a list of strings), `note`. |
| `stage` | Optional. A flip: `team`, `from`, `to`, `owner`, `by`. |

Entries carry no kind field. A system prompt or command reads `from: "rimz"`, never `user`. A flip reads `user` when a human flipped it. A system `/compact` carries `origin: "harness"`; a command requested by a human or agent keeps that caller's origin. Agent replies remain `origin: "agent"` even when a channel or room human view hides them with a harness opener. `reply_to` records causality as delivered. The human view builds threads from it, but only from turn output and replies back to the sender, so two entries linked in JSON can print in separate exchanges.

## Exit codes

The command exits `0` when it prints a view, including an empty one, and while following it runs until interrupted. It exits `2` for an invalid command line, such as `--follow` with `--all` or a non-numeric `-n`. Every refusal below exits `1`, with the message on stderr.

| Message | Cause |
| --- | --- |
| ``no room at <root>: run `rimz start` there, or pass --root <room>`` | No room exists for the resolved workspace. |
| `#<channel> has conversations in several workspaces: ...` | An explicit channel matches more than one other workspace; see [Channels in other workspaces](#channels-in-other-workspaces). |
| ``channel target must be `#<name>` `` | The target is a bare `#`. |
| ``channel suffix in target `<target>` must name a channel`` | The target ends in `#`, such as `@codex#`. |
| ``target `<target>` names channel `#<channel>` but --worktree names `<flag>` `` | The target's channel and `-w` disagree. |
| `run <id> has not bound an agent session yet` | A `run_<id>` target whose agent has not registered. |
| The live resolver's no-match or ambiguity error | An agent target matched nothing, or matched several; see [One agent](#one-agent). |

## See also

- [`rimz agents logs`](./agents.md#logs): the same conversation view, with a smaller flag set and JSON envelope.
- [Messaging guide](../../guide/messaging.md): sending messages and reading conversations back.
- [Internals: the transcript](../../internals/harness/transcript.md): entry kinds, causal links, and how threads are assembled.
