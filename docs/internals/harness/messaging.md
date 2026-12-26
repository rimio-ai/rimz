# The message system

> How text reaches a running agent: the durable record, the delivery decision, the pane write, the compaction commands and cache pings that ride the same path, the shared turn reader, and the channel lanes that scope addressing. The code is `crates/rimz/src/message/`. [fleet.md](./fleet.md) maps this area and owns the [address grammar](./fleet.md#the-address) this module resolves through. [transcript.md](./transcript.md) owns the conversation log that confirmed deliveries write and the ask records that hold delivery back. For users, the command is [cli/message.md](../../reference/cli/message.md).

## What the module does

RimZ gives an agent work by typing into its pane. Agents run their stock CLIs in real terminal panes with no API into them, so `rimz message` types on behalf of a human, a script, a loop task, or another agent.

The receiver is usually busy. It can be mid-turn, blocked on a permission prompt, compacting its context, or not yet launched. Typing at the wrong moment either redirects work in flight or leaves text in a composer nobody submits. One rule handles every case:

> **The durable record is the message. The pane write is only an attempt.**

Every send persists a `MessageRecord` before a byte reaches a pane. If the receiver can take the text now, the same call writes it and marks the record `Sent`. If it cannot, the record stays `Queued`, unless the attempt has [no retry path](#terminal-states), and the agent's next turn boundary delivers it, oldest first within each precedence rank ([the FIFO hold](#the-fifo-hold)). A busy agent, a closed and reopened room, a failed multiplexer write, or a crash between claim and send loses nothing, because the text lives in the record.

The rest of the page follows from that rule: how a record decides it is ready, who wakes up to deliver it, how a write is confirmed, and what happens when confirmation never arrives.

## Module layout

| File | Owns |
| --- | --- |
| [`message.rs`](../../../crates/rimz/src/message.rs) | Record construction per recipient, delivery gates, schedule parsing, the send pacing knobs, and delivery-row enrichment. |
| [`message/dispatch.rs`](../../../crates/rimz/src/message/dispatch.rs) | One send request end to end, from target resolution to park or live. |
| [`message/deliver.rs`](../../../crates/rimz/src/message/deliver.rs) | Readiness: the ordered delivery check, the delivery attempt and its failure recovery, condition evaluation, and the sweep. |
| [`message/premise.rs`](../../../crates/rimz/src/message/premise.rs) | The [premises](#message-premises) that need the harness, and their withdrawals. |
| [`message/send.rs`](../../../crates/rimz/src/message/send.rs) | The pane write, from the decision under the pane lock to the submit keys. |
| [`message/synthetic.rs`](../../../crates/rimz/src/message/synthetic.rs) | RimZ-authored text for a card, its delivery attempt, and the recorded miss. |
| [`message/stall_interrupt.rs`](../../../crates/rimz/src/message/stall_interrupt.rs) | The stall interrupt's send and its outcome. |
| [`message/compact.rs`](../../../crates/rimz/src/message/compact.rs) | Standalone compaction and the continue it owes ([Compaction commands](#compaction-commands)). |
| [`message/turn_wait.rs`](../../../crates/rimz/src/message/turn_wait.rs) | The [shared turn reader](#the-shared-turn-reader). |
| [`message/announce.rs`](../../../crates/rimz/src/message/announce.rs) | The prompts a blocking wait stops on to announce ([the message stop](../../reference/cli/agents.md#wait)). |
| [`message/fire.rs`](../../../crates/rimz/src/message/fire.rs) | The host's side of the clock: read the wake stamp and spawn the sweep. |
| [`store/message.rs`](../../../crates/rimz/src/store/message.rs) | The record schema and vocabulary, card matching, FIFO, claim, and batch selection, prompt alignment for [confirmation](#confirmation-and-retry), and the submitted-prompt origin classifier. |
| [`store/message/codec.rs`](../../../crates/rimz/src/store/message/codec.rs) | The JSONL codec for the live queue and terminal history. |
| [`store/message/sender_notice.rs`](../../../crates/rimz/src/store/message/sender_notice.rs) | [Sender notice](#sender-notices) text and live-sender resolution. |
| [`store/writer/queue.rs`](../../../crates/rimz/src/store/writer/queue.rs) | Every status transition, under the workspace lock; the status enum carries vocabulary, not rules. |
| [`cli/message/`](../../../crates/rimz/src/cli/message) | Flag parsing, rendering, and the inbox verbs. |
| [`hook_drain/lifecycle/delivery.rs`](../../../crates/rimz/src/hook_drain/lifecycle/delivery.rs) | The hook side: confirm sent records and spawn the delivery helper at turn boundaries. |

Three neighbours carry pieces this module depends on. [`address.rs`](../../../crates/rimz/src/address.rs) resolves `@handle#channel` addresses, binds a match to a pane, and renders handles. [`transcript.rs`](../../../crates/rimz/src/transcript.rs) is the conversation log. [`harness/lanes.rs`](../../../crates/rimz/src/harness/lanes.rs) decides a launch's lane and owns the lane-name rules.

The layering runs one way: `dispatch` calls `deliver` and `send`; `compact` and `stall_interrupt` call `synthetic`; `synthetic` calls `deliver`; `deliver` calls `send`; and `send` calls the store, the mux, and the hosting lookup. Nothing calls back up.

## The record

A record is keyed on a card, the logical agent identity the [rollup](../agents/model.md#the-rollup) tracks: a kind plus a session id, with the stable `agent_name` as a second key, and the receiver agent's `launch_id` once it resolved to a launched row. The name lets a message address an agent before it registers a session, and a record queued against a provisional `launch_*` id joins the real session's queue once registration lands. When both the record and a row carry a launch id, `crates/rimz/src/agents/state.rs::AgentCardRef` matches on those, across kinds, or on the same kind and session id: the record follows its [agent](../agents/instances.md#agents-sessions-and-epochs) through a restart, molt, or rebound launch, and an unrelated agent that later takes the handle is not its receiver. A record without a launch id (an older binary wrote it, or RimZ did not launch the agent) matches by kind and session or name, so it follows a same-kind swap and not a cross-kind molt. Each card has one FIFO queue, with `Resume` control messages in a separate lane.

`msg_` ids are workspace-unique and time-sortable, so string order is FIFO order within each precedence rank (`crates/rimz/src/store/message.rs::DeliveryRank`, [the FIFO hold](#the-fifo-hold)). A fresh boundary send assigns its id inside its claim commit, after every record live on the card, which keeps id order across concurrent senders. Replacing the id scheme means replacing the ordering with it.

`crates/rimz/src/store/message.rs::MessageRecord` declares the fields. These rules about them reach past it:

- A `Queued` record carries no `pane_id`: every requeue clears it, so each attempt binds the pane the card holds then.
- `address` and `channel` are the receiver's at enqueue, so `list` and `show` can name it after the live card is gone.
- `automated` marks background orchestration traffic. It never earns a dollar-budget waiver, and it makes a queued command perishable unless the command carries the hand-off premise ([Compaction commands](#compaction-commands)).
- `withdrawn` is set only by a premise withdrawal, so `message show` can tell one from a user's `message cancel`.
- `last_sent_at` survives a prompt requeue, so a late acknowledgement can still settle the record.
- `key_pressed` lets the fold keep a `STALL_INTERRUPT` mark across an untyped terminal ending only after the interrupt key went.
- `queued_notice_at` ([Sender notices](#sender-notices)) and `announced_at` ([the message stop](../../reference/cli/agents.md#wait)) are never cleared, so each is stamped once per record. A requeued copy starts without them.
- `MessageSender::Subagent` decodes, and nothing writes it.

`MessageSender::is_conversation()` splits senders by variant alone, and `automated` plays no part in it. `Human` and `Agent` are conversation traffic. The rest is system traffic: nudges, RimZ's own compaction commands, and deliberately unattributed `--no-from` text.

A successful, non-stale compaction end that names a different known predecessor session in `compacted_from` moves that card's still-queued records to the successor (`crates/rimz/src/store/writer/queue.rs::rebind_queued_messages`). The move preserves ids and FIFO order, including for compact-first prompts deferred before Codex changed sessions. Claimed and sent records stay on their recorded card.

Two counters track two different failures, and they stay separate. `attempts` counts claims, except one that a hold or release gave back, and at `MAX_DELIVERY_ATTEMPTS` the next retryable failure ends the record `Abandoned`. `unconfirmed_sends` counts requeues of a prompt whose write no hook confirmed, and its cap bounds how often a prompt is pasted again ([Reconciliation](#reconciliation)). Commands, steer-only wrap-ups, `STALL_INTERRUPT` prompts, and `on_argv` prompts are never requeued once `Sent`, because they are never resent.

A `soft_compact: "wrap_up"` record (the reminder an older binary steers) never enters boundary selection, batching, or the FIFO hold: only an explicit steer or interrupt claims it. Prompt acknowledgements still confirm it, but operator requeue refuses it as steer-only. [The store's soft-compaction mark](../store.md#fields-the-fold-carries-forward) remembers the reminder's epoch and the owed continue across folds.

### Turn-opening injection sites

These are the producers of queued or launch-time text. A launch prompt is not a queued `Prompt` record.

| Site | Producer and composing symbol | Sender / body queued |
| --- | --- | --- |
| Human or agent message | `crates/rimz/src/cli/message/dispatch.rs::send_message` or the MCP `message` tool (`crates/rimz/src/mcp_tools/message.rs::send`), caller text. `crates/rimz/src/launcher/context.rs::sender_for` resolves identity | `Human` or `Agent` / `Prompt`. `--no-from` and workflow step commands use `System` / `Prompt` |
| Answer to a raised ask | `crates/rimz/src/cli/answer.rs::answer_raised`, the answer text, `sender_for` on the caller | `Human` or `Agent` / `Prompt`. Workflow step commands use `System` / `Prompt` |
| Prompt for a cohort already running | `crates/rimz/src/launcher/reconcile.rs::dispatch_cohort_prompt`, for a fully live cohort and for a partly live team fill with a live leader, `sender_for` on the launcher | `Human` or `Agent` / `Prompt`. Workflow step commands use `System` / `Prompt` |
| Resume prompt | `crates/rimz/src/launcher/mod.rs::queue_resume_prompt`, `sender_for` on the launcher | `Human` or `Agent` / `Prompt`. Workflow step commands use `System` / `Prompt` |
| Fleet digest | `crates/rimz/src/cli/agents_cmd/subagent_report.rs::report_fleet_with_kind`, text from `crates/rimz/src/harness/run/report.rs::compose_digest` | `Harness { notice: SubagentReport }` when every run it lists is a subagent run, else `AgentReport` / `Prompt` |
| Team report | `crates/rimz/src/harness/run/team.rs::report_settled` | `Harness { notice: TeamReport }` / `Prompt` |
| Workflow report | `crates/rimz/src/launcher/workflow_host.rs::report_message`, text from `crates/rimz/src/harness/schedule/run_log/booker.rs::report_text` | `Harness { notice: WorkflowReport }` / `Prompt` |
| Result reminder to a run whose agent has not written its result file | `crates/rimz/src/harness/run/result_file.rs::queue_reminder` | `System` / `Prompt` |
| Called agent whose turn ended without the answer its caller is owed | `crates/rimz/src/harness/call.rs::queue_answer_notice` | `System` / `Prompt` |
| Child restarted with its run open | `crates/rimz/src/cli/agents_cmd/restart.rs::notify_parent_restarted` | `Harness { notice: SubagentRestarted }` / `Prompt` |
| Launched child silent mid-turn, never started, or stopped on a turn error nothing will retry | `crates/rimz/src/cli/agents_cmd/stall_notice.rs::run`, text from `crates/rimz/src/harness/stall_notice.rs::text` | `Harness { notice: SubagentStalled }` / `Prompt` |
| Agent silent mid-turn past `stalled_after_secs` | `crates/rimz/src/message/stall_interrupt.rs::send_stall_interrupt`, text from `crates/rimz/src/harness/stall_interrupt.rs::note_text` | `Harness { notice: StallInterrupt }` / `Prompt` |
| Unfinished team at rest | `crates/rimz/src/harness/stall_nudge/helper.rs::queue` | `Harness { notice: TeamStalled }` / `Prompt` |
| Agent-sent message ended undelivered | `crates/rimz/src/store/message/sender_notice.rs::for_undelivered`, in the commit that ends the message | `Harness { notice: MessageUndelivered }` / `Prompt` |
| Agent-sent message still queued | `crates/rimz/src/store/message/sender_notice.rs::for_still_queued`, from the sweep | `Harness { notice: MessageQueued }` / `Prompt` |
| Prompt-cache keepalive | `crates/rimz/src/cli/agents_cmd/cache_keepalive.rs::run`, text from `crates/rimz/src/harness/cache_keepalive.rs::prompt` | `Harness { notice: CacheKeepalive }` / `Prompt` |
| Auto-continue | `crates/rimz/src/cli/agents_cmd/auto_continue.rs::run_auto_continue`, configured resume text | `System` / `Prompt` |
| Smart-compaction reminder | `crates/rimz/src/cli/hooks.rs::attach_context`, attached as hook context and queued nowhere ([Mid-turn reminder](#mid-turn-reminder)) | None |
| Compaction continue | `crates/rimz/src/message/compact.rs::send_compact`, configured resume text, queued with its command in one commit or behind a command already queued ([Manual compaction](#manual-compaction)) | `System` / `Prompt`, tagged `continue` |
| Supervised verification reprompt | `crates/rimz/src/cli/supervised/verify.rs::deliver_reprompt`, text from `crates/rimz/src/harness/prompt_compose.rs::verify_reprompt` | `System` / `Prompt` |
| Restart continue | `crates/rimz/src/cli/agents_cmd/exec.rs::resume_continue_args`, configured resume text, when the restart continues the session and no stage re-wake stood in, or a team's leader resumes with no stage open ([teams.md § Resume re-wake](./teams.md#the-leader-stands-in-while-no-stage-is-open)), unless `--no-continue` was given. A kind whose resume takes a prompt gets it on the command line as a record already in flight, unless the text opens a slash command or a model hold stands on the card, because that path skips the [ordered check](#the-ordered-check) and the command keys | `System` / `Prompt` |
| Deadline stop rung | `crates/rimz/src/cli/agents_cmd/run_timeout.rs::run_timeout`, text from `crates/rimz/src/harness/deadline.rs::Rung::text`, as an unforced interrupt. An interrupt refused because the child waits on input gives the rung back for the hook or a later host stop. Its `about_run` [withdraws](#the-run-linked-notice-guard) a stop left queued once that run ends or its deadline is rearmed. Other rungs ride hook context (`crates/rimz/src/cli/hooks.rs::attach_context`) and queue nothing | `Harness { notice: Deadline }` / `Prompt` |
| Fleet or account budget continuation | `crates/rimz/src/cli/budget.rs::run`, configured resume text | `System` / `Prompt` |
| Agent budget continuation | `crates/rimz/src/cli/agents_cmd/tune/budget.rs::run_budget`, configured resume text | `System` / `Prompt` |
| Idle compaction | `crates/rimz/src/cli/agents_cmd/idle_compact.rs::run_idle_compact` | `System` / `Command` |
| Stage-flip compaction | `crates/rimz/src/harness/team_stage.rs::compact_flipper` | `System` / `Command` |
| Compaction at the [enforced ceiling](#rimz-enforced-auto-compact-ceiling) | `crates/rimz/src/cli/agents_cmd/ceiling_compact.rs::run` | `System` / `Command` |
| Operator compaction | `crates/rimz/src/cli/agents_cmd/compact.rs::compact_agent` or the MCP `self_compact` tool (`crates/rimz/src/mcp_tools/control.rs::compact`) | Operator's `Human` or `Agent` / `Command`. Workflow step commands use `System` / `Command` |
| Smart compact before delivery | `crates/rimz/src/message/send.rs::compact_message_for_target` | `System` / `Command` |
| Stage notice | `crates/rimz/src/harness/team_stage.rs::stage_open_body`, from a flip, a resume, or the registration backstop ([teams.md § Resume re-wake](./teams.md#resume-re-wake)) | `Harness { notice: Stage }` / `Prompt` |
| Loop delivery, self-wait, or watch delivery | `crates/rimz/src/cli/loop_cmd/run.rs::execute_prepared_delivery`, text from `crates/rimz/src/harness/schedule/runner/prompt.rs::compose_wait` for a wait | `Harness { notice: Wait }` / `Prompt` |
| Outcome of a schedule's fire, told to the agent that booked it | `crates/rimz/src/harness/schedule/run_log/booker.rs::queue_notice` | `Harness { notice: Wait }` / `Prompt` |
| Background shell that finished while an unanswered `join` had claimed it | `crates/rimz/src/mcp_tools/join.rs::deliver_claimed_shell` | `Harness { notice: Wait }` / `Prompt` |
| Signal delivery | Same dispatch, for a `Trigger::Signal` row | `Harness { notice: Signal }` / `Prompt` |
| Launch in a loop task's command | `crates/rimz/src/cli/agents_cmd/mod.rs::dispatch_launch` appends the fire's `RIMZ_LOOP_TRIGGER` to the launch's own prompt | No queue record. The fire stamp (`crates/rimz/src/harness/loop_task.rs::read_fire_env`) gives a supervised launch harness origin |
| Supervised launch or subagent brief | `crates/rimz/src/launcher/resolve.rs::supervised_prompt` | No queue record. Run origin: [transcript.md § Run launch prompts](./transcript.md#run-launch-prompts) |
| Supervised retry | `crates/rimz/src/harness/prompt_compose.rs::retry_prompt` | No queue record. Keeps the run's origin |
| `message --create` on a missing recipient | `crates/rimz/src/cli/message/dispatch.rs::recipient_miss`, caller text passed as a launch prompt | No queue record |
| Fresh session of a restarted or molted agent | `crates/rimz/src/launcher/swap.rs::swap_briefing` | No queue record |

Run-origin matching and the wrapper registry are in [transcript.md § Writing entries](./transcript.md#writing-entries). Besides these, only `message requeue` writes a record, a copy that keeps its original sender. Direct typing and `rimz pane send` are raw keystrokes whose caller is the author. Restart, resume, and rebirth open a turn through RimZ text: the restart continue, a resume's own prompt, a team member's stage notice, or a fresh session's briefing. The notice and a queued continue each carry a not-prompted-since premise, so a prompt the member takes first withdraws it. A continue the provider takes on its resume command line is in flight before the provider starts, and carries no premise. Fork injects no turn-opening text.

## Status lifecycle

```text
Queued ──► Claimed ──► Sent ──► Delivered
   ▲          │          │
   │          │          ├──► Queued     (unconfirmed prompt, below the requeue cap)
   │          │          ├──► TimedOut   (unconfirmed command, or a prompt with no requeue left)
   │          │          └──► Archived   (a resumed child's provider exited first)
   │          ├──► Queued     (retryable pre-send failure, hold, release, expired claim)
   │          ├──► Abandoned  (retryable failure at the claim cap)
   │          ├──► Canceled   (as from Queued)
   │          ├──► Archived   (receiver ended, or channel torn down)
   │          └──► Errored    (repeat compaction, or a send failure with no retry path)
   │
   ├──► Delivered  (late acknowledgement of an earlier unconfirmed write)
   ├──► Canceled   (user, the code that queued it, or a broken premise)
   ├──► Expired    (perishable command's validity window, or a resume follow-up's registration deadline)
   ├──► Archived   (receiver or watched session ended, channel torn down)
   └──► Errored    (a refused attempt that is never retried, or a resume whose pane did not open)
```

`Queued` and `Claimed` are the open states. `Sent` is live but not open: it stays in the live queue, because a write does not prove the agent took the text. A `Sent` prompt also holds its card's boundary until it is acknowledged or its reconcile deadline passes ([the FIFO hold](#the-fifo-hold)).

`Delivered` means the agent acknowledged: for a `Prompt`, a turn start or another event that carries its text; for a `Command`, a compaction's start, or a successful end that names its trigger and is no echo (`crates/rimz/src/hook_drain/lifecycle/delivery.rs::confirm_sent_message_for_lifecycle`).

### Claims and holds

`Claimed` is a short lease taken immediately before a write, so a concurrent deliverer cannot double-send. Every attempt holds one, a fresh send and a compact-first command included. A claim older than `CLAIM_TTL` counts as expired, so the next sweep requeues a record that a crash left mid-send, while its attempts are below the cap, and the normal FIFO path redelivers it.

The rules that keep two writers from settling one record:

1. A fresh boundary send checks its card's lane in the same commit that enqueues and claims it (`crates/rimz/src/store/message.rs::fresh_boundary_blocker`), and a blocker parks it `Queued` instead. Dispatch's earlier queue read is only a fast path.
2. Under the pane lock, after its pacing tick and typing check and before writing any byte, `crates/rimz/src/message/send.rs::LiveTarget::decide_now` checks that every batch member is still claimed and that the receiver still holds the claimed pane. If not, it writes nothing, and the claims that remain are released without recording a failure. A [smart compaction](#smart-compaction) command is claimed only after the prompt batch passed this check and the decisions after it.
3. A retry, error, release, or typing hold names the record the sender was handed. The writer applies it only while the live record is `Claimed` with the same `attempts` and `last_attempt_at` (`crates/rimz/src/store/writer/queue.rs::holds`). Retry, release, and hold clear `last_attempt_at` when they return the record to `Queued`.
4. A sender that was never handed a claim can settle only a `Queued` record and leaves a `Claimed` one alone (`crates/rimz/src/store/writer/queue.rs::Store::record_unheld_delivery_miss`, called by synthetic sends and child resume).
5. Recording `Sent` needs no hold, because the text is already in the pane. It marks only a live record: one that a cancel, clear, or archive already finalized stays terminal.
6. A give-up on a record that is no longer live writes nothing, so the record keeps its single terminal history entry and event.

### Terminal states

The terminal states are final: a terminal record moves from the live queue to history ([Storage and audit](#storage-and-audit)).

| Trigger | Terminal status |
| --- | --- |
| A lifecycle hook correlates with the submitted record, or a `Sent` reminder's receiver ended a turn at or after the write | `Delivered` |
| A queued perishable command reaches its validity deadline | `Expired` |
| A queued resume follow-up reaches `register_by` with its card absent or ended no later than enqueue | `Expired` |
| A queued resume follow-up reaches `register_by` while its resumed provider, of a kind that declares `reports_start_on_resume`, has not started a session: every `Queued` record on that card | `Expired`, with the failed-resume reason |
| A resumed child's provider exits before its follow-up is delivered: every queued, claimed or `Sent` record on the card (`crates/rimz/src/cli/agents_cmd/exec.rs::archive_failed_resume`) | `Archived`, with the failed-resume reason |
| An unconfirmed command reaches its delivery deadline | `TimedOut` |
| An unconfirmed prompt goes stale after its last permitted requeue (a `STALL_INTERRUPT` or `on_argv` prompt has none), or a `Sent` reminder passes its deadline with no turn end | `TimedOut` |
| The address resolved to no agent, after the durable fallback | `Errored`, as an audit event with no stored record |
| A send failure with no retry path: a live pane target with no durable card, a failed compact-first command write, a refused synthetic attempt whose caller asked for no retry (a cache keepalive at the batch head whose cold instant moved earlier after it was queued included), a child's resume whose pane did not open, a fresh steer to an agent waiting on input, or a fresh interrupt whose target opened a prompt after dispatch (a fresh interrupt to an agent already waiting on input refuses before writing a record, and a self wait's wake stays `Queued` instead) | `Errored` |
| A queued compaction command would follow an unprompted compaction ([the repeat guards](#the-repeat-guards)) | `Errored` |
| `message cancel`, `message clear`, a broken [premise](#message-premises), a withdrawal by the code that queued the record, a reminder still unsent when its claim TTL lapses | `Canceled` |
| A retryable failure with `attempts` at its cap | `Abandoned` |
| The receiver session ended, a session watched by an unmet `when` or `after` ended, or the channel was torn down | `Archived` |

## Sending

### Caller identity

`crates/rimz/src/harness/ancestry.rs::CallerIdentity` decides whether an invocation is agent-authored. The RimZ launch identity in the inherited environment wins. Without one, the invoking process's ancestry is matched against live durable agent `RuntimeOwner`s, by PID and by process-start token where the owner recorded one, so an agent RimZ did not launch is still attributed. The nearest match wins, and the current pane decides when several rows share the owner. No match means a human sender, except in a workflow step command, which skips the ancestry walk and sends as `System`, as `--no-from` text always does.

The agent sender's optional `agent_id` uses the same identity as `LaunchedBy.agent_id`: the caller's launch id, or its session id for a row with no launch id. A record without the field decodes and omits it on rewrite.

Daemon-routed sessions, such as a user-run `codex` or a phone-started background session, stay unattributed on the ancestry path. Their tool commands run below the shared app-server, whose `RuntimeOwner` cannot say which agent invoked the command. RimZ-managed Codex launches run embedded through `--no-daemon`, with pane-owned hooks ([Codex registration](../agents/adapter_codex.md#session-registration-and-launch-quirks)).

### Four modes on one timing axis

The modes share the parser, the record shape, the pane write, and the audit events. They differ in when the record may deliver, and an interrupt presses keys first. Their flags and conflicts are in [cli/message.md](../../reference/cli/message.md).

| Mode | Flag | Behaviour |
| --- | --- | --- |
| Boundary | default | Write now if the receiver can take it, otherwise park for the next qualifying turn boundary. |
| Steer | `--steer` | Write into the live turn now, after any in-flight pane write. |
| Interrupt | `--interrupt` | Press the receiver's interrupt keys, wait for the stop, then write as steer does ([the interrupt key](#the-interrupt-key)). |
| Schedule | `--schedule <DUR\|HH:MM>` | Always park, with a `not_before` floor. |

When the address resolves only to a durable card with no live pane, a steer parks as an ordinary boundary prompt, and the retry path delivers it once a pane appears.

All three live modes honour [`[harness] typing_hold`](../../reference/cli/config.md#set-a-value): a write waits until the pane's last counted input is one hold old. On Linux that input is the pane's own terminal input, so the hold stands after its viewer leaves. Off Linux it is the input clock of clients currently viewing the pane, never the room-wide input maximum. Only an interrupt with force and a cache keepalive's [forced fire](#the-ping) bypass this hold; force alone does not.

On Linux, `crates/rimz/src/mux/typing.rs::TypingRecord` (`lanes/typing.json`) judges each advance of the pane tty's access time, because clients arriving and RimZ's own writes move it too. An advance counts only while a client views the pane, and not within one tty-time step (`STEP_MS`) of a client's arrival or of a `PaneWriter` write, a failed write included. The host's ticks and both live delivery checks share one observation function. The host alone resolves pid to tty, and delivery stats the path the host recorded. A failed record read, stat, client read, record lock, or record write logs at debug and sends without holding, and Linux never falls back to client clocks.

On tmux, only clients with `focused` in [`client_flags`](../../externals/mux-adapter/tmux-reference.md) are typing viewers; regaining terminal focus is an arrival even without a pane change. Zellij reports no terminal focus, so a viewed advance also needs a viewing client's input clock to corroborate it. Until `CORROBORATION_GRACE_MS` (the plugin's publication floor plus its wake), or the hold if shorter, has passed, an uncorroborated advance holds delivery without counting as input; after that it is dropped uncounted.

`pane send` stamps the write in the record of the room its session belongs to, not the account-global runtime; a non-RimZ session stamps nothing. A tmux palette popup is excluded the same way ([multiplexers.md](../multiplexers.md)). Kernel tty times advance once per eight-second block: [the messaging guide](../../guide/messaging.md#park-steer-interrupt-or-schedule) states the resulting protection gaps, and the round trips, user-bound popups, and Zellij focus reports that can still count as input. Terminal query replies and mouse reports read by a viewed pane can count too, subject to the same focus or corroboration rule; there are no adapter-specific exceptions.

A hold leaves the records `Queued`, gives the claim's attempt back, and persists its deadline as `typing_hold`. A held steer or interrupt saves its mode and force, including a push into an existing hold, and the sweep retries it as itself at the deadline even when it is not the card's head. Re-holds preserve the stronger mode (interrupt, then steer, then boundary) and force from either request. Hook-triggered delivery of such a head still uses the boundary policy without erasing the saved mode if new input re-holds it. Setting a new schedule clears the hold and restores boundary delivery at that time. A stored future deadline refuses candidacy without a live input read, so off Linux a hold can outlive the viewer leaving by at most one hold.

Retry-disposition synthetic sends wait too. A terminal cache-keepalive ping instead keeps its miss contract: a hold ends it with its reason, rather than sending stale automation after the person's prompt. A fresh pane-only target without a durable card fails with the hold reason because it has no retry lane. Explicit `pane send`, `answer` to a native prompt, and the budget-park interrupt key are exempt.

Internal callers pick a mode too:

- Self-only timer and watched-command waits steer, unless the session is still provisional. When a native prompt is open at the pane-write check, the `HarnessNotice::Wait` record stays `Queued` with gate `Any` and delivers at the turn boundary after the prompt is answered.
- Unforced `message` steers and interrupts, and deadline stops, refuse an agent waiting on input.
- Scheduled loop and signal deliveries, team bindings included, use boundary with the `Done` gate.

### Conditions

Two flags add cross-agent conditions to boundary and schedule sends, and they compose:

- `--after <ADDR>` holds until that agent is at rest with no ready message left in its queue. Each address must resolve to exactly one durable card, and repeats form an all-of set. The recipient itself and fan-out addresses are rejected.
- `--when '@handle <status> <duration>'` holds until one agent stays continuously in a raw lifecycle status for the dwell. Self-reference is allowed, which is what makes keep-warm messages (`@codex --when '@codex idle 58m'`) work.

Delivery gates and `when` conditions read status differently, on purpose. `Done` and `Any` gates read `crates/rimz/src/harness/auto_continue.rs::CardStatus`: the effective status, corrected by the account's pause and [refusal](../agents/model.md#the-sidebar-ladder) evidence. A `crates/rimz/src/harness/auto_continue.rs::CardStatus` reads its pause evidence and its refusal evidence each at first use and keeps both, so callers must build one per snapshot. Before typing after its waits, `crates/rimz/src/message/send.rs::decide_now` must call `crates/rimz/src/harness/auto_continue.rs::CardStatus::held_now` rather than `CardStatus::held` so a model refusal written while waiting still stops the write. `Resume` keeps raw `effective_status(now)` so auto-continue can still nudge a provider whose limit window has reset. The effective projection also settles hookless turns and reads a clean turn parked on background work as `Success`. `when` conditions read the stored `status` field, so a displayed park or sleep neither starts nor stops a dwell. The exception is a permission under [automatic review](../agents/model.md#waiting-and-asks): it matches `Running` during the review and once the provider's record proves it settled, and otherwise `Waiting` from the end of the review window, with the dwell anchored there rather than at hook arrival; an ask released early matches `Waiting` from `waiting_since`.

A condition is met for delivery only once its `met_at` stamp is written (`MessageRecord::conditions_met`). Dispatch stamps a condition already satisfied at send time, and the sweep stamps the rest ([Scheduling and wakeups](#scheduling-and-wakeups)). Upstream work must therefore be queued before the message that waits on it.

### The dispatch walk

Every `DispatchRequest` goes through `crates/rimz/src/message/dispatch.rs::dispatch_inner`.

1. **Load what the decision needs.** Dispatch attaches the agent-context sidecars to a live pane read, whoever sends, because the live read carries rest certificates but not a limit pause.
2. **Choose a snapshot.** A full resolution snapshot costs a multiplexer round trip. When `targets_all_park_without_live` proves that every target parks without a live pane, the cached rollup is enough and dispatch skips the mux. This is a latency optimization, and correctness never depends on it. A one-by-one selection that names no resuming recipient takes the live read, and reports each unmatched, ambiguous, or moved address as missed instead of failing the send.
3. **Resolve targets.** When the live view finds nothing, the durable audit rollup is the fallback (except for `@leader`), with pane-shadowed co-resident sessions filtered out first. Intrinsic `@all` drops an agent caller before anything else runs, and no remaining peer is an error.
4. **Check the receivers and bind conditions.** `drop_unacknowledged_targets` leaves out a receiver whose adapter declares no native turn-start hook, because a write to it would go unacknowledged and be retried. This is a fresh-dispatch guard, not a check on existing records or on one-shot helpers that queue directly. Each `after` and `when` address then resolves once and pins a card, with the watched agent's `launch_id` when it has one, so the condition follows that agent through a restart or molt as a record does; a condition an older binary wrote matches by kind and session or name.
5. **Decide park or live, per target** ([below](#park-or-live)).
6. **Deliver, per target in order.** A parked target requires a durable session and passes the login and hook preflights before it gets a record, because turn-end events are what release parked text. A target refused there, or a sessionless pane's failed live send, is reported as missed and the remaining targets proceed; room-wide store and I/O errors abort the send. A send that is not a selection and ends with no outcome fails with the last refusal instead. A failed wake of a hibernating pane keeps the queued record and fails the send, with two exceptions: on a fan-out or a selection a per-pane failure (`crates/rimz/src/message/dispatch.rs::is_per_target_err`) is only a warning, and on a cohort resume's prompt any wake failure is.

#### Park or live

`dispatch_decision` parks an explicit resuming recipient in every send mode: steer and interrupt become its next boundary prompt. For any other target it takes the first rule that applies.

1. Steer and interrupt park when no pane is bound or the receiver is hibernating, and otherwise go live. Interrupt preflights every target before enqueue: a live pane without a durable bound session, or an awaiting-input row without `--force`, refuses the whole send, fan-out included.
2. A schedule or an unmet condition parks.
3. A receiver that cannot take a prompt parks with the reason `crates/rimz/src/message/deliver.rs::receiver_readiness` gives, and one that is hibernating or still starting after a resume parks too (`crates/rimz/src/message.rs::provider_start_pending`). Both read the exact pane binding, or the durable card when no pane resolved.
4. A blocker in the same card's lane parks, so a fresh send never jumps the queue or an in-flight write ([the FIFO hold](#the-fifo-hold)). Expired claims, a `Queued` compaction continue, and the `Resume` lane do not block.
5. No resolved pane parks.
6. Otherwise the target goes live.

In every mode, a live target still parks when the hosting lookup does not find the receiver in its pane (`crates/rimz/src/message/deliver.rs::hosting_wait`).

#### A resuming recipient

The parent-only resume doorway names one ended child explicitly. Dispatch keeps that row for target resolution, uses the rollup with context, and parks without resolving a live pane. The queue commit then decides join-or-start under the workspace lock, after all dispatch preflights:

1. If the card became live, it writes nothing, and the doorway retries ordinary dispatch.
2. Otherwise it reads the clock and the card's queued registration waits. A wait counts only while the child is absent or ended no later than its enqueue, and while its `register_by` is strictly later than now.
3. A follow-up that joins such a wait copies the earliest deadline and opens no pane.
4. With no such wait, it starts a resume with `register_by` one registration limit after its enqueue (`RESUME_REGISTER_LIMIT`), and the doorway opens a pane under the zone lock.

A later end, the cancellation of every waiting follow-up, or the deadline itself permits a new resume, even before a sweep. The commit returns its join-or-start outcome, so the doorway makes no separate in-flight read. What the doorway does next, and the child side, are in [subagents.md § Follow-ups and resume](./subagents.md#follow-ups-and-resume).

#### Receipts

Each receipt and its text is in [cli/message.md](../../reference/cli/message.md). When several causes hold a parked record, the receipt names one, in this precedence: the schedule, the first unmet `after`, the first unmet `when`, the receiver's readiness, then the blocking record or the missing pane. A resume follow-up's receipt promises delivery on the provider's session start only for a kind that declares `reports_start_on_resume`; it does not depend on the three-second bind check.

Fan-out prefixes each delivery with the addressed handle (`@all,`) so receivers read it as a group message, even when caller exclusion or a left-out receiver leaves one peer. Each target's `crates/rimz/src/message/dispatch.rs::ResolvedTarget::label` stays a bare, resolvable address because receipts, `crates/rimz/src/store/message.rs::MessageRecord::address`, and condition records store it; any reader-facing agent name travels beside it.

An address that matches nothing, after the durable fallback, and that recovery cannot turn into a resume or a retried send writes a `message.errored` bounce with no stored record (`crates/rimz/src/launcher/message_recovery.rs::recover_recipient_miss`), so `message list --all` shows the failed hand-off.

## Delivery

### The ordered check

[`DeliveryCheck::verdict`](../../../crates/rimz/src/message/deliver.rs) evaluates a queued record against a fresh snapshot and reports the first blocker. The order is the contract: `rimz message show` renders it, the sweep backs off on it, and the delivery helper re-runs it before claiming. A `Ready` verdict is final only after the hosting lookup below, which `message show` also asks.

| # | Check | Verdict when it fails | What releases it |
| --- | --- | --- | --- |
| 1 | A queued command that can expire (`crates/rimz/src/store/message.rs::MessageRecord::perishable`) is still within its validity window | `Expired` | Nothing. The next reconcile records the terminal outcome |
| 2 | No stored typing hold remains in the future | `TypingHeld` | The deadline, followed by a live input check; only a forced interrupt and a forced keepalive bypass it |
| 3 | A queued follow-up with `register_by` has a receiver row that ended after enqueue, or a live one whose provider has reported a session since its resume stamp or whose kind does not declare `reports_start_on_resume` | `WaitingForRegistration` | The row going live (for a kind that declares `reports_start_on_resume`, its provider's session start), a later end (check 9), or registration expiry |
| 4 | `not_before` has passed | `Scheduled` | The clock, through the host sweep |
| 5 | Every `after` condition is met | `WaitingOnAfter` | The referenced agent reaching its gate with no due record unsettled on its card |
| 6 | Every `when` condition is met | `WaitingOnWhen` | The watched agent completing its dwell in the stored status ([Conditions](#conditions) says when an ask under automatic review counts) |
| 7 | The record is first by rank and id among holders of its card's lane | `BehindFifo` | The blocking record settling, or a blocking `Sent` prompt's acknowledgement or hold deadline |
| 8 | The receiver card exists in the snapshot | `ReceiverGone` | The agent reappearing, or the sweep or GC archiving the record |
| 9 | The receiver has not ended | `ReceiverEnded` | The sweep archives the card's open records enqueued no later than the end, and those with an unmet condition watching it |
| 10 | The provider does not refuse a resting receiver's current model on its account, and no fresh limit marker on that model awaits a usage read (`crates/rimz/src/agents/park.rs::ParkDemotion::held`). A receiver paused on a RimZ budget park is never held here, and a marker that names its refill, or one on a login with no usage window covering the model, awaits no read. A hold covers every kind and gate, steer, interrupt, and `--force` included | `ModelHeld` | The model changing, a turn on that model and account succeeding (the receiver's own, when its last request was refused), or a usage read that does not confirm the refusal (or its window passing without one) |
| 11 | Not inside the compaction window | `Compacting` | `CompactionEnded`, or the window expiring |
| 12 | The gate is open for the effective status | `GateClosed` | The agent reaching `Idle`, `Success`, or `Sleeping` for the `Done` gate, plus `Failed` under `--on any` |
| 13 | The resumed provider has started, and the agent is not hibernating or waking from a hibernation hold | `ProviderStarting` | Its next lifecycle observation (normally `Registered`), or one delivery window. A hibernating or resuming pane holds every urgency, `--force` included, before the claim, and is woken. After a wake its provider refused, the verdict is `WakeRefused` until the next try ([after a refused wake](./hibernate.md#after-a-refused-wake)). A resume follow-up or a compaction command to a kind that declares `reports_start_on_resume` gets no window: it waits for the observation, a follow-up at most until its deadline (check 3). A lazily registering kind reports no start before its first prompt, so only the window releases it |
| 14 | A `Resume` gate's park is recoverable, on a model its provider does not refuse on the account | `ResumeUnrecovered` | A RimZ budget park's reset passing. For a provider limit, the refill its marker states passing with no reading showing the model blocked, or, where it states none, the model's windows reading open, or past their reset, on a usage read since the marker |
| 15 | No open blocking prompt reserves the input, including a permission still under automatic review and a pane held after a provider error ended the turn | `AskWaiting`, or `PaneHeld` for the held pane | The ask clearing, the held agent's next activity, or `--force` |
| 16 | A live pane can receive a paste | `NoPane` | A bindable pane appearing for the card |

Checks 5 and 6 pass for a condition satisfied in the snapshot even before its stamp is written, so `message show` can read a record as past its conditions while it still waits. FIFO selection and the claim use the durable stamps (`crates/rimz/src/store/message.rs::MessageRecord::is_deliverable`), which dispatch and the sweep write.

Check 16 binds the card's current pane (`crates/rimz/src/address.rs::bind_agent`) and never reads the record's `pane_id`, so a queued record follows its agent to whichever pane it holds at each attempt, and a molt or restart that moves it to another pane strands nothing. A pane is bindable when it reaches `agent_panes`, which the snapshot builds from the panes card admission keeps ([sidebar.md § Presence model](../sidebar/sidebar.md#presence-model)). A pane the fold drops is a receiver no message can reach, however healthy the agent's record looks. Without an end stamp, `NoPane` can outlive every other gate. A durable end lets the sweep archive the records.

The ordered check places the receiver from the snapshot only. For a bound pane that carries a session id, delivery asks the hosting lookup (`crates/rimz/src/launcher/agent_pane.rs::locate`) where the receiver is before it claims (`crates/rimz/src/message/deliver.rs::hosting_wait`), a fresh send asks before its enqueue-and-claim, and `rimz message show` asks once for a record whose ordered check reads `Ready`, so its verdict is the wait delivery would reach. A receiver the lookup hosts nowhere, an owner process known dead included, waits as `NoPane`. One it answers in another pane, or a lookup that cannot be read, waits as `NotHosted`, and a fresh send, `--interrupt` included, reports it as queued with that cause and no `send now` hint. Neither wait claims, counts an attempt, or wakes the pane.

A change that adds a pre-claim refusal or a verdict decides what each consumer does with it: `crates/rimz/src/message/deliver.rs::deliver_queued` (folds every refusal to `false`), `crates/rimz/src/message/deliver.rs::sweep`, `crates/rimz/src/message/dispatch.rs::wake_parked_pane` (keeps the queued receipt), `crates/rimz/src/message/dispatch.rs::ParkReason::from_verdict` (turns a hosting refusal into the receipt's reason), `message steer <id>` and `message interrupt <id>` (`crates/rimz/src/cli/message/edit.rs::push_queued_message`), the hidden `message deliver` helper (`crates/rimz/src/cli/message/edit.rs::deliver_message`, drops the report), `crates/rimz/src/message/synthetic.rs::attempt_now_report` (under every synthetic send, stall interrupts, and standalone compaction), `message show` (`crates/rimz/src/cli/message/show.rs::open_delivery`, through `crates/rimz/src/message/deliver.rs::explain_before_claim`), and the fresh-send receipts (`crates/rimz/src/cli/send.rs::render_dispatch_outcome`, `crates/rimz/src/mcp_tools/message.rs::answer`).

#### The FIFO hold

Check 7 counts as holders, in the same card and lane, a deliverable `Queued` or `Claimed` record, whatever the claim's age, and a `Sent` prompt still inside its reconcile deadline. Every order reader shares one precedence key (`crates/rimz/src/store/message.rs::queue_order_key`): rank (forced keepalive, compaction command, ordinary record, compaction continue), then `message_id`. In addition, an in-flight (`Claimed` or `Sent`) holder with a smaller id holds a candidate of any rank, so a command waits behind an older prompt whose turn is about to open. A younger prompt in flight holds a continue by rank. Rank ignores each record's gate, so a compaction command waiting on a closed gate holds older `--on any` prompts (on a `Failed` agent) and older `--force` prompts (on an agent waiting on input); `rimz message steer <id>` bypasses FIFO and the gate to type the held prompt.

A `Sent` prompt holds the slot while its turn-start acknowledgement is pending, even if the card still reads `Idle`: the store already knows a prompt was submitted before the hook commits. An overdue hold releases without a sweep or a record transition, and a compaction, ingress, or provider-start deferral extends the hold ([Reconciliation](#reconciliation)). Wake-in-flight readers also hold a card's `Sent` harness wake throughout its receiver's open compaction bracket, regardless of that deadline. Late acknowledgements stay valid while the record is `Sent`, or `Queued` after a requeue.

A `Sent` command does not hold the card. The composer queues a paste made during compaction, and holding for the command's acknowledgement window would freeze prompts whenever its hook never arrives.

Scheduled and condition-blocked records are left out of the FIFO scan, so they never block a later record that could deliver now. Resume nudges have their own lane, so they never block a record of another gate, and a wakeup never queues behind user text that cannot deliver until after it. Steer and interrupt bypass FIFO, the prompt hold included.

#### Ended receivers

An `Ended` receiver refuses delivery until a later lifecycle fold revives its card. Pane attach does not revive it. The exec wrapper's `rimz.agent-resumed` stamp, appended on every resume, does. A record queued to an ended card before its resume, such as a cohort resume's prompt, needs that stamp. The append does not run the hook reactor, so the wrapper triggers delivery itself ([What triggers a delivery](#what-triggers-a-delivery)).

A queued follow-up with `register_by` waits for registration while its card is absent, or every matching row ended no later than the enqueue or belongs to a resumed provider that has not reported a session (`crates/rimz/src/agents/state.rs::AgentState::resumed_provider_unreported`). The last applies only to a kind that declares `reports_start_on_resume`: any other kind may report nothing until a prompt, so its follow-up takes the timed provider-start hold. A tie keeps waiting, so the record is not archived against the child's previous end. A child that registers and then ends after enqueue reaches `ReceiverEnded` instead. `crates/rimz/src/store/writer/queue.rs::Store::reconcile_stale_messages` alone writes `Expired`, under the same card-aware predicate; its card-aware rule for a resume follow-up never enters pure record expiry (`crates/rimz/src/store/message.rs::MessageRecord::is_deliverable`). When a resumed row is what keeps the follow-up waiting, every record queued on that card expires with it in the same commit, since it would otherwise be typed into the same provider once the follow-up stopped holding the lane. The reason prints `<profile>` as a placeholder, since a name the row stored can refuse at that doorway (a team role's bound profile, an exact allowlist, or a renamed profile). The follow-up turning terminal without opening a turn also ends the supervisor's hold on the pane (`crates/rimz/src/cli/agents_cmd/exec/supervisor.rs::RunMonitor::follow_up_holds`), so the stuck pane closes without waiting out the idle grace. A resumed provider that exits first archives the card's open and `Sent` records (`Store::archive_failed_resume`) before the wrapper stamps the session ended, so no sweep archives the still-open follow-up with the ended-receiver reason, and the ended-receiver archive skips `Sent` records. It acts only while the follow-up itself is unsettled in that commit, so one an acknowledgement settled first is left alone. A live row that is not waiting on a resumed provider's session wins even past the deadline if reconciliation has not yet expired the record, and a registered child waiting on its own prompt does not expire.

Ended launched children stay in runtime snapshots while their parent is visible and has no parent of its own (`crates/rimz/src/store/runtime.rs::RuntimeProjection::runtime_from_refs`), so an ended grandchild drops out under a visible parent. For a receiver that projection omits, the sweep and `message show` consult the audit row instead of reading its absence as an unknown receiver.

#### Compaction and gates

The compaction window at check 11 closes every gate, `Resume` included (`crates/rimz/src/agents/state.rs::COMPACTING_WINDOW_SECS`). It expires so that a lost compaction-end signal costs a delay instead of a wedged queue. Stale-`Sent` reconciliation and wake-in-flight reads ignore that expiry (`crates/rimz/src/store/message.rs::MessageRecord::held_by_compaction`) ([reconciliation](#reconciliation), [model.md § The compaction bracket](../agents/model.md#the-compaction-bracket)).

`DeliveryGate::Resume` has no flag. Auto-continue stamps it on its provider-park nudge, and check 14 re-verifies at delivery time that the park is still resumable. `Done` and `Any` records stay parked during a recoverable provider pause or a budget park. A displayed provider pause the card counts as spent reads `Failed`, opening only `Any`; `Done` still waits. An `Any` prompt can therefore resume an agent whose window just reset ahead of auto-continue's nudge, as direct pane input can. In the same gap, `evaluate_after_condition` can stamp an `--after` condition under `Any` on that agent, so the dependent message delivers while the upstream agent is about to resume. Both gates open for `Sleeping`, so a resting agent with an armed one-shot wait can receive a message without consuming that wait. Hibernation does not change the gate's status input, but a sleeping agent has no turn to wait for, so `crates/rimz/src/message/deliver.rs::receiver_readiness` opens every gate except `Resume` for it, whatever its status, unless the compaction window is running, and does not hold a message for its ask. An agent refused in the middle of its turn thus still gets its waiting message's wake.

### What triggers a delivery

The paths below, and the helpers that queue a record and then try it, share one attempt (`crates/rimz/src/message/deliver.rs::attempt_delivery`), which re-checks durable state before it claims.

**Lifecycle hooks.** On a [`DELIVERY_CHECKPOINT`](../../../crates/rimz/src/agents/lifecycle/event.rs) signal the lifecycle reactor finds the FIFO head for the event's card and spawns a detached `rimz message deliver`. Registration is one of them because it releases messages parked while a resumed provider starts.

The same reactor nudges the sweep when the event's agent is referenced by an unmet condition: `after` conditions on `DELIVERY_CHECKPOINT`, and `when` conditions on the wider [`CONDITION_CHECKPOINT`](../../../crates/rimz/src/agents/lifecycle/event.rs), because a dwell can start or break on the signals it adds.

**Resumed wrappers.** The exec wrapper settles the stage re-wake and the continue the card is owed (`crates/rimz/src/cli/agents_cmd/exec.rs::resume_continue_args`) before it spawns the provider, so a continue on the provider's command line is in flight before the provider can submit it. After the spawn, a wrapper with an attach target spawns the deliverer for that card's FIFO head through `crates/rimz/src/message.rs::spawn_queued_head`, the selector the lifecycle reactor shares. A hibernate wake of a kind that declares `reports_start_on_resume` skips this, since its own `Registered` hook delivers. A Stage notice the re-wake parked behind mail already queued for the card (a parent follow-up, say) rides the same batch, after that mail. Within one delivery window of the resume stamp the trigger meets the provider-start hold (check 13), so a record to a lazily registering provider is typed by the host sweep once that window ends. A failure on this path logs and does not fail the resume, because the host sweep is the backstop.

**The host sweep.** The room's sidebar host spawns `rimz --mux <mux> message sweep --workspace-id <id>` when the wake stamp comes due ([Scheduling and wakeups](#scheduling-and-wakeups)). Its argv names the room and mux because the host inherits no pane environment.

**Auto-continue.** When a persisted park reaches its reset or backoff condition, the producer spawns `rimz agents auto-continue`, which queues a continue (or reuses the existing one) and calls the same helper ([providers.md § Auto-continue](../agents/providers.md#auto-continue)).

### The delivery helper

`rimz message deliver --message-id <id>` is a hidden helper, never run by hand. It sleeps first so the agent's state stabilizes after the hook, then runs the ordered check against a fresh snapshot: the hook's choice is a hint, and this check decides. The claim repeats the FIFO compare under the workspace lock and takes the head's [batch](#batching) with it.

A failure before the `Sent` record, a partial paste included, returns the record to `Queued` or ends it as the [terminal table](#terminal-states) says. A typing hold is not a failed attempt: it undoes the claim's attempt.

`rimz message steer <id>` runs the same attempt with a steer policy. It still needs the named record, a receiver card, and a live pane, but ignores `not_before`, unmet conditions, FIFO position, the gate, the compaction window (for a prompt), and the resume-recovery check. The claim (`crates/rimz/src/store/writer/queue.rs::Store::claim_steer_batch`) still refuses a record another sender holds. It is the manual escape hatch for a dependency cycle or a vanished upstream agent. A waiting ask still defers it unless the record or the command carries `--force`. A typing hold defers even a forced steer; a forced interrupt bypasses it.

`rimz message interrupt <id>` shares steer's gate override and retry handling and presses the interrupt keys before the write ([the interrupt key](#the-interrupt-key)). A typing-held interrupt stores its replay mode for the sweep; one parked for another reason delivers at its next checkpoint as an ordinary boundary send, without the key.

### Message premises

A record holds only while its premises do (`crates/rimz/src/store/message.rs::Premise`). Older fields store the older premises: `about_run`, `idle_since`, a compaction command (its `Command` body, judged against `enqueued_at`), a compaction continue (the row's owed mark and the `follows_command` it was queued behind), and a fleet digest's or team result's joins (`HarnessNotice::awaits_join`).

| Sender | Premises |
| --- | --- |
| Auto-continue | not prompted since the sidebar producer's decision (`AutoContinueRequest::last_prompt_at`); the provider-limit park episode when it waits on the resume gate |
| Fleet, account, and agent budget continues | not prompted since |
| Cache keepalive | lifespan to the cold-cache instant; not prompted since |
| Stalled-team nudge | not prompted since; stage visit |
| Stage-flip compaction | over the hand-off limit with a warm cache |
| RimZ-enforced ceiling compaction | open turn still at or over the auto-compact ceiling (`over_ceiling`), retired once RimZ presses its own key |
| Stall interrupt | open turn still quiet since `quiet_since` and stall mark names this record (`still_stalled`), retired once RimZ presses its own key; a short lifespan (`crates/rimz/src/message/stall_interrupt.rs::STALL_INTERRUPT_LIFESPAN`) as an upper bound if the helper exits before withdrawing or a note waits past its key |
| Restart continue, recovery notice | not prompted since (on a resume, since the pre-spawn copy), except a continue on the provider's command line, which carries none; the notice also its stage visit |
| Stage hand-off notice | stage visit |
| Verify re-prompt, deadline stop, stall, restart, and owed-answer notices | the run (`about_run`) |
| Result reminder | the run (`about_run`) still waiting on it (`RunRecord::pending_result_reminder`) |
| Fleet digest, team result | not fully joined |
| "Still queued" warning | the original still queued or claimed |
| `--ttl`, `--unless-prompted` | lifespan; not prompted since the send |

`MessageRecord::broken_row_premise` judges the row-only kinds and `crates/rimz/src/message/premise.rs::broken` adds the hand-off limit (whose cold-cache test needs the machine config) and the harness subjects (run, joins, board, park record, another queue record): a new premise rule goes in one of the two, never at a call site. A withdrawal ends the record `Canceled` with the reason and sends no sender notice. These places withdraw:

- The head check before candidacy (`crates/rimz/src/message/premise.rs::withdraw_before_candidacy`), since the write path wakes a hibernated agent before the write check.
- The write check under the pane lock, which judges the survivors again after each withdrawal commit.
- The turn-start and compaction acknowledgements, for queued records only, after they select what they confirm.
- The reconciler, at a lifespan's deadline or, for a continue owed past the stop, when its compaction command times out.
- The subject's owner where it closes: `crates/rimz/src/harness/run.rs::write_record` for a run turning terminal, `crates/rimz/src/store/writer/queue.rs::QueueTxn::finish` for a "still queued" warning whose original is neither queued nor claimed, `crates/rimz/src/harness/team_stage.rs::flip` for a stage visit, and the join paths for digests and team results.
- The synthetic senders, for a compaction continue, an automatic hard compaction, or a stall interrupt whose own attempt left it without a purpose (`crates/rimz/src/message/compact.rs::send_compact`, `crates/rimz/src/message/stall_interrupt.rs::send_stall_interrupt`).

A park that closes is left to the head and write checks: `crates/rimz/src/harness/auto_continue.rs::remove_park` runs in the sidebar import graph, which writes no store. The reset path (`crates/rimz/src/store/writer/reset.rs::cancel_active_runs_for_reset_locked`) bypasses `write_record`, so a run it cancels leaves its linked records to the head and write checks. An unreadable stage board holds its premise, and so does a provider-limit park record that does not parse. An unknown premise kind decodes and holds.

The hand-off premise is judged only at the head and write checks, and only on a row at rest: while the receiver holds an open turn (`AgentState::holds_open_turn`) it holds, since the sweep runs the head check every delivery window through the turn and the turn's end is the reading that counts. A row parked on background work, on a provider limit, or on a budget reads as at rest and is judged; a row awaiting input or compacting mid-turn holds. At rest, `crates/rimz/src/store/message.rs::MessageRecord::lapsed_hand_off` breaks it on the context reading or a cold cache. An unknown cache lifetime or last request holds, and so does a card with no live row. Both checks read the row with its live context sidecar, activity heartbeat, resolved account sign-in, and displayed budget park (`crates/rimz/src/message.rs::live_holder_row`, `crates/rimz/src/message.rs::attach_delivery_judgments`), since occupancy, rest status, the tool clock, and provider billing classification live there.

Auto-continue counts a `Canceled` continue neither toward its retry cap (`crates/rimz/src/harness/auto_continue.rs::evidenced_attempts`) nor as a recent attempt.

### The subagent-digest join guard

A fleet digest (`SUBAGENT_REPORT` or `AGENT_REPORT`) or a team result (`TEAM_REPORT`) points a launcher at the response files of runs that have settled. A launcher that already joined those runs inline has read the results, so the digest would cost it a turn and show it nothing. Two layers cancel it.

The producer cancels first, as eager cleanup: a path that joins an answer cancels each digest whose every listed answer is joined (`crates/rimz/src/harness/run/report.rs::join_and_settle_digest`), and the composer rechecks after queueing ([subagents.md § Composing the digest](./subagents.md#composing-the-digest)). Any of these cancels can fail after the stamp and before the queue changes, so delivery cannot rely on them.

Delivery is the guarantee. The head check and the write check ([message premises](#message-premises)) both run `crates/rimz/src/harness/run/report.rs::digest_fully_joined` over the current and earlier answers whose `report_message_id` is this digest. Reopening a child keeps that link on its unjoined earlier answer.

> **A digest with at least one linked answer, every listed answer joined, never reaches the pane.**

The write is skipped even when producer cleanup already removed the record and the withdrawal finds nothing to cancel. A digest with some rows unjoined, or with no linked rows, delivers its full text, so a genuinely unread result still reaches the parent.

A guard that cannot answer never sends. When the run scan fails before the claim, which checks the head alone, the attempt stops. When it fails after the claim, the digest and every member claimed with it return to `Queued` without an attempt penalty (`crates/rimz/src/message/send.rs::LiveTarget::withdraw_broken`). The queued digest keeps its FIFO position, like any head that cannot deliver, and so do the messages [batched](#batching) with it: an unreadable run file behind a digest holds back the conversation messages claimed beside it.

One race remains. A join after the post-claim scan can still race the send, because the store's workspace lock does not span pane I/O (the per-pane write lock does, and it serializes writers, not store transitions). The join-side cancel accepts a `Queued` or `Claimed` record and leaves a `Sent` one for confirmation, since a cancel cannot retract a paste. A cancel that lands while the paste is being written stands: the sender's `Sent` mark finds no live record, warns with the message id, and the record stays `Canceled`.

### The run-linked notice guard

`MessageRecord.about_run` links a notice to the run it is about; the [premises table](#message-premises) lists its senders. `crates/rimz/src/message/premise.rs::broken` checks any record carrying the link, whatever its sender or notice kind.

The head's linked run is read even while the parent's turn-boundary gate is closed. A terminal or missing run withdraws its record. A deadline stop whose run is open but holds no claimed stop rung (`crates/rimz/src/harness/deadline.rs::stop_claimed`) is withdrawn too: a later turn rearmed the deadline, which clears the claim, so the stop belongs to a turn that is over. A System record about an open result-file run that no longer waits on it (`RunRecord::pending_result_reminder`) is withdrawn as spent. A limit hold moves both stamps together and keeps the claim.

A run that exists but cannot be read leaves the record deliverable, with a warning. Unlike a digest, an advisory notice must not hold the parent's FIFO lane on an unreadable run file.

Linked notices remain batchable: the write check withdraws each member whose premise broke, and the survivors form the paste.

The link names a run, not a park episode. A child that resumes while its run stays open can still produce a notice, and an ended run reopened by a follow-up before the check reads open again. Neither case withdraws the old notice, except a deadline stop, once the deadline is rearmed, and a result reminder, which either case spends. A transition after the final check can still race external pane I/O, as with the digest guard above; a `Sent` notice is never retracted.

### The idle-compaction turn guard

An idle compaction carries the turn edge of the row it was decided on in `MessageRecord.idle_since`: the later of `turn_started_at` and `turn_ended_at`. A later edge on the same card lapses the decision (`crates/rimz/src/store/message.rs::MessageRecord::idle_compaction_lapsed`). A newly opened turn counts from its start, including harness or agent prompts. A prompt resuming a row parked on background work counts at that turn's Stop. A context reset at rest also advances the edge; a reset before the decision is already included in the stamp. A keepalive ping moves neither stamp.

The guard is a row-only [premise](#message-premises), judged on the head even with a closed gate and again at the write check. A turn after the final check can still race pane I/O, and an undrained turn-opening hook is not yet visible to this guard.

Operator requeue deliberately clears `idle_since` (`crates/rimz/src/store/message.rs::MessageRecord::requeue_from`), making the new record the operator's choice rather than the helper's stale decision.

Two gaps remain. During a resumed parked turn, the boundary gate is closed but the edge has not advanced yet, so `refuse_repeat` still finds the idle record pending: a flip compaction is skipped as `Pending` and a manual one joins the idle record; the idle record then cancels at Stop, withdrawing a joined continue, and no command compacts.

A reset at rest after the decision also cancels the idle record. When the reset was a completed compaction, the context the idle command meant to compact is already compacted. A re-registration moves `turn_started_at` alone, and the producer keys its next attempt on `crates/rimz/src/agents/state.rs::AgentState::request_key`, not on this edge: it can fire again after its respawn throttle only if the re-registration moved that key and the cache window is still open. Otherwise no new idle attempt fires until the next request.

### Batching

When a queued head delivers, the claim extends through the contiguous ready prefix of the head's lane, so messages that piled up during one turn arrive as one interaction (`crates/rimz/src/store/message.rs::delivery_batch_indices`). A command, a prompt that starts with `/`, a forced keepalive, a compaction continue, a stall interrupt, and a `Resume` nudge never join a batch, and a change of `force` ends it. A queued compaction continue is stepped over, so prompts queued on both sides of its id share one batch.

One command-plus-prompt pair also shares a claim: on a kind whose compact recipe declares `CompactContinuation::InlineNextPrompt` (Antigravity), a compaction `Command` claims its queued continue tail with it. At a boundary it does so only when the tail is the next deliverable record on the card's lane: any other waiting record ranks between the two, so the command is typed bare, that record after it, and the continue is withdrawn when that record's turn starts. An explicit steer claims the pair even past an intervening record (`crates/rimz/src/store/message.rs::steer_batch_indices`). The pair carries no `batch_id`, so each record acknowledges on its own signal.

Otherwise sender, sender channel, and type do not split a batch: a person's message, a peer's message from another channel, a harness notice, and a fleet digest (`SUBAGENT_REPORT`, `AGENT_REPORT`) land in one paste. Selection is in queue order, and so are the batch id and every gate the head decides. The paste order is `crates/rimz/src/store/message.rs::paste_order`: the person's own messages (`MessageSender::Human`) first, in queue order, then every other member in queue order, so the person's bare text never runs on under another sender's header body.

Whole-turn readers see a mixed paste as one turn. `rimz agents history` labels it by its first section, so later senders and types stay out of its row. A headerless first section takes its label from the agent's transcript entry that opened the turn (`crates/rimz/src/agents/turns.rs::turn_openers`), never from the absence of a header.

The batch lands as one paste and one submit. The claim and the `Sent` record each change the whole batch in one queue transaction. A stop decided from the head alone settles terminally only the records it is about and returns the others to `Queued` with no attempt counted, which can take a second commit. A change to what may share a batch checks every terminal `record_message_delivery_failures` call in `crates/rimz/src/message/deliver.rs::execute_attempt` against the new members.

### Confirmation and retry

A `TurnStarted` hook aligns the submitted prompt against the candidate `Prompt` batches for its card through [`align_submitted_prompt`](../../../crates/rimz/src/store/message.rs), in the same `paste_order` the paste used. Record text supplies the boundaries between adjacent messages. Attributed and harness records match through their structured headers, and the person's and system records match verbatim. Inside a batch the text and the blank-line joins must match exactly. Only the outer whitespace follows the hook payload's normalization.

| Record state and event | Result |
| --- | --- |
| `Sent` + submission containing the batch exactly | `Delivered` |
| `Sent` batch led by a header or by the person's message + submission with surrounding text | `Delivered` with a mixed-submit reason and the stray byte counts |
| `Sent` batch led by a system record + submission with surrounding text | No transition. Such a batch must match all the text that batches confirmed ahead of it leave |
| `Sent` + submission without the batch | No transition |
| `Queued` after an unconfirmed write + correlated submission | `Delivered`, with no time limit |
| `Claimed` + any submission | Ignored. The in-flight write owns the pane |

Stray composer text around a headered batch, or around the person's own message, is never a reason to write the pane again. `crates/rimz/src/store/message.rs::align_paste_ordered` accepts the person's message at any occurrence of its text that the rest of the batch follows and no recognized header line precedes, since text the person typed around it is theirs too. Paste order puts the person's messages before the first header, so an occurrence after one is inside another sender's block and is not their paste. A batch led by a system record needs an exact match because its text alone cannot tell a delivery from the user's own words.

When a turn-start adapter reports no usable prompt text, confirmation selects the oldest `Sent` prompt batch with at least one record still inside its hold deadline. If every candidate batch has expired, it falls back to the oldest, which preserves late acknowledgements. Selection confirms the whole batch, expired members included. A `Compacting` hook, or a triggered successful `CompactionEnded` that is not an echo (`crates/rimz/src/hook_drain/lifecycle/delivery.rs::confirm_sent_message_for_lifecycle`), selects the oldest `Sent` batch of `Command` records regardless of age. Neither uncorrelated selection takes a record whose `sent_epoch` is below the epoch the hook's event carries: that text went into a session a [swap](../agents/instances.md#agents-sessions-and-epochs) replaced, so the holder's first turn did not receive it. Such a prompt stays `Sent` for reconciliation, and once re-queued its card follows the agent to the holder; such a command times out unresent. A record without `sent_epoch` is selected as before, and the prompt-correlated selection does not read the field.

A turn-start report can carry several prompts the agent took in together, each possibly a separate send: both a prompt-carrying `TurnStarted` edge (such as prompts queued behind a bare `/compact` on Antigravity, [adapter_antigravity.md](../agents/adapter_antigravity.md#compaction)) and a mid-turn `TurnStarted` [state snapshot](../agents/model.md#state-snapshots) (which Antigravity sends for steers taken in during a running turn, [adapter_antigravity.md](../agents/adapter_antigravity.md#steering)) confirm in one queue commit (`crates/rimz/src/store/writer/queue.rs::Store::confirm_delivered_for_card_with`). It selects the batches it confirms before premise withdrawal runs, so a prompt that delivers several records withdraws none of them, and headerless text no record accounts for is recorded as direct input. A snapshot opens no turn and leaves the row's `turn_started_at` where it was, and one without a prompt confirms nothing. A prompt carried by a successful `CompactionEnded` that is not an echo gets the same confirmation before the compaction acknowledgement withdraws queued records whose premise broke (`crates/rimz/src/hook_drain/lifecycle/mod.rs::record_prompt_taken_in`).

Confirmation selects the batch that matches earliest in the remaining prompt text, preferring the longest match at the same start position, then advances past that match. Queue order breaks ties.

Correlation never selects a `Claimed` record. That leaves one duplicate window between the claim and the write's acknowledgement: settling inside it could not retract the in-flight paste, so the active deliverer keeps ownership.

#### What reads the confirmation

Origin classification is a separate, read-only decision in `crates/rimz/src/store/message.rs::classify_submitted_prompt_with_pool`. Before confirmation removes records from the live queue, the hook reads `Store::list_messages` for this card's `Sent` or `awaiting_late_ack()` records, of either body. After confirmation, the classifier combines that view with the confirmed records. An unmatched headerless section can recover its sender and causal ids from a headerless in-flight record with the same trimmed text. That does not acknowledge the record: a system command stays `Sent` at turn start and waits for its compaction signal. The [transcript writer and spend consumer](./transcript.md#writing-entries) share the classified sections, and neither widens the acknowledgement contract.

`Store::confirm_delivered_for_card_with` hands the exact selected records to a callback inside the workspace lock, before the queue write. A callback must not reacquire the workspace lock or let an enrichment failure fail the acknowledgment. The shipped callback is `crates/rimz/src/harness/run/peer.rs::record_run_delivery`, which enrolls a launcher's message into a peer's open turn or [stamps a subagent's follow-up](./subagents.md#a-follow-up-reopens-the-run). Its rules are in [subagents.md](./subagents.md).

#### Reconciliation

Reconciliation (`Store::reconcile_stale_messages`) runs in `message sweep` and `gc`, and handles expired claims alongside stale writes. An older binary's steer-only reminder settles on its own path and is never requeued or resent; the rules below apply only to other records.

A `Sent` record's deadline for reconciliation, wakeups, FIFO, and acknowledgement selection is `retry_after` when set, otherwise its last write (`last_sent_at`, falling back to `updated_at`) plus its body's delivery window. A pass before that deadline leaves the record untouched, even if the condition that armed a hold has already cleared. Rule 1 below applies to a `Claimed` record. A `Sent` record past its deadline takes the first of rules 2 to 7 that matches.

| # | Case | Effect |
| --- | --- | --- |
| 1 | Expired claim: `Claimed` with no completed write within `CLAIM_TTL` | Clear the claim stamp, `pane_id`, and `batch_id`, keep `attempts`, and requeue with `message.queued` and `claim expired; sender gone`. With `attempts` at `MAX_DELIVERY_ATTEMPTS`, `Abandoned` instead, which ends a crash loop |
| 2 | Compaction bracket open on the receiver | Hold the `Sent` prompt or command and push `retry_after` one body window ahead |
| 3 | Pending ingress: an unapplied hook frame of the receiver's provider kind, captured in `[last write, last write + body window)` | Hold, push `retry_after` one body window ahead, and set `last_error` to say hook drain lags the acknowledgement window |
| 4 | Provider still starting: a prompt other than a stall interrupt (`MessageRecord::resends_unconfirmed`), to a card with `resumed_at`, written at or after that stamp, within ten prompt windows of the resume | Hold and set `retry_after = now + window`, with no change to `last_error` |
| 5 | Unconfirmed command, stall interrupt, or prompt the provider took on its command line (`on_argv` or `!MessageRecord::resends_unconfirmed`) | `TimedOut`, never resent |
| 6 | Unconfirmed prompt below the requeue cap | Clear `pane_id` and `batch_id`, keep `last_sent_at`, increment `unconfirmed_sends`, record `delivery unconfirmed; re-queued`, and requeue through the normal FIFO path. A requeued batch member forms a new batch next time |
| 7 | Unconfirmed prompt at the cap | `TimedOut` |

The holds (rules 2 to 4) move no counter and write no audit event, and readers honour the deferred deadline after the condition clears. Each exists because a resend or a timeout there would be wrong:

- **Compaction.** A composer queues a paste made during compaction and submits it when compaction ends, so a resend would become a second turn.
- **Pending ingress.** The acknowledgement may already be captured and waiting in the hook ingress. Claimed but unapplied frames count. The read runs once per reconcile that has a stale `Sent` record, starting at the applied cursor, and a read failure warns and falls through to rules 4 to 7.
- **Provider start.** A resumed provider can take longer than one window to submit. The hold covers every provider kind, and steer and interrupt writes too, but never a command, a stall interrupt, or a write sent to the process before the resume. The next lifecycle observation clears the resume stamp.

The pending-ingress hold has no time limit, but its frame range is fixed. It runs from the last write, inclusive, to last write plus body window, exclusive, and retry hints never move that bound. The hold therefore ends once the backlog captured inside the window is applied, however much same-kind activity follows. Only the drainer applies it, so a sweep or `gc` that holds a record on ingress wakes the drainer at once (the `on_ingress_hold` callback of `crates/rimz/src/message/deliver.rs::sweep`). Matching by provider kind instead of card avoids duplicating adapter identity resolution in the store, at the cost of delaying an unrelated same-kind resend by that drain lag.

An applied hook event's `timestamp` is its frame's ingress capture time, not its apply time, and the ingress match compares capture time. To read a frame's drain lag from the events log, subtract the ingress id's milliseconds from the event id's.

A `Sent` command is never resent, because a duplicate `/compact` can discard context and a missing acknowledgement does not prove the first submit failed. A `STALL_INTERRUPT` note is never resent once `Sent`, for the same reason. A prompt handed to the provider on its command line (`Store::record_argv_prompt`) is never typed either: the provider submits it itself, so a resend would be its second copy. Confirmation clears `last_error`, so a held or requeued record that is later confirmed reaches history as `Delivered` with no failure sentence.

A record whose agent has simply not reached a qualifying boundary is not failing. Waiting moves no counter.

## Writing to the pane

`mux::PaneWriter` holds one per-pane advisory lock, at `RuntimePaths::pane_write_lock`, across a whole write batch: any compact-first command, every typed segment and pacing delay, the prompt paste, the `Sent` transition, the submit keys, and for an interrupt its keys and stop wait before the text. `rimz answer` and `rimz pane send` take the same lock, from any workspace. Different pane ids are independent, and identical Zellij pane ids in separate sessions share a lock, conservatively. Steer waits for the lock instead of preempting another writer. Acquisition times out after the workspace lock timeout (`crates/rimz/src/disk/lock.rs::LOCK_TIMEOUT`) as a mux error and follows the ordinary send-error recovery.

The pane lock and the [FIFO hold](#the-fifo-hold) protect different things. The lock keeps two writers' bytes apart. The hold keeps a fresh boundary send from submitting while an earlier prompt's acknowledgement is pending.

A live send checks the [typing hold](#four-modes-on-one-timing-axis) before the hibernation wake and the pane lock, and again under that lock before the first byte of each command or prompt. A queued attempt wakes a hibernating pane before its claim, with no input read first (`crates/rimz/src/message/deliver.rs::wake_before_claim`). A failed input read logs at debug and sends without holding. No pane capture participates. A hold before compact-first writes preserves the prompt's compaction intent. A hold, deferral, or retryable failure on the prompt after its compact command landed clears the intent, so the retry cannot compact twice.

`crates/rimz/src/mux/pane_writer.rs::PaneWriter::open` requires the session its writes address, and every writer passes the resolved room's session, so a write reaches that room's Zellij session from outside any pane. `rimz pane send` of a pane id first checks that the room holds the pane, because a raw pane id reaches it with no lookup. `rimz pane send @agent` and `rimz answer` open their writer through `crates/rimz/src/launcher/agent_pane.rs::open_writer`, which reads the hosting lookup before and after it takes the lock and hands back the writer only when both reads answer that pane. The budget parker's `open_loaded_writer` does the same but skips a hibernating or resuming pane instead of waking it. `rimz message` takes its target from a listing of that session, or from the store's stamped panes when the listing fails, and asks the lookup before its claim and under the lock. tmux ignores the session, because its pane ids are server-global.

A change to the lines a delivery pastes or the keys it presses also updates the live-test stand-ins that read them ([Live backend and journey tests](../../contributing/integration-tests.md#live-backend-and-journey-tests)).

### Paste, then submit

A `Prompt` is wrapped in bracketed-paste markers (`ESC[200~` to `ESC[201~`) through `MuxBackend::paste_text`, then the receiver's submit keys are pressed as separate keys ([the message keys](#the-message-keys)). The close marker is what separates text from submit. A composer that receives text and a trailing `\r` in one PTY read treats both as pasted content, with the `\r` a literal newline. The composer leaves paste mode on `ESC[201~`, so the following key is a keystroke even when every byte arrives in one read. Adding a delay does not fix a submit problem on this path. Explicit markers work even when the application has not enabled bracketed-paste mode. The live tests `crates/rimz/tests/integration/backend/tmux/large_paste.rs::large_tmux_paste_delivers_exact_bytes_and_deletes_buffers` and `crates/rimz/tests/integration/backend/zellij/pane_io.rs::paste_text_encodes_newlines_and_delivers_exact_pty_bytes` check the pasted bytes in a real pane, and `cargo xtask gate` does not run them, so a change to those bytes also runs `cargo xtask test -P live`.

Inside the paste, LF and CRLF line endings travel as CR. Composers normalize CR to a newline but drop a bare LF, and terminal emulators and tmux's `paste-buffer` send CR for pasted line endings too, so multi-line prompts land multi-line.

The backends carry a large paste differently:

- **tmux.** A tmux command frame cannot carry a full message body as an argument, so RimZ loads the marked, CR-normalized body into a uniquely named buffer through stdin and pastes it in the same invocation; markers and body take one PTY route even in copy mode ([tmux-reference.md § Pane I/O](../../externals/mux-adapter/tmux-reference.md#pane-io)).
- **Zellij.** RimZ writes the same bracketed byte stream in ordered chunks and closes the paste after a failed one. The per-pane lock spans every chunk, but cleanup cannot retract delivered fragments or guarantee closure while the backend is down.

### The message keys

Every key a delivery presses comes from its receiver kind's action recipes (`crates/rimz/src/agents/actions.rs::DeliverRecipes`), looked up for the kind of the row the write decided on, or the record's kind when there is no row. A kind whose keys were not checked against the agent, or an unknown kind, gets the default keys, which delivery presses like verified ones. [agent-support.md](../../reference/agent-support.md#message-keys) lists each agent's keys.

| Request (`DeliverRecipes` field) | Pressed by |
| --- | --- |
| `SendNow` (`send_now`) | A steer's prompt, an interrupt's prompt after its stop, and a steered compaction command into an open turn, folded with its continue or of a kind whose compact recipe declares `CompactMidTurn::Steer`: it submits the text for the running turn, or opens a turn on a resting agent. On Grok, the chord is a second Enter (triggering cancel-and-send on a running turn and a no-op on an idle composer). What Claude's and Antigravity's chords do on a resting agent, and which message they send when several are queued, is unrecorded. A bare compact command at a boundary or after an interrupt never presses `SendNow`. |
| `Queue` (`queue`) | A boundary send's prompt: it submits behind a running turn, or opens a turn on a resting agent. |
| `Interrupt` (`interrupt`) | An interrupt, before its text ([the interrupt key](#the-interrupt-key)), and the budget parker. |
| `SlashCommand` (`slash_command`) | A typed command, bare or folded with its continue, except the steered ones the `SendNow` row lists, and a boundary prompt whose paste opens with `/`. |

An attempt plans every request it will press (a boundary compaction plans only its command, since its prompts go in a later attempt) before its first pane write or compaction-command claim (`crates/rimz/src/message/send.rs::LiveTarget::write_live`), so a kind with an unsupported plan is refused before its turn is stopped or a command is typed with nothing after it. That attempt fails and, for a durable receiver, is retried; for a pane-only target it is terminal. The write plans its keys again after a stop or a compaction, in case a molt changed the receiver's kind.

At a boundary, a paste whose first non-blank character is `/` (`crates/rimz/src/store/message.rs::opens_slash_command`, the same test that keeps such a message out of a batch) presses `SlashCommand` in place of `Queue`, since Codex's queue key Tab completes the text in its slash popup rather than submitting it. A steer or an interrupt presses its usual keys for such a paste, and a sender header ahead of the text leaves the paste on its mode's keys.

A forced steer to a receiver whose row is awaiting input drops the leading Enter of a kind with a chord, since on Claude and Antigravity the open prompt could take it as its answer ([agent-support.md](../../reference/agent-support.md#message-keys)). A prompt the row does not show yet, a forced boundary send, and a forced interrupt get their usual keys. A forced steer's force covers that steer and not its retry: for a kind with a chord (`crates/rimz/src/message.rs::prompt_chord`), dispatch keeps force off the record, and a steer's claim clears it from a record queued with `--force`. A record that returns to `Queued` after the claim, parks with no pane, or resumes an ended child is then an ordinary boundary send, held while the row awaits input. The exception is a record whose typing hold saved the steer: it replays the steer with its force. Any other kind's forced steer, a forced boundary send, and a forced interrupt keep their record's force, so their retry passes an open prompt.

### The interrupt key

An interrupt stops the running turn before any of its text is written, under one pane lock. Its senders are `rimz message --interrupt`, `rimz message interrupt`, the MCP `message` tool with `mode: interrupt`, the deadline stop rung ([turn-opening injection sites](#turn-opening-injection-sites)), which sends it unforced, a hard compaction (`rimz agents compact --hard` and the [ceiling helper](#rimz-enforced-auto-compact-ceiling)) on a kind whose compact recipe declares `CompactMidTurn::InterruptThenCommand` ([Manual compaction](#manual-compaction)), whose `Command` head is typed after the stop with its `SlashCommand` keys, and the stall interrupt (`crates/rimz/src/message/stall_interrupt.rs::send_stall_interrupt`), which sends its note unforced.

An interrupt RimZ makes for a hard compaction or a stalled turn must not settle or hold the supervised run it stops. Such a stop is registered as RimZ's own (`crates/rimz/src/agents/state.rs::AgentState::ends_turn_for_rimz`), which records its `TurnInterrupted` as a clean `TurnEnded` (`crates/rimz/src/hook_drain/lifecycle/observe.rs::record_mapped_lifecycle_observation`), skips the subagent interrupt hold (`crates/rimz/src/harness/deadline.rs::interrupt_evidence`), and keeps the run parked while the continue or note RimZ queued is in flight. The key also retires the premises that end at it (`crates/rimz/src/store/message.rs::MessageRecord::retire_premises_at_key`), and marks a stall interrupt `key_pressed`, so one whose note is then withheld keeps its once-per-turn mark.

1. With the lock held, after the write's pacing and typing waits, it reads the row. Only a live `Running` or `Waiting` row gets the key (`crates/rimz/src/message/send.rs::LiveTarget::interrupt_first`): on a resting row the text itself opens the fresh turn, and a turn that ended while the send waited gets its text and send-now keys with no key first. The awaiting-input refusal without `--force` comes from dispatch's preflight and from the same row, or the bound row when the live card has no row, so a prompt raised while the send waited for the lock or the pacer still refuses it.
2. It asks the hosting lookup again (`crates/rimz/src/message/send.rs::LiveTarget::interrupt_withheld`, comparing against the live row's `agent_id` rather than the record's, since queued records can retain a provisional launch id). When the lookup does not answer the receiver's session in the pane, a failed read included, it writes nothing and returns the claim to `Queued` with `attempts` unchanged, and the receipt says the message was not interrupted, with the cause and `rimz message interrupt <id>` to send it again.
3. It presses the kind's interrupt keys, then waits (`crates/rimz/src/message/send.rs::wait_for_stop`) until the turn it stopped is closed or another has started, the live row is gone, or the confirmation bound elapses. Nothing is typed before that wait ends: agy read text typed 15 ms after Escape as one Alt chord, losing the interrupt and the first character.
4. It asks the hosting lookup again and withholds the text as step 2 does, but the receipt says the turn was interrupted and the text not sent, with `rimz message steer <id>` to send it. The wait outlasts every decision step 1 made, so `crates/rimz/src/message/send.rs::LiveTarget::decide_now` makes them again on the row the wait left: the claims still held, the premises, and the awaiting-input refusal without `--force`. Then it writes as steer does, with no smart-compaction command, since Escape can restore natively queued text into the composer and a typed `/compact` would join it as a prompt. Past the bound the text still goes out, and the receipt reads not confirmed.

A clean turn parked on background work already reads `success` in [`AgentState::effective_status`](../../../crates/rimz/src/agents/state.rs) (`sleeping` with a pending wait), so it skips the key as a resting turn.

The key does not guarantee a fresh turn. Codex's expanded question editor, for one, takes pasted text as an answer ([codex-reference.md § Async questions](../../externals/agent-adapter/codex-reference.md#async-questions-observed-on-01580)). Escape puts natively queued text back into the composer on Codex, Pi, and Antigravity ([Antigravity](../../externals/agent-adapter/antigravity-reference.md#interrupt-and-queued-messages)), and Claude returns a just-submitted prompt when stopped in its first second, so the interrupt's text can be submitted joined to it. Claude drains a message queued with Enter as a new turn right after the Escape, so the send-now keys can land in that turn.

The stop is read from the folded row, so it shows only once the kind's stop evidence reaches the store. Both CLI paths report an unconfirmed stop on stderr and still exit 0, because the text was sent. An unconfirmed stop can mean the turn is still running or that its stop went unreported, as from an untrusted Codex `Interrupt` hook. Confirmation is transient, never stored, and proves no restart.

Two hazards are accepted. The budget parker may press its interrupt sequence at the same instant, which produces a double interrupt key. A stopped Codex turn does not mean every descendant process exited.

### Commands are typed

A `Command` body takes the raw type path, because a composer treats pasted text as literal content and a pasted `/compact` would land as a prompt. The raw path is byte-faithful with no close marker, so timing does the separating work that the marker does for prompts. A composer can reassemble fast typed characters into a synthetic paste and suppress an Enter that follows the burst ([Codex's paste burst](../../externals/agent-adapter/codex-reference.md#paste-burst)). RimZ therefore waits the [command-submit delay](#timing-knobs) between typed segments and before its submit keys.

A compaction command queued before its agent molted to another kind is rendered through the receiver's compaction recipe (`crates/rimz/src/message/send.rs::compaction_for_receiver`), so a queued instruction rides only onto a receiver whose compact command takes one. The `Sent` record carries the text typed, and its `message.sent` event only that text's length. A receiver whose adapter has no compaction command gets the command as queued.

A compact command with an instruction or a folded continue is typed in two segments: the declared command and its trailing space, then the rest one submit delay later (`crates/rimz/src/message/send.rs::LiveTarget::write_text`). A composer can classify one long typed chunk as pasted text, and typing the command separately keeps the slash literal so it dispatches, with the paste-classified remainder as its trailing text. A folded line's `Sent` records keep the bare command on the `Command` and the folded single-line text on the tail, so prompt alignment matches the transcript. A bare command, multi-word plugin commands included, is one segment.

`rimz pane send` also uses the raw type path, since a bare shell would print the paste markers literally.

The send path spaces messages, never a paste and its submit. It sleeps one [message interval](#timing-knobs) before each message after the first, so fan-out members and a compact-then-prompt pair reach the composer as separate events.

### The Sent-before-submit barrier

`crates/rimz/src/message/send.rs::LiveTarget::write_text` records the batch as `Sent` after all its text lands and before it presses the submit keys. A submitted message is therefore always preceded by its durable record and audit event. The reverse order would let an agent start a turn RimZ has no record of.

A crash between the `Sent` write and the submit keys leaves a record whose text sits unsubmitted in the composer, which reconciliation handles. A record that a cancel, clear, or archive finalized during the write is not recreated as `Sent`. The write logs a warning naming the message ids and still presses the submit keys, since the paste cannot be retracted and text left in the composer would glue onto the next write.

### The message header

Every attributed prompt carries a header before the record text. [The message header](../../reference/cli/message.md#the-message-header) in the CLI reference shows it and lists each `Type`, what it is sent for, and its `From`. `crates/rimz/src/store/message/tests.rs::every_harness_notice_header_is_indexed_in_user_docs` keeps every harness notice `Type` on that page.

Commands carry no header, whatever their sender (`crates/rimz/src/store/message.rs::MessageRecord::ships_headerless`), and neither do system records, `--no-from` sends, or the person's own prompts (`MessageSender::Human`: a user-shell `rimz message`, `rimz answer` on a raised ask, a prompt sent to a running cohort's leader, a resume prompt), which reach the pane as the bare text a person would type. An unknown harness notice keeps its string and takes ordinary harness delivery ([store.md § What is in it](../store.md#what-is-in-it) explains why the string survives).

A handle gains `#channel` when the delivery crosses lanes and the sender's lane is addressable ([Resolving the channel](./fleet.md#resolving-the-channel)). When a live sender carries a lane with no addressable `#channel` form (a foreign checkout named `root`) and a non-provisional session id, `crates/rimz/src/address.rs::agent_sender_handle` prints `@<session_id>` regardless of the recipient's lane so replies reach that sender across lanes; a lane-less sender, a provisional id, or an absent sender keeps the `sender_handle` form (using the stored fields when absent). The recipient's lane comes from its registered channel, its live pane channel, or the addressed channel, so a just-launched teammate in the same lane does not gain a spurious suffix before pane capture lands.

The `From` label in parentheses is left out when it, or its team-profile role, repeats the handle (`crates/rimz/src/address.rs::sender_label`). That role is split at the profile name's first dot without reading team config, because team names cannot contain dots.

`agent_sender_handle` otherwise uses `crates/rimz/src/agents/petname.rs::sender_handle` so, unlike the [listing handle](./fleet.md#petnames-and-the-canonical-handle), it never depends on a profile's or kind's current uniqueness. A matching live peer supplies identity and its addressable channel, and otherwise the stored sender fields do. A bare-resumed launched agent still carries a minted name recovered through ancestry. The kind fallback is for senders with no role or name, such as a hook-registered agent or an unknown parent.

The receiver's turn-start hook parses every notice header into transcript entries with body text only ([transcript.md § Writing entries](./transcript.md#writing-entries)). Header parsing and prompt alignment share one sender grammar (`crates/rimz/src/store/message.rs::parse_sender_handle`). The `, wants a reply` mark is stripped from the end of the line, never by splitting at a comma, since a `#channel` suffix may hold one. Both the mark and the label are stripped before `entry.from` is written, which leaves the bare reply address.

## Compaction commands

Every compaction RimZ starts is a durable `Command` record: smart compaction ahead of a prompt, idle compaction, flip compaction at a team hand-off, `rimz agents compact`, and the [ceiling helper](#rimz-enforced-auto-compact-ceiling). Routing the command through a record gives it the same claim, retry, audit, and at-most-once write as any message.

An automatic command is perishable (`crates/rimz/src/store/message.rs::MessageRecord::expires_at`), unless it carries the hand-off premise: a stage-flip compaction waits behind a running turn for as long as it takes, and its cold-cache rule is its expiry ([Message premises](#message-premises)). Expiry is judged at read time, so an expired record holds no FIFO slot even when no sweep runs, and steer and interrupt cannot bypass it. Read-time expiry belongs to `MessageRecord::is_deliverable` with no helper or reader-local guard beside it, except where a path inspects a queued command outside `is_deliverable`: `crates/rimz/src/message/deliver.rs::delivery_candidate` (steer and interrupt), `crates/rimz/src/message/compact.rs::refuse_repeat`, and `crates/rimz/src/store/writer/queue.rs::Store::join_queued_command`. A lapsed claim returns to `Queued` and ages by its original enqueue time. An operator's command, including an automatic one joined by a manual request, does not age out.

`crates/rimz/src/agents/registry.rs::compact_command` is the one composer every automatic caller uses, so each picks the [brief for the agent's seat](../../guide/configuration.md#smart-compaction) the same way. The brief is folded to one line because a newline would submit it, and the send path types it as the [second segment](#commands-are-typed).

### The repeat guards

Two guards stop a repeated compaction.

**The context baseline** is the reading the last compact command fired on (`crates/rimz/src/agents/state.rs::AgentState::last_compact_command_tokens`). Compact-first delivery, idle compaction, and the hand-off premise refuse a reading equal to it. Without this a stuck gauge would compact on every message.

**The unprompted marker** (`crates/rimz/src/agents/state.rs::AgentState::compacted_awaiting_prompt`) holds back every RimZ compaction and the mid-turn reminder, on a kind with native turn-start hooks, until the agent is prompted again. [The compaction bracket](../agents/model.md#the-compaction-bracket) says what sets and clears it. Of a command's statuses only `Sent` stamps it: the hook records before the acknowledgement, so a stamp on `Delivered` would restore a marker its prompt or close hook already cleared.

A command can wait in the queue past the compaction it was meant to cause, so delivery judges it again. A compaction completed after the command's `enqueued_at` reached its goal, whoever caused it, and withdraws it, before the claim or under the pane lock (`crates/rimz/src/store/message.rs::MessageRecord::broken_row_premise`); a row an older binary folded carries no `compacted_at` and holds the command. Between the two, a set marker returns the command to `Queued` while the agent is still compacting, and settles it `Errored` once that compaction has finished (`crates/rimz/src/message/deliver.rs::execute_attempt`).

Standalone callers also refuse an open compaction bracket or a non-terminal command in the card's queue (`crates/rimz/src/message/compact.rs::refuse_repeat`). Two queued records are skipped: an expired automatic command and a queued idle compaction whose decision lapsed after a later turn. `refuse_repeat` leaves those records for the sweep or delivery guard to clear, while a claimed one still refuses until its post-claim check. A [manual compaction](#manual-compaction) and the ceiling helper can join a waiting command instead.

### Smart compaction

A provider compacts on its own near its context ceiling, possibly mid-edit. Smart compaction uses one [seat line](../../guide/configuration.md#smart-compaction) at two moments: it reminds a busy agent to compact itself, or compacts a resting agent before a message lands. The `auto-compact` ceiling remains the backstop, with its own window.

Every pane write decides on one row read under the pane lock after its waits, because the receiver can open a turn, raise an ask, or leave the pane while the send waits (`crates/rimz/src/message/send.rs::LiveTarget::decide_now`). The hosting lookup lists the room's panes, so it runs before the claim check and the row read, and no multiplexer call separates those from the decisions. When the live card has no row, a record with a launch id releases its claim; one without judges the row the send was bound to, and with neither it keeps no gate. A withdrawal commit waits on the workspace lock behind any hook frame applied meanwhile, and can cancel a "still queued" warning in the same batch, so the lookup, the claim check, and the row read run again after each one until a pass withdraws nothing.

A receiver that moved panes, or closed its gate other than by raising an ask, during the waits releases the claim to `Queued` and counts no attempt, so a later one reaches the pane the agent is in by then. A record without a launch id (one an older binary wrote, or one queued to a hand-started root) has its row held to the claim's pane only when that row belongs to a launch, since that is the only row a swap replaces. The provider-start hold also covers an unforced steer or interrupt of a resume follow-up or a compaction command: typing into a kind whose resume reports its start before a session starts kills the resume, and a compaction command outranks the follow-up in FIFO.

Compact-first judges the fill on that same row, so a parked record reads it at the boundary, not at enqueue. It is skipped while the row holds an open turn. It is also skipped while the receiver's login [holds a compaction back](#idle-compaction), and the prompt is then written uncompacted in the same delivery: the message is the sender's own request, so RimZ does not hold it until the reset. A prompt canceled after its claim check can still cause its compaction.

At rest, the delivery modes compact differently:

- **Boundary.** The compact command goes alone, and `CompactionEnded` starts a fresh delivery of the released prompts against the new window.
- **Steer and interrupt.** The prompt follows the command one message interval later. Reconciliation holds that `Sent` prompt while the compaction bracket delays its confirmation.

The assist record of a compact-first delivery takes its handle from the snapshot peer matched by card identity, because the row read under the lock carries runtime fields that miss the whole-row equality `crates/rimz/src/address.rs::agent_handle` falls back to.

#### Mid-turn reminder

The reminder asks a filling agent to compact itself, and the host pass decides it in `crates/rimz/src/harness/soft_compact.rs::reminder_due`. The [configuration guide](../../guide/configuration.md#smart-compaction) lists the kinds that skip it and its two rungs. Four of its conditions come from other parts of the system:

- A compaction command waiting in the queue withholds no reminder, since the agent's request to compact joins it ([Manual compaction](#manual-compaction)).
- A blank `[resume] auto_continue_text` withholds it, since a self-compaction would then owe no continue.
- A reading at or over a RimZ-enforced ceiling withholds it, since the turn is left to the [ceiling compaction](#rimz-enforced-auto-compact-ceiling).
- On an adapter that declares `Capabilities::lifecycle_reports_fill`, a new compaction epoch alone does not re-arm the reminder: the fold must also have seen a reading under the seat's line since the last one. A reminder withheld for that is a [diagnostic](../diagnostics.md). The check does not apply after a `/clear` or on a continuation row, whose mark names no epoch.

The host pass is read-only on the store, so it arms a due rung in runtime files, and the root agent's next hook-context event whose carrier reads the reply claims it (`crates/rimz/src/cli/hooks.rs::claim_reminder`). An agent-owned hook with a launch id claims by that id and takes only a claim for the payload's session, since a native child shares its parent's env. Any other claims by the payload's session: a daemon-owned hook must, since its env belongs to the daemon. The rename that takes the file is the claim, so concurrent hooks attach the reminder once. [The rollup](../agents/model.md#the-rollup) says how the fold spends the rung.

The runtime files are replaceable caches, not durable claims. A pass that runs after a hook's take but before the fold reads its claim event finds the armed record and arms nothing again. A claim event that fails to append leaves the rung unspent in the fold, and the armed record prevents a second reminder only while the reminder stays due: a turn end, a wait on the user, or a capacity block removes it, and the rung can arm again later in that epoch.

Nothing follows the last rung: an agent that ignores it is left to its `auto-compact` ceiling. Two races are accepted. Observation costs at least the producer tick plus one base-snapshot pass, and the reminder then waits for the agent's next hook-context event, so an auto-compaction can win before the agent acts on it. A turn that ends with no such event carries no reminder.

A self-compaction owes the agent a continue. A new command and its continue queue in one commit before the command's delivery attempt, so no turn end, interrupt, or clear falls between the command and the debt (`crates/rimz/src/store/writer/queue.rs::Store::queue_message_with_tail`). The command ranks ahead of queued prompts and the continue behind them, so the compaction is typed first at the turn end, and any waiting prompt delivers ahead of the continue and settles it at turn start. While the continue is owed and not terminal, it counts as a [supervised-run wake](./scripting.md#parked-runs), holds idle-stop, and lifts the card's resting display to running. The [rollup](../agents/model.md#the-rollup) owns what sets and clears the debt.

Delivery withdraws a continue its row does not owe, or whose command left the queue untyped (`crates/rimz/src/message/premise.rs::broken`). That check reads the command through every history bucket, because `list_history` stops at its newest records. The turn-start clear runs only the row's half of it, so a queued continue whose command ended untyped stays queued until the next delivery attempt. A command that was typed keeps its continue even when no compaction hook confirms it, unless the continue is owed past the stop or the command was typed at once ([Manual compaction](#manual-compaction)).

#### RimZ-enforced auto-compact ceiling

RimZ enforces the ceiling on a kind that takes part in smart compaction and has neither a window switch nor native auto-compaction of its own (`crates/rimz/src/agents/registry.rs::auto_compact_enforcer`). The kind's interrupt keys must also be verified, because a kind whose compact recipe does not steer takes that key at the ceiling. The producer and its detached helper share one decision, `crates/rimz/src/harness/soft_compact.rs::ceiling_due`.

The helper compacts as an effective hard request does ([Manual compaction](#manual-compaction)). It joins a non-automated compaction already `Queued` for the agent. One that is automated or carries a premise or an unlapsed idle decision withholds the firing instead, because the stop could withdraw that command and leave the agent stopped for nothing. Its own command carries the `over_ceiling` premise, so a turn that ended or a reading that fell before RimZ's first key types nothing. Pressing the key retires the premise, so the stop that key made never withdraws the command waiting on it.

When another message is steered in while Antigravity's running step still holds the folded `/compact <continue>` line, the agent takes both in together and compacts nothing ([1.5.17 capture](../../externals/agent-adapter/antigravity-reference.md#interrupt-and-queued-messages)). The command is never confirmed and times out unresent ([reconciliation](#reconciliation) rule 5).

### Idle compaction

Idle compaction sends a compact command to a resting seat, solo or team, with no prompt behind it. The point is to compact while the prompt cache is still warm, shortly before it expires. The producer and the helper share one decision, `crates/rimz/src/harness/idle_compact.rs::due_compaction`. The [configuration guide](../../guide/configuration.md#idle-compaction) owns the floor and which seats qualify.

A seat [keep-warm](#prompt-cache-keepalive) holds is skipped, so the two reflexes never race on one cache window.

A seat whose login holds a compaction back is skipped too (`crates/rimz/src/agents/account.rs::ProviderCapacity::compaction_blocked`). The test shares its window and model checks with the one that stops a [cache ping](#prompt-cache-keepalive), except that paid extra usage which carries a spent window lets the compaction through and not the ping. The keep-warm hold can let go at a spent window with the cache still warm, at its horizon or at `cache_keepalive_max`, or stay off the row while a rejected ping is still open, so this test, not the hold, keeps the compaction back there. The skip writes no pacing file, so the seat compacts after the reset if it is still due.

#### The idle window

The window opens one `prompt_cache_margin` before the cache expires and closes at the expiry, so a seat found past its cache lifetime is left alone instead of compacted cold (`crates/rimz/src/harness/idle_compact.rs::fire_point`). The [configuration guide](../../guide/configuration.md#idle-compaction) owns how a lifetime resolves, and [providers.md](../agents/providers.md) the sign-in stamp it reads.

The window is anchored at the last request ([activity clocks](../agents/model.md#activity-clocks)), which leaves the final generation out of the margin. The margin has to cover the producer tick, the helper spawn, and the keystroke-to-request delay. `crates/rimz/src/harness/idle_compact/tests.rs::cache_timing_reaches_the_request_before_expiry` pins the figures assumed for each; they are premises, not measured latencies. A slow pass or early eviction costs a cache write, never correctness.

#### The producer and the helper

The host spawns a detached `rimz agents idle-compact`, which keeps store writes out of the sidebar's import graph. The helper skips a hibernating pane [without waking it](./hibernate.md#what-wakes-an-agent). Checking the pane takes time, so the helper then decides again on a freshly read row, and that second row's turn edge is the `idle_since` the [turn guard](#the-idle-compaction-turn-guard) compares (`crates/rimz/src/cli/agents_cmd/idle_compact.rs::run_idle_compact`).

Three layers make it once per idle stretch:

1. The producer's cache-class record suppresses the same request, keyed by `AgentState::request_key()` so the provider's record replacing the estimate for that request refires nothing, and throttles helper respawns. This pacing is producer-only: the helper must not veto its own spawn record.
2. The [repeat guards](#the-repeat-guards) refuse a second outstanding command and the same occupied reading.
3. For adapters with native turn-start hooks, the unprompted marker stops the helper until the next turn opens, whether from a queued prompt or text typed into the pane. Adapters without them have only the first two layers.

### Manual compaction

[`rimz agents compact`](../../reference/cli/agents.md#compact) and the MCP `self_compact` tool share `crates/rimz/src/message/compact.rs::compact_agent`. On a row that holds an open turn, a continue is owed to the agent's own request, unless it asks for none or `[resume] auto_continue_text` is blank, and to an effective hard request; a person's or a peer's ordinary request owes none. An ordinary request's command that is typed at once cut no turn short, so its continue is withdrawn (`crates/rimz/src/message/compact.rs::send_compact`). The verb refuses adapters without native turn-start hooks, since the strict no-repeat guard cannot work for them. The record is not automated, so it leaves a durable message and audit event but no assist record.

While the agent's compaction command is still `Queued`, a request joins it and queues no second one, an expired command or lapsed idle compaction aside ([the repeat guards](#the-repeat-guards)). The join confirms under the queue lock that the command is still `Queued` and unexpired (`crates/rimz/src/store/writer/queue.rs::Store::join_queued_command`) and clears its `automated` flag so an automatic command joined by a manual request does not age out before it is typed; a command that left or expired first gets the request a fresh guard, so a claimed or sent one refuses it. A request with an explicit instruction is refused instead of joined, since the waiting command's text is already written.

A hard request ends a busy agent's turn for the compaction. A queued command that carries a premise or an idle decision (`idle_since`) makes it fall back to an ordinary request, because stopping the turn can withdraw the command once the turn ends and leave the agent stopped for nothing. The [CLI reference](../../reference/cli/agents.md#compact) lists the other fallbacks.

An effective hard request marks its continue as owed past the stop, and the fold copies that onto the row before any key is pressed (`crates/rimz/src/agents/state.rs::OwedContinue::past_stop`). While the row owes it, the stop is RimZ's own ([the interrupt key](#the-interrupt-key)): `crates/rimz/src/agents/state.rs::AgentState::ends_turn_for_rimz` makes ingestion record the interrupt as a clean turn end before the append, so every event reader sees the turn end a compaction waits for. A stop from before the continue's enqueue does not count, so a person's Escape still in ingress stays theirs. A typed command that times out unconfirmed withdraws the debt in the same queue commit, so no later stop reads as RimZ's.

What an attempt that did not type the command leaves depends on the key (`crates/rimz/src/message/compact.rs::untyped_fate`):

- **No key pressed.** The request leaves what the same request without `--hard` leaves: `Store::soften_untyped_command` withdraws the continue owed past the stop and queues one the join replaced in the same commit. A command the ceiling helper queued itself is withdrawn with its continue instead, since its next pass tries again.
- **Key pressed.** The stop is RimZ's, so a command still waiting keeps its continue and is typed at the boundary that stop made.

In both cases a command still waiting loses any live replay its hold saved, so it waits for the turn boundary, and a command that ended untyped withdraws the continue behind it.

## Prompt-cache keepalive

The keepalive pings a resting agent shortly before its provider's prompt cache expires, so that the next real turn reads a warm cache. It covers an agent asleep on a pending wait and one that [keep-warm](#the-keep-warm-hold) holds, and both go through `crates/rimz/src/harness/cache_keepalive.rs::should_keepalive`. The [configuration guide](../../guide/configuration.md#idle-compaction) owns the settings.

No team or context-size gate applies. A window missed entirely is skipped for good: no late ping fires, and pings for that sleep end until the agent's next turn moves the anchor.

A login whose usage window is spent gets no ping, even when paid extra usage would carry the request. The producer checks this before it writes a claim, so the agent is pinged once the window resets if it is still due.

### The keep-warm hold

Keep-warm extends the same reflex to an agent with nothing pending, for a horizon after its turn ends. The [configuration guide](../../guide/configuration.md#keep-warm) owns how a seat's horizon and `while` clause resolve.

Of the `while` verdicts only a false one drops the horizon (`crates/rimz/src/harness/cache_keepalive.rs::SeatPolicy::horizon`). An unknown one, where an unread board leaves the terms unsettled, keeps it. `crates/rimz/src/config/harness.rs::KeepWarmPolicy` keeps shorthand values and `max`/`while` blocks as separate variants, so that shorthand `off` can cancel an inherited `while` and solo profile validation can refuse a `while` on a block alone. A Pi launch reads the declared horizon for its [long prompt cache](../agents/adapter_pi.md#long-prompt-cache).

The horizon is anchored at `AgentState::turn_ended_at`, which a ping never moves, because [a ping-only turn is not agent activity](../agents/model.md#keepalive-pings).

`crates/rimz/src/harness/cache_keepalive.rs::holds` is the one predicate that says whether keep-warm holds an agent, and idle compaction, hibernation, and the card's held clock all ask it. A hold is a horizon the pings can still maintain, never a merely configured one, so an agent that is not held compacts on its normal window whatever horizon it declares. The agent must rest in the durable lifecycle: a `running` row that only a provider settle marker rests is not held, because the event fold cannot see the sidecar and would fold its ping as work.

A spent usage window is not part of the predicate. A held agent whose window is spent gets no ping but stays held, so hibernation stays deferred until the unpinged cache goes cold, and idle compaction makes its own check once the hold lets go.

The producer publishes the admitted horizons for the [sidebar's cache clock](../sidebar/state.md), and enrichment applies `holds` to them on every fold. A renderer therefore learns the hold without resolving definitions, and a status change, or a change to a harness setting `holds` reads, ends it without waiting for the heavy lane. A board flip or a changed horizon waits for the next heavy pass, the one that decides pings.

### The ping

The producer records the request anchor under a runtime lock before it spawns the helper, so the sidebar and one-shot refresh paths share one claim per session and anchor even when they race (`crates/rimz/src/harness/cache_keepalive.rs::keepalive_agents_with`). A failed spawn consumes that claim.

An anchor still unmoved shortly before the cache expires, with no ping turn open, gets one more fire, forced, claimed in a second file so that a binary that knows only the polite claim never refires it. It recovers a polite fire lost to a failed spawn or held by someone typing. `crates/rimz/src/harness/cache_keepalive.rs::FORCED_LEAD` budgets for the measured worst case from producer decision to provider request (a fold up to 6 s old on an unwatched sidebar, 1 s producer rest and fold wait, 4 s from enqueue to paste, and 7.5 s from paste to request, with about 10 s to spare). A margin at or under that lead makes the one fire per anchor the forced one.

The forced ping passes the typing hold, and it also takes [first rank on its card](#the-fifo-hold): the typing that holds the ping holds every older record too, and the ping carries no ordering meaning. Every other gate still refuses it. It claims alone, so no follower rides past the hold. A polite ping keeps its FIFO turn.

The helper decides again on fresh state, rereading the login's capacity so that a window that filled since the claim stops the ping. The ping states facts and gives no instructions. One the helper cannot write settles at once instead of waiting for a later boundary, unless another sender has claimed it, and its assist carries the record's own reason.

The write check withdraws a ping whose lifespan ended during its waits, wherever it sits in the batch, and the other members stay in the write. The lifespan is the cold instant the helper read. When that instant has since moved earlier, or is unknown, only a ping at the batch head is stopped, which errors the keepalive records and returns every other member to `Queued` with no attempt counted.

A ping turn in which the agent does work folds into its parked supervised run as a wake turn would: the first tool hook clears the park and seals its prior report into the answer ([parked runs](./scripting.md#parked-runs)). A ping with no work leaves the run parked and its answer untouched.

### The cap

`harness.cache_keepalive_max` bounds any unbroken run of pings, sleeping or keep-warm alike. It also bounds how far off a launched child's provider-limit reset may fall for the child's run to be held to it ([a child parked on a provider limit](./subagents.md#a-child-parked-on-a-provider-limit)).

Its clock is `AgentState::keepalive_since`, the agent's last request before the run of pings, which [any other turn start clears](../agents/model.md#keepalive-pings). `crates/rimz/src/harness/cache_keepalive.rs::run_reached_cap` reads stamps alone, so the producer and the helper's recheck agree. With no stamp the first ping of a sleep or keep-warm hold is always allowed, so a maximum shorter than the cache lifetime still yields one ping.

The helper's final-ping line uses a different clock, the instant the helper decides (`crates/rimz/src/harness/cache_keepalive.rs::final_ping`). When that sits just under the threshold and the ping's recorded request lands just over it, the run ends without the final line.

### Best effort

The keepalive is cache retention, never durable correctness. A slow refresh, no sidebar host, or early provider eviction can cost one cache write, but cannot lose a wait or its eventual wake. Config load refuses a margin at or above any finite configured cache lifetime or `cache_keepalive_max` (`crates/rimz/src/config/harness.rs::deserialize_checked`), during deserialization so that the refusal reads like any other invalid value. It cannot judge the agent's own later cache writes.

## The shared turn reader

`crates/rimz/src/message/turn_wait.rs::TurnWaitView` answers whether an agent's turn has completed, and if not, why. `rimz agents wait` reads it on every poll, and the supervised-run owed predicate reads its terms ([parked runs](./scripting.md#parked-runs)).

The view loads the loop catalog's pending waits, then the message queue, then the rollup. That is the reverse of the order a wake publishes them (message record, row consumed, turn start, delivery ack), so a wake in flight shows in at least one read. Waits not attached to a runtime row stay on the view, so that `harness::owed` can attach them to a retained audit row the runtime snapshot omitted.

A rested agent with a pending wait, a `Wait`, `Signal`, or `StallInterrupt` notice in flight, or a person's or an agent's prompt on its way reads as `Sleeping`, so that rest is not its finish. A fleet, team, or workflow report in flight counts only for the owed predicate. A resting agent on a model its provider refuses reads `Failed`, so a waiter reads its turn as finished.

A `Sent` wake or prompt stays in flight until its deadline passes, and for as long as the receiver's compaction bracket is open. The view applies the deadline itself, without waiting for reconciliation. A `Sent` prompt counts because one lifecycle frame folds the supervised run before it acknowledges delivery, so the Stop's owed read can find the record already claimed and sent by an independent sweep.

A command opens no turn, so `rimz agents compact` never counts as a message in flight; its owed continue counts through the compaction-continue term instead. A `--no-from` send is stored as `System` text and never counts.

A blocking wait tells its caller about human and agent prompts queued behind it (`crates/rimz/src/message/announce.rs::WaitCaller`). Each blocking wait (`teams wait`, `workflow wait`, `agents wait` including `--filter` and stdin, `subagents wait`, and the MCP `join` in `crates/rimz/src/mcp_tools/join.rs`) stamps its start before its target reads and first queue check, so a prompt that a concurrent wait announces during them is still announced here. A person's shell gets no announcement. A failed store read or write skips the check, because the prompts still arrive at the caller's turn end.

## Scheduling and wakeups

The room's sidebar host notices when a parked message comes due, through a deliberately thin handoff:

1. The store refreshes `lanes/message-wake.json` in its paired runtime after every live-queue file write, under the same workspace lock, from the records just written. The stamp is the earliest time worth a look (`crates/rimz/src/store/message.rs::queue_wake_deadline`). A standalone compaction left `Queued` arms the stamp too, so its sweep does not depend on later message traffic.
2. The host reads only that file, and when the stamp comes due spawns a detached `message sweep` ([`fire.rs`](../../../crates/rimz/src/message/fire.rs)). For an unchanged stamp value it waits one prompt delivery window between spawns; a changed due stamp wakes immediately. The host does no store reads, store writes, or queue selection.
3. The sweep (`crates/rimz/src/message/deliver.rs::sweep`) settles what expired or went stale, evaluates unmet conditions, and delivers ready FIFO heads. It reads the live queue before building its snapshot, so an acknowledgement after that queue read cannot free a card in an older idle snapshot, and a record enqueued between the two reads can still deliver. It then calls `Store::rearm_message_wake` to refresh even an unchanged queue, since a queued record whose `not_before` passed contributes its retry floor instead. No-op queue commits alone do not refresh.

The stamp is a cache write, atomically replaced without fsync. A refresh failure warns that the sweep may run late and never fails the queue commit, because a wakeup is latency and never delivery truth. The refresh precedes history and event appends, so a later error cannot skip it. A workspace identity rewrite refreshes the moved room's paired runtime too. The sweep is single-flight through a file lock, so overlapping wakeups collapse into one pass.

Some deadlines are in the stamp for a reason the code does not show. A ready ordinary `Queued` head without a retry hint contributes its `updated_at`, which recovers a message to an idle agent that missed the live send. A queued perishable command caps its wake at its expiry, even when its schedule or retry floor is later; that only tightens cleanup latency, since read-time expiry already releases its FIFO slot. A queued resume follow-up caps its wake at a future `register_by`, so a later schedule cannot delay the registration check, and a past one does not force repeated immediate wakes for a card that is already live. A queued `Resume` record with no typing hold arms only its lifespan end, if it has one, because auto-continue drives it again.

Condition evaluation inside a sweep is one transaction against one context-enriched snapshot, and heads it makes eligible deliver from the same snapshot in the same run, unless their card was held in the queue read after reconciliation. While the watched agent is in the awaited status, or under the review that ends in it, an unmet `when` condition sets `retry_after` to the projected trip time, so a 58-minute dwell wakes once at 58 minutes; otherwise, while that agent is in the snapshot, it is looked at again one delivery window later. An active typing hold's deadline comes before all of these; without one, the earliest of a record's conditions wins. A met stamp survives session end and receiver delay, which is how a busy receiver still gets the message at its next boundary.

### Back-off

The sweep backs off because the host ticks often. When it cannot deliver a ready head, it sets `retry_after` one delivery window ahead, or at a nearer `register_by`. A typing-hold refusal instead keeps `retry_after` at the hold's exact deadline, and a refused wake at the exact next try (`crates/rimz/src/message/deliver.rs::DeliveryVerdict::held_until`). If a sweep dies or loses the single-flight lock without re-arming, the host's spawn guard delays its next attempt by at most one window. A record refused before its claim stays `Queued` with its `attempts` untouched. On a `Queued` record, `retry_after` is only a wake hint: it does not affect readiness, FIFO position, claim leases, or hook-driven delivery; the typed `typing_hold` is what refuses delivery until its deadline.

A back-off on `NoPane` or `NotHosted` also records the blocker in `last_error`, in the same queue commit and in the words `rimz message show` prints. A defer on any other verdict clears it, so a pane that returns while the receiver is busy leaves the gate as the only thing `show` reports. It clears that blocker and nothing else: a real send failure recorded by a requeue stays. That is why the recognizer (`crates/rimz/src/message/deliver.rs::is_no_pane_blocker`) sits beside the sentences it matches, and the store applies it without reading the words.

An ended receiver is terminal instead. The sweep archives open records for the card, plus records with an unmet `after` or `when` condition watching it, only when their `enqueued_at` is at or before the observed `ended_at`. A record with an unmet `when` on an agent missing from the snapshot is archived with no cutoff (`crates/rimz/src/message/deliver.rs::condition_sweep_update`). The archive writers apply the `ended_at` cutoff under the workspace lock, so a concurrent resume's newer messages survive a stale sweep snapshot. The end-hook reactor archives without the cutoff, in realtime, and orphan GC is the backstop.

### Schedules

The duration and wall-clock forms, and the `timezone` they resolve in, are in [cli/message.md](../../reference/cli/message.md).

`rimz message --schedule` and `rimz watch` feel alike and work differently. A schedule is a floor on a record that already exists: the text is written now and held until its time. A wait is a loop task that holds no message until its trigger fires. That is why a wait can wait on a condition or a command, and why its text appears in the queue only when it lands ([loops.md § Waits](./loops.md#waits)).

## Sender notices

An agent that sent a message gets one notice when the message ends undelivered and one when it stays queued too long. Only agent senders get either, so a notice cannot cause a notice. Neither notice is an owed wake.

**Undelivered.** The notice (`crates/rimz/src/store/message/sender_notice.rs::for_undelivered`) is queued in the same commit as the ending, and a closed record leaves the live queue once, so an ending cannot notify twice. `Errored` is left out: a send failure is reported inside the sender's own send call. A queued compaction refused as a repeat also ends `Errored` without a notice. Delivered and deliberately canceled messages do not qualify.

**Still queued.** The sweep classifies a refused head's verdict (`crates/rimz/src/message/deliver.rs::DeliveryVerdict::stall_class`): a receiver that is not working earns the notice sooner than one that is busy in a turn, compacting, or typed into, and a wait the sender asked for (a schedule, a condition, a place in the queue) or a child's resume that has not registered earns none.

Each qualifying pending record on the refused head's card is measured from its own `enqueued_at`, not just the head, and its own schedule and conditions must be met. An unconfirmed-send requeue keeps that clock, while `message requeue` creates a fresh message. `Store::queue_still_queued_notice` stamps the record and queues the notice in one commit, so a second call changes nothing. The original message stays queued. The two delays have [overrides](../../reference/cli/message.md#the-message-header) independent of the delivery window.

`crates/rimz/src/store/message/sender_notice.rs::resolve_sender` picks the recipient: an unended card of the sender's kind that is not a provider subagent. When the sender has `agent_id`, the card must answer to it as its session id or a current or earlier launch id. Otherwise the recorded name must match. Among several matching live cards, the one in the sender's recorded channel wins, and with no recorded channel or none of them in it there is no notice. It never falls back from a stale id to a recycled name. With no matched live sender there is no notice, only the ending's own audit.

The queue commit refreshes the wake stamp for the notices it queues, including endings outside the sweep (lifecycle hooks, GC, worktree creation or retirement), so no caller-side refresh or notice timer is needed. Notices write no assist record: the message record and its queued audit event are the durable account.

## Storage and audit

```text
records/messages/messages.jsonl        live Queued, Claimed, and Sent records
audit/messages/<bucket-start>.jsonl    terminal records, with text
log/events.log.jsonl                   message.* audit events, without text
```

The queue file holds only live records and is the truth. One queue transaction rewrites it when the live set changed, then appends terminal records to history, then appends the audit events, all under the workspace lock ([store.md § Write classes](../store.md#write-classes)). The queue file is created lazily, so in an empty workspace each queue read on the hook path costs one missing-file stat.

`list_history()` stops at the newest `HISTORY_READ_LIMIT` records. `crates/rimz/src/store/message/codec.rs::cached_messages` is for nontransactional projections only: it leaves out the live records of an unreadable queue, so queue writers read through `read_queue`. For history it is all-or-nothing, where one unreadable bucket among those the read opens clears the listed history while keeping live queue records. Retention is the conversation transcript's ([transcript.md](./transcript.md)).

History is audit, so an append failure warns and leaves the queue transition standing. This order matters with mixed binaries: if a history file an older binary cannot parse could fail the transaction, the queue would keep a record its caller believes settled, and the next sweep would deliver it again. A crash between the queue rewrite and the appends costs the terminal text and its audit event, never queue state.

The parked resume monitor reads one id through `crates/rimz/src/store/message.rs::read_status`, under the workspace lock, across the live queue and all retained history. It does not use the newest-records history view, because an older `Delivered` follow-up must keep the reopen hold and not look missing.

Some transitions rewrite the queue silently, with no event: a claim, a retryable pre-send failure returning a claim to `Queued`, a reconciliation hold, a sweep that only moves `retry_after` and its blocker, the `announced_at` and `queued_notice_at` stamps, and premise retirement at the interrupt key. An explicit claim release, typing hold, or change to a typing hold's replay does write `message.queued`.

**`message.*` events never carry message text**, which is why `message list` merges three sources: live records, history records with text, and terminal rows known only from events.

### Mixed binaries

A room can be shared by binaries of different versions, and these changes have a compatibility edge:

- `Expired` is a status an older binary cannot decode. Once an expired record is in `audit/messages/`, older binaries fail the history reads behind `message list`, `message show`, `message requeue`, and `send_compact`'s settled lookup. The terminal commit removes the record from the live queue, so older queue transactions never meet the status. Event-log readers keep unknown methods through their catch-all.
- `queued_notice_at` is dropped by an older binary that rewrites the queue, so a later sweep by a newer binary can send a second still-queued notice.
- `announced_at` is dropped by an older binary that rewrites the queue, so a wait a newer binary starts after the stop announces the same prompt again.
- `about_run` is dropped by an older binary that rewrites the queue, so a linked notice can then deliver even after its child run has ended.
- `idle_since` is dropped by an older binary that rewrites the queue, so an idle compaction can then deliver after the agent has taken a turn.
- Harness notice strings a binary does not know survive its queue rewrites as `HarnessNotice::Other`.
- `reply_wait` and `reply_wait_lease`, which an older binary's `rimz message --wait` writes, decode and are dropped. A newer binary sends such a record's agent sender the ordinary undelivered and still-queued notices, and its queue rewrite removes both keys, so the older wait's cycle detection stops seeing that record.
- `reply_wanted` is dropped by an older binary that rewrites the queue, so a later delivery prints the header without the mark. A receiver whose turn-start hook runs an older binary cannot parse a marked `From:` line: the delivery stays unconfirmed and is resent like any unacknowledged prompt, and its transcript section is attributed to the user.
- The person's own prompts carry no header. An older binary pasted them under a three-line user header, which a newer binary does not parse: a hook on a newer binary reads such a prompt as the person's text with the three header lines inside it (its transcript entry and `agents history` row carry them), and confirms the record by containment, the header counted as stray bytes, when the record was pasted alone, or first with no other user prompt in its batch. A bare prompt a newer binary pasted is not confirmed by a turn-start hook that runs an older binary, which looks for the header: the delivery stays `Sent` and is pasted again, up to the resend cap, like the `reply_wanted` case above.

## The inbox verbs

Flags and rendering are in [cli/message.md](../../reference/cli/message.md). Underneath:

- `message list` and `message show` merge the three sources above, and `show` renders the [ordered check](#the-ordered-check).
- `message edit` is the single operator compare-and-swap path for a queued record. It clears `retry_after` so the next sweep sees the change. Receiver, channel, card, and sender are not operator-editable: retargeting is cancel plus send.
- `message steer` and `message interrupt` push one queued record through now ([The delivery helper](#the-delivery-helper), [the interrupt key](#the-interrupt-key)).
- `message requeue` copies a terminal history record into a fresh `Queued` record with a new id and unmet conditions. The copy keeps `about_run`, so a run-linked notice is canceled again if its run is still ended, and a deadline stop also if its run holds no claimed stop rung ([the guard](#the-run-linked-notice-guard)). The copy of a result reminder is canceled too, because the run waits on the original's id. A terminal row known only from events cannot be requeued, because those events carry no text.
- `message cancel` settles named open records (`Queued` or `Claimed`). A `Sent` record is past canceling, since its text is in the pane. `message clear` cancels every open record for one card, or for the scoped lane without a target, system records hidden from the inbox included.

Two hidden helpers do the pipeline's background work, each spawned detached: `message deliver` and `message sweep`. A sweep given a workspace id opens that recorded room without recording it again, and the id wins over `--root`. Without an id it opens only an existing store, so a sweep never creates a room.

## Channels

A channel is the cooperation lane inside one room. It is the group the sidebar draws, the `#channel` suffix an address takes, and the `#channel` tab name for pinned lanes and restored teams on rebirth.

### Where a lane comes from

A fresh launch decides its lane once and stores it whole on the launch event (`LaunchParams.lane`) and the rollup row (`AgentState.lane`); `RIMZ_CHANNEL` states the lane's pin name (`crates/rimz/src/ids.rs::Lane::pin_name`), empty for the own lane of the project root or of a foreign checkout. [`decide`](../../../crates/rimz/src/harness/lanes.rs) classifies the target directory into its checkout (the deepest of the project root and a RimZ-owned worktree containing it, else a foreign checkout at its repository root, a `.git` directory holding `HEAD` or a `.git` file naming its `gitdir:`, unless that root is the user's `HOME` or contains it, both compared with links resolved; else the directory itself) and takes the first that applies:

1. A typed `--channel` the checkout owns (`root` at the root, the directory name in a RimZ worktree) is the checkout's own lane. The project directory's name is an ordinary name.
2. Any other typed `--channel` is a named lane at the checkout, after the namespace checks below.
3. A bare role joining a live cohort takes the caller's named lane, when that lane is at the target checkout.
4. A named team launched in place at the project root takes the named lane of the team's name, made lane-safe (`LaneName::dashed`). It passes the namespace checks a typed name does except flatness, before the launch writes anything: a managed worktree of that name refuses it, and so does a team named `root`. A bare role joining a cohort already running there matched rule 3 first, and relaunches decide nothing, so neither is refused by the cohort's own lane. An in-place team inside a worktree takes rule 6.
5. The calling agent's named lane, or a caller-less pane's pin (`RIMZ_CHANNEL` at `RIMZ_WORKTREE_PATH`), when it is at the target checkout. A pin that fails the namespace checks is ignored. Loop-task launches take no caller lane.
6. Otherwise the checkout's own lane, named `root` at the project root and the directory name elsewhere.

Restart, molt, fork, subagent resume, lane and team resume, team restore, and rebirth copy the row's lane and decide nothing. A cohort resume in which no resumed row holds a lane reads the cohort's lane name back at its checkout. A root registration carries the own lane of the checkout its hook reports (`crates/rimz/src/hook_drain/lifecycle/observe.rs::record_mapped_lifecycle_observation`) and reads no lane from `RIMZ_CHANNEL`, so a hook-only agent lands in its checkout's own lane, and a launched row keeps its launch's lane whatever directory or environment a later registration reports ([model.md](../agents/model.md)). A row recorded before lanes were stored has no lane, whatever `channel` stamp it holds: no lane selector matches it, and it is never read as trunk.

A hook's payload can name any directory the agent works in, at any depth; that moves the reported `worktree_path`, never a stored lane or a recorded checkout.

Lane equality scopes target resolution, rendered handles, pane overlays, `message list`, transcripts, and recovery. How the sidebar and `agents list` place a row, one with no lane included, is in [sidebar.md](../sidebar/sidebar.md). Branch names are display metadata on the worktree card and never define a lane.

### The shared namespace

No lane has a record of its own. Worktree lanes take their durable truth from the `rimz-worktree.json` marker ([worktrees.md](./worktrees.md)), and explicit, team, and directory lanes derive from the launch identity stamped on each agent. Worktrees still list without agents, but an empty explicit lane has nothing to list or restore, and a rebirth restores agent tabs only. `rimz gc` removes a leftover `records/channels.json`, and no code reads or writes that file.

Named lanes and the checkouts' own lanes share one namespace, and `crates/rimz/src/harness/lanes.rs` owns both halves of the rule:

- A typed `--channel NAME` that is not the target checkout's own name is refused for a malformed name, for a name a managed worktree owns, for `root` outside the project root, and for a name live agents hold as a named lane at another checkout (`decide`). The managed-worktree check is a Git read with no store access.
- `rimz worktree new NAME`, and a launch that would create an explicitly named worktree `NAME`, are refused while a live agent holds the named lane `NAME` anywhere but in that worktree's own directory (`admit_worktree_name`). A live holder is an agent row with no end stamp and liveness other than dead whose lane carries that name; a worktree's own lane carries none. An existing worktree is entered without this check, fresh replacement included. Resume, generated names, and default `pr-<N>` names are not checked. A new worktree named `root` is refused before any work (`crates/rimz/src/worktree.rs::admit_fresh_name`).

`crates/rimz/src/ids.rs::LaneName` accepts any non-empty text without `#` or whitespace, wider than the flat grammar a typed `--channel` takes (`LaneName::is_flat`), because records written by older binaries can hold wider names (decoded through `LaneName::dashed`) and a checkout's own lane takes its directory name, which may hold `.`.

### Addressing into a lane

The default channel a command resolves in, and its precedence, are [fleet.md § Resolving the channel](./fleet.md#resolving-the-channel). Two consequences belong to messaging. Bare `message clear` from an agent clears that agent's channel, even from the main checkout, because the agent uses its stored card channel when `RIMZ_CHANNEL` is unset. A human shell in a bare directory room has no lane and reaches the whole room, and `message list` treats that as the root-lane inbox, which `--all` widens.

`--worktree` and `--channel` are separate launch intents. A worktree launch creates or reuses a Git checkout, subject to the [named-worktree entry check](../../reference/cli/agents.md#relaunch-into-a-named-worktree), and `message --create --worktree` naming another lane is such a launch. A named-channel launch creates no checkout and records only the lane. Inline `#design` and `--channel design` reconcile through the same target parser, so a mismatch fails before delivery.

## Timing knobs

The environment overrides exist for tests and diagnosis. They take milliseconds, except `RIMZ_MESSAGE_MAX_DELIVERY_ATTEMPTS`, which is a count.

| Override | Governs |
| --- | --- |
| `RIMZ_MESSAGE_SETTLE_MS` | Settle before the [delivery helper](#the-delivery-helper) re-checks |
| `RIMZ_MESSAGE_INTERVAL_MS` | Fan-out pacing, compact-then-prompt |
| `RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS` | [Typed commands](#commands-are-typed) |
| `RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS` | [The interrupt key](#the-interrupt-key)'s stop wait |
| `RIMZ_MESSAGE_DELIVERY_WINDOW_MS` | `Sent` prompt deadline, sweep back-off, provider-start bound (ten windows) |
| `RIMZ_MESSAGE_COMMAND_DELIVERY_WINDOW_MS` | `Sent` command deadline |
| `RIMZ_MESSAGE_COMMAND_VALIDITY_MS` | [Perishable commands](#compaction-commands) |
| `RIMZ_MESSAGE_REGISTER_TIMEOUT_MS` | [`register_by`](#a-resuming-recipient) |
| `RIMZ_MESSAGE_MAX_DELIVERY_ATTEMPTS` | Unconfirmed prompt requeues ([reconciliation](#reconciliation)) |
| `RIMZ_MESSAGE_QUEUED_NOTICE_IDLE_MS`, `RIMZ_MESSAGE_QUEUED_NOTICE_BUSY_MS` | The two still-queued [sender notices](#sender-notices) |

## Hazards

- **A draft untouched longer than the typing hold can still be joined to queued text.** The hold reads input clocks, never captured composer contents, and a failed input observation sends without holding.
- **Agent UIs can show dialogs no hook reports.** Delivery never captures the pane. A script that must inspect UI text captures before sending through the public `pane capture` primitive.
- **Multiplexer writes are best-effort.** A pane can vanish or reject input after the claim. The record stores the error and retries to the cap, unless the attempt has [no retry path](#terminal-states).
- **A pane write is not an acknowledgement.** Treat `Sent` as pending. Anything that assumes the agent read the text belongs after `Delivered`.

## See also

- [transcript.md](./transcript.md): the conversation log confirmed deliveries write, and asks and answers.
- [fleet.md § The address](./fleet.md#the-address): the address grammar dispatch resolves through.
- [loops.md § Waits](./loops.md#waits): the loop tasks that dispatch messages when a trigger fires.
- [subagents.md](./subagents.md): the digest producer behind the join guard, and the run enrollment the acknowledgment callback performs.
- [store.md](../store.md): the write classes and durability contract the queue follows.
