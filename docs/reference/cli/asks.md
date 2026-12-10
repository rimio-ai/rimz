# Asks and answers

An ask is a permission prompt, a diff review, a plan approval, or a question. Blocking asks own an agent's input; async and raised questions do not. `rimz asks` reads the open asks as structured data. `rimz answer` answers a supported blocking ask by typing into the agent's own prompt UI, the same keys you would press in the pane, or answers a raised ask by sending a normal prompt. Every agent whose questions reach RimZ shows up in `rimz asks`; native answers work for Claude, Codex, Pi, and Antigravity, within the limits in [What each agent accepts](#what-each-agent-accepts), and raised asks work across providers. The workflow is taught in [the messaging guide](../../guide/messaging.md#asks-and-answers), and which agents surface their native asks at all is in [agent support](../agent-support.md).

## Raise or withdraw an ask

```sh
rimz asks raise                            # ask with this turn's final reply
rimz asks raise "Ship now or after the review?"   # the same, with the card's brief
rimz asks raise @coder "Please review the result"
rimz asks withdraw @coder
```

A self raise (bare, `@me`, or your own address) arms for the current turn. Its TEXT, when given, is the one-sentence brief the card shows, and the full question goes in the turn's final reply. The [`ask` MCP tool](./mcp.md#tools) makes the same raise with its `brief`, returning `ask:<id>` (the last 8 characters of the stored ask id), and the [`stop` MCP tool](./mcp.md#tools) withdraws the caller's own armed or open ask by that id. It appears only after a clean end, with that final reply as its text. An errored or interrupted end, or a later turn without a clean end, drops the armed ask; a turn parked on background work leaves it armed. Providers with no captured final reply, including Hermes, may open an ask without text: inspect the pane. Kimi and Hermes report interrupts as clean ends, so those can open an ask too. A subagent launched through `rimz subagents` cannot raise on itself (through `rimz asks raise` or the `ask` tool): the raise exits `1` or fails with `a subagent cannot ask the user`, raises nothing, and its question goes in its result instead. A raise on that subagent from another agent or a shell works as for any agent.

An outside raise opens immediately. Without TEXT it uses the last reply recorded after the latest submitted prompt, and only on a cleanly resting agent: status `idle` or `success`, with no in-flight wait and not parked on background work. It refuses when that reply was not captured. With TEXT, which is both its brief and its full text, it can target an agent that is still working; the ask stays listed while the card keeps its real status. A raise refuses when the user already replied to the turn it would ask about. Closed agents, provider subagents, and agents without a registered session of their own refuse both raise and withdraw. A later human prompt closes the ask, including a prompt that was already submitted but not yet observed when the raiser read the agent. Compaction (the provider's compaction command as the first word of the prompt: `/compact`, or `/compress` for Qwen, Droid, and Hermes, including `agents compact`) never closes it. Agent messages, harness notices, subagent reports and reading the card leave it open. Typing into a supervised child's pane closes it as on a root, while the child's task, which RimZ submits for its parent, leaves it open.

While an agent's ask is open, including a self raise opening at the clean end of its turn, its supervised turn run stays open instead of completing, so a `stay: false` agent keeps its pane until the ask is answered or withdrawn. The agent is not idle-stopped or hibernated, and a workflow step waiting on it pauses its step and run timers.

The answer commands printed for raised asks name the ask id, so they still answer that question when the agent also has a native prompt open.

A sole positional starting with `@` is a target; other sole positionals are text for yourself. To raise text starting with `@`, put it after `@me`. Two positionals whose first does not start with `@` exit `2`, as does empty text. Use `--` before text starting with `-`. A plain user shell must name a target; omitting it exits `2` with the explicit command to use. `withdraw` is open to anyone, removes only a raised ask, and exits `1` when none exists. A new raise replaces the previous one. The receipts are `raised <ask_id> on <handle>`, with `; the turn's final reply becomes the ask` added for a self raise, and `withdrew <ask_id> from <handle>`. `raise` and `withdraw` ignore `--all` and `--json`.

Raised asks show KIND `raised`. Their card line is the brief whole, collapsed and capped at 160 characters; without a brief, it is the text's first question sentence, otherwise its first non-blank line, capped alike. `show` keeps the full text and the answer footer. A raised ask offers no options. An agent raiser's handle appears as `raised by @handle`; user shells and scripts have no agent attribution. Raise, withdraw, answer closes, lifecycle closes and card marks leave audit events, not conversation entries.

## List open asks

```sh
rimz asks                 # open asks in the current channel
rimz asks --all           # every channel
rimz asks --json          # the same rows as JSON
```

`rimz asks` and `rimz asks list` are the same command and take the same flags.

For Codex launched in `auto` or `auto-approve` mode, permission requests under automatic review are omitted from both the table and `--json` for 60 seconds after arrival. If no later event clears the ask, it appears on the next read at or after 60 seconds, unless the rollout shows that the asking Code Mode cell finished, which closes the ask and keeps Running. If the turn ends on a provider error instead, the ask closes and leaves the list, before or after that point; the agent shows paused or failed with the provider's message. Questions and plan approvals are not delayed. Explicit `rimz asks show` and `rimz answer` still resolve the raw ask during review; pane-input guards still apply. See [Codex's mode and native-child limits](../../internals/agents/adapter_codex.md#asks-and-answers).

A turn-ending error removes an older ask from the list in any mode, but only a recorded Auto, Auto-approve, or Yolo row also releases pane input. Other modes, including unknown mode, keep it reserved until the agent's next activity when the ask was still unanswered at the error, because a background Code Mode approval may still be live. Auto-continue does not nudge those panes.

| Flag | Effect |
| --- | --- |
| `--all` | Include asks from every channel. Outside a channel the list already covers every channel. |
| `--json` | Print a JSON array of [ask rows](#ask-json), `[]` when nothing is open. |

The table has the columns `AGENT`, `NAME`, `KIND`, `AGE`, and `ASK`, oldest ask first, and ends with the line `rimz asks show <agent> prints the full prompt`. `AGENT` is the bare address of the agent whose pane holds the ask (a provider subagent's ask reads as described below), and `NAME` is that agent's name written as an address (`@round-binder`) when it differs from the handle, `-` when it does not. `KIND` is `permission`, `diff review`, `plan approval`, `question`, `question (async)`, or `raised`. Each row has a second line with the next command to run. Permissions point to `rimz agents focus` first, so you can inspect the full tool call before deciding. Supported questions offer an `answer` command; unsupported prompts point to the pane. `ASK` previews the first question, with its numbered options for a question, or names how many additional questions follow. A plan previews the plan's first line rather than its approval header. With no open asks the command prints `no agent in #<channel> is asking anything — rimz asks --all shows every channel` and exits `0`; where the list already covers every channel (with `--all`, or outside a channel) the line is `no agent is asking anything`.

A provider subagent (a child the agent spawned inside its own session) that raises a prompt appears as `child-name (via @root)`, because the prompt is drawn in the root agent's pane. `NAME` carries the root's name, and `asks show` writes it inline when it differs (`via @root (@round-binder)`). In JSON, `agent.handle` is the root's address and `agent.name` is the child. A child whose root agent is no longer live is left out of the list. Target a child's ask by its `ask_id`.

## Show one ask

```sh
rimz asks show @planner
rimz asks show ask_89abcdef --json
```

The target is an agent address or an ask id. An address resolves in the current channel, as everywhere else ([addressing agents](./agents.md#addressing-agents)); an ask id matches in any channel. An ask id is `ask_` and the last 8 characters of the stored id, as every human row and answer command prints it. The stored 16-character id that `--json` prints as `ask_id` works too, and a short id that several open asks share selects the newest of them.

Omitting `show`, as in `rimz asks @planner`, exits `2` and suggests `rimz asks show @planner`. The same redirect applies to a bare handle or ask id.

The human form prints a header line, the agent's context message when present, and each question with its numbered options:

```console
$ rimz asks show ask_m40cg6m6
ask_m40cg6m6  @coder#probe (@brave-yard)  question · 5s

Choose a rollout
  1. safe
     Stage the rollout
  2. fast

answer here:  rimz answer @coder#probe <1|2>
```

The context lines render as Markdown under the [agent prose](../cli.md#agent-prose) rule. Questions are numbered only when an ask has more than one, and an option with a caution prints it after the label, as in `1. approve [caution: enables auto-accept for subsequent edits]`. A permission's detail is labelled a summary: the pane shows the full tool call. The closing block gives the answer command, any actions reserved for the pane, and its focus command.

`show` exits `1` when the address resolves to an agent that is not asking, when the ask id matches no open ask or is malformed, or when a subagent's root agent is gone. `answer` exits `2` for these cases. An unmatched id may have been answered, replaced, or never existed; `rimz asks` lists the open ones.

## Ask JSON

`rimz asks --json` prints an array of rows and `rimz asks show --json` prints one:

```json
{
  "ask_id": "ask_0123456789abcdef",
  "agent": { "handle": "@planner#auth", "kind": "claude", "channel": "auth" },
  "kind": "question",
  "delivery": "blocking",
  "since": "2026-07-09T12:00:00Z",
  "detail": "Choose a rollout",
  "raised_by": null,
  "context": "A staged rollout limits the blast radius.",
  "questions": [
    {
      "question": "Choose a rollout",
      "options": [
        { "label": "safe", "description": "Stage the rollout", "mutates_trust": false, "caution": null },
        { "label": "fast", "description": null, "mutates_trust": false, "caution": null }
      ],
      "multi_select": false
    }
  ]
}
```

| Field | Meaning |
| --- | --- |
| `ask_id` | The ask's id. Pass it to `answer` to answer this prompt and no later one. |
| `agent.handle` | The agent's address; for a provider subagent, the root agent's address. |
| `agent.name` | The subagent's name. Present only on a provider subagent's ask. |
| `agent.kind` | The harness, such as `claude`. |
| `agent.channel` | The agent's channel. Absent when it has none. |
| `kind` | `permission`, `diff_review`, `plan_approval`, or `question`. |
| `delivery` | `blocking` owns the agent's input; `async` is a native question asked while continuing; `raised` is an explicitly raised question, independent of native input ownership. |
| `since` | When the prompt opened. |
| `detail` | The shared prompt summary: the first line of the first structured question, otherwise the recorded summary, such as a permission ask's tool call. On a raised ask, the card line described in [Raise or withdraw an ask](#raise-or-withdraw-an-ask). `null` when there is none. |
| `raised_by` | The raising agent's handle, or `null` for a user shell or a native ask. |
| `context` | The message the agent wrote just before raising the prompt; on a raised ask, the ask's full text. Absent when there is none, and always absent on permission asks. |
| `questions[].question` | The question text. |
| `questions[].options[].label` | The option label, which `answer` accepts as a selector. |
| `questions[].options[].description` | The option's description, or `null`. |
| `questions[].options[].mutates_trust` | `true` exactly when `caution` is set. |
| `questions[].options[].caution` | What choosing the option changes beyond this prompt, such as Claude's `approve` turning on auto-accept edits. `null` otherwise. |
| `questions[].multi_select` | Whether the question takes several options. |

Permission and plan asks carry one question whose options are only the actions `answer` can deliver for that agent. A raised ask carries one question, its card line, with no options. A Codex permission ask carries no options, because none can be answered from outside the pane.

### Questions while Codex works

Codex async questions appear individually, with `delivery: "async"` and `kind: "question"`. The human list marks them `question (async)`. An agent address selects its blocking ask first, otherwise its oldest async question; an ask id selects that exact question. Async questions do not pause work or park messages. An answer removes only its question; an ordinary or steered prompt clears every listed question, as does closing the turn. A question skipped locally with Ctrl+] may remain listed until then.

`rimz answer` refuses async questions with exit `3`, sends no keys, and records no answer. Focus the Codex pane and press Shift+Left to answer in its question editor.

Codex may hold an answer given in the pane until a later tool boundary. The question stays listed until RimZ observes that answer, an ordinary prompt, or the turn closes. On Codex 0.156 through 0.158, an ordinary prompt clears RimZ's list even though Codex may still show the questions. A question queued between Codex accepting a prompt and reporting it to RimZ can also disappear from the list while remaining in the pane. In both cases, answer in the pane.

## Answer an ask

```sh
rimz answer @planner 2
rimz answer @planner safe
rimz answer @planner 1,3
rimz answer @planner --text "Use the staged route"
rimz answer ask_89abcdef --json answers.json
rimz answer ask_89abcdef --json < answers.json
```

The target is an agent address or an ask id, resolved as for [`show`](#show-one-ask). One command answers the whole ask, every question at once.

For a raised ask, `answer` sends the free text (`--text`, or `text` through `--json`) as a normal message at the next completed-turn boundary, attributed to the caller. A successful dispatch closes that ask and prints `answered <handle>: <choice>  <ask_id>  message <message_id>`. A failed dispatch leaves the ask open and exits `1`, and an ask answered or replaced before dispatch exits `2`. A raised ask has no options, so a selector exits `3`: use `--text` or reply in the pane. This path does not type native answer keys or wait for native confirmation, so `--wait` and `--no-wait` have no effect.

| Flag | Effect |
| --- | --- |
| `SELECTORS...` | One selector per question, in order. |
| `--text <TEXT>` | A free-text answer. Only for an ask with exactly one question, and not together with selectors. |
| `--json [FILE]` | Read [structured answers](#structured-answers) from `FILE`, or from stdin when `FILE` is omitted. Not together with selectors or `--text`. |
| `--wait <DURATION>` | How long to wait for the agent to confirm. Default `30s`; takes `s`, `m`, or `h`. Not together with `--no-wait`. |
| `--no-wait` | Return once the keys are sent, without waiting for confirmation. |

A selector is a one-based option number or an option label. Labels match case-insensitively (ASCII only), and a selector made only of digits is always read as a number. Separate several options with commas (`1,3`) on a multi-select question. The number of selectors must equal the number of questions, and an option may be chosen only once.

### Structured answers

Structured input is a JSON array with one object per question, in order. Use it for an ask with several questions that needs free text, or to combine picks and text on one question:

```json
[
  { "pick": ["safe"] },
  { "pick": [1, 3] },
  { "text": "Notify the release channel" }
]
```

`pick` takes option numbers or labels, and `text` takes free text. An object needs at least one of them, and unknown keys are ignored. Whether an agent accepts `text`, or `pick` and `text` together, is in [What each agent accepts](#what-each-agent-accepts).

### How an answer is delivered

`answer` checks everything it can before it touches the pane, then sends the whole answer as one uninterrupted write:

1. Validate every answer against the ask's questions and the agent's supported actions. A failure exits `3` and sends nothing.
2. Find the pane the agent is in now, from the multiplexer's listing, and wake it when the agent is hibernated.
3. Wait up to 30 seconds for any other RimZ write to the same pane (a message, another answer) to finish, then hold the pane until the answer is sent. `--no-wait` does not skip this wait. Then read the listing again: when the agent left the pane meanwhile, another session of the agent holds it, or the listing cannot be read, no key is sent and the command exits `2`.
4. Check that the ask read in step 1 is still the agent's open ask. A prompt answered or replaced in the meantime gets no keys, and the command exits `2`. This check runs for an address target too.
5. Send the keys. A provider subagent's answer goes to its root agent's pane.
6. Wait for confirmation: the blocking ask closes or the agent records an answer for it. When the agent recorded none, RimZ records the answer in the agent's transcript itself. `--no-wait` stops before this step.

On success `answer` prints `answered <handle>: <choice>  <ask_id>`, or `sent answer to <handle>: <choice>  <ask_id>` with `--no-wait`. The choice includes selected labels, quoted free text, and any selected option's caution. A child appears as `child (via <root handle>)`. Errors print `error: <message>` on stderr. With no answer supplied, the error lists the ask's choices and the next command, and the command exits `3`. A blocking ask that closes during step 6 for any reason, including being dismissed in the pane, counts as confirmed.

### Exit codes

`answer` exits with its own codes, so a script can tell a stale ask from a rejected answer:

| Code | Meaning |
| --- | --- |
| `0` | The agent confirmed the answer, or `--no-wait` sent it. |
| `1` | No room, the store could not be read or written, a hibernated pane could not be woken, or a raised ask's message could not be dispatched. |
| `2` | The target is not an agent or not asking, the ask id is malformed or matches no open ask, the ask was answered or replaced before sending, the agent's kind has no adapter, the agent has no live pane, the agent left its pane or another of its sessions holds it, the multiplexer could not be listed, the pane stayed busy for 30 seconds, or sending failed. A send that fails partway may leave some keys in the pane. An invalid command line (such as `--wait 5d`, or `--wait` with `--no-wait`) also exits `2`. |
| `3` | No answer was given, the answer is invalid for the ask, the `--json` input cannot be read or parsed, or the agent does not support the answer, including an ask answered only in the pane and Codex async questions. |
| `4` | A blocking ask's keys were sent, but the agent did not confirm before the `--wait` deadline. Do not resend. The error gives `rimz asks show` and `rimz pane capture` commands to check. |

`rimz asks` follows the [CLI-wide exit codes](../cli.md#exit-codes).

## What each agent accepts

`rimz answer` answers only what an agent's prompt UI lets it drive and confirm. Other supported agent kinds route you to their pane with `rimz agents focus` and exit `3`. Codex permissions do the same, with or without a selector. An agent whose kind has no adapter fails with the adapter lookup error and exits `2`.

| Agent | Question | Permission | Plan approval |
| --- | --- | --- | --- |
| Claude | Single picks, multi-select picks, and free text. Picks and text together only on a multi-select question, through `--json`. | `allow`, which approves the current tool call once. | `approve`, which approves the plan and turns on auto-accept edits. |
| Codex | Blocking questions: one pick per question; free text and custom options are refused. Async questions: refused; focus the pane and press Shift+Left. No multi-select. | Refused. | `implement`, which picks "Yes, implement this plan" and switches Codex from Plan mode to Default mode. |
| Pi | Single picks, multi-select picks, and free text, on every questionnaire question. Picks and text together are refused. An extension dialog (`ui_prompt_start`) exposes one optionless question; `--text` types the text into the dialog and presses Enter. | Not raised. | Not raised. |
| Antigravity | Refused (questions stay in Antigravity's pane). | `allow`, which approves the current root confirmation card once (`1`, no Enter). Relayed subagent confirmations stay in the pane. | Not raised. |

Pi questionnaire asks come from the [`@juicesharp/rpiv-ask-user-question`](https://github.com/juicesharp/rpiv-mono/tree/v2.7.1/packages/rpiv-ask-user-question) extension, and the in-turn `ctx.ui` extension dialogs the RimZ extension forwards ([which ones](../../internals/agents/adapter_pi.md#extension-dialogs)) open optionless questions; Pi raises no permission or plan prompts of its own. Cancel and "Chat about this" stay in the Pi pane.

Every other action stays in the agent's pane: denying a permission, a persistent grant, keep-planning, refinement text, and Claude's manual-review approval. Dismissing a Claude prompt with Escape emits no lifecycle event, so RimZ could not confirm a deny or keep-planning it sent. A refused action exits `3` and names the pane as the place to take it.

You can always answer in the pane instead. When you dismiss a question or plan approval there and type a new prompt, RimZ records that prompt as the ask's answer.
