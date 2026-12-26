# The transcript and asks

> How RimZ records a conversation and reads it back: the durable transcript log, its entry kinds and their authors, the hook-side writers, the causal links between entries, the `rimz transcript` projection, and the ask records that turn a blocked agent's question into structured data. How text reaches a pane in the first place is [messaging.md](./messaging.md). For users, the commands are [cli/transcript.md](../../reference/cli/transcript.md) and [cli/asks.md](../../reference/cli/asks.md).

| Code | Owns |
| --- | --- |
| [`transcript.rs`](../../../crates/rimz/src/transcript.rs) | The log: `TranscriptEntry`, the read-side `EntryOrigin` projection, the write-side `SectionOrigin` mapping, bucket I/O, read windows, the legacy filter |
| [`store/message.rs`](../../../crates/rimz/src/store/message.rs) | `classify_submitted_prompt_with_pool`, which splits a submitted prompt into authored sections |
| [`hook_drain/lifecycle/transcript.rs`](../../../crates/rimz/src/hook_drain/lifecycle/transcript.rs) | The hook writers: conversation entries, native answers, turn errors |
| [`cli/transcript/`](../../../crates/rimz/src/cli/transcript) | The reader: scope (`scope.rs`), harness-turn hiding and thread assembly (`thread.rs`), rendering (`chat.rs`, `ask_card.rs`), follow mode (`follow.rs`) |
| [`agents/open_ask.rs`](../../../crates/rimz/src/agents/open_ask.rs) | Ask materialization: questions, ask-time context, and the answer route |
| [`cli/asks.rs`](../../../crates/rimz/src/cli/asks.rs), [`cli/answer.rs`](../../../crates/rimz/src/cli/answer.rs) | `rimz asks` and `rimz answer` |

## The log

The transcript is a RimZ-owned conversation log, separate from each provider's native session files. Ended agents, past channels, and their asks and answers stay readable after the native files rotate away. `transcript::append` writes one JSONL line under the workspace lock to a seven-day bucket at `audit/transcript/<bucket-start>.jsonl` in the workspace state directory; callers must not already hold the workspace lock. `crates/rimz/src/disk/buckets.rs::bucket_file_name` names each bucket by the UTC date that starts its epoch-aligned window (clamped to `jiff::Timestamp::MIN` when the aligned start precedes it), and the width is `disk::retention::TRANSCRIPT_FILE_DAYS`, which message history shares. The files are append-only. Slice readers (`read_all`, `read_since`, `read_between`) sort entries by the recorded `at`, so a bucket boundary carries no ordering meaning, and transcript views then order lines by arrival: delivery time, falling back to `at` (`ChatLine::arrived_at`). Newest-first early-exit scans (`latest_open_ask_at`, `latest_assistant`) walk buckets newest-first and each bucket's entries in reverse recorded `at` order.

[`gc.transcript_retention`](../../reference/cli/config.md#set-a-value) governs the transcript and message history together (`crates/rimz/src/store/gc/classes.rs::collect_transcript`). The default is `forever`. A positive duration expires whole files by mtime, so a bucket goes only after its last append ages out, and its entries can outlive the setting by up to seven days. The audit sweep's age rule and size cap skip both directories (`collect_audit`). A hard reset removes the buckets, and so does `rimz uninstall --state` or `--all`. A plain uninstall keeps them.

Routine reads use a 30-day floor, `transcript::recent_floor`. `read_since` selects overlapping buckets by file name before opening any and returns entries oldest-first, so the bucket overlapping the floor can hold entries up to seven days older than the floor; early-exit scans (`latest_open_ask_at`, `latest_assistant`) open selected buckets newest-first. An ask or answer in a bucket that ends before the floor takes no part in lookup or duplicate suppression.

| Reader | Window |
| --- | --- |
| `rimz transcript`, `rimz agents logs`, the transcript on `rimz agents show`, and the follow polls | 30 days. `--all` reads every bucket (`read_all`) and includes the prior-session archive |
| Channel discovery (`transcript::channels`, `workspaces_with_channel`) | 30 days. `workspaces_with_channel` is a best-effort inventory from transcript evidence only, skipping unreadable workspaces and logs |
| Open-ask lookup, ask materialization, answer deduplication, `rimz answer` confirmation | 30 days |
| `rimz agents wait`, for a turn's final message (`latest_assistant`) | Buckets from the turn's start |
| `rimz agents history`, for each turn's sender (`crates/rimz/src/agents/turns.rs::turn_openers`) | Buckets spanning `crates/rimz/src/agents/turns.rs::OPENER_LEAD` before the first turn's start through `crates/rimz/src/agents/turns.rs::OPENER_LAG` after the last turn's start |
| Workflow run and step views (`crates/rimz/src/cli/workflow_view/model.rs::RoomCache::transcript`) | Buckets from the earliest step `opened` timestamp (`read_since`), or every bucket (`read_all`) when no step has opened or a legacy step lacks `opened` |
| Raised attention, for the reply it quotes (`latest_assistant` in `crates/rimz/src/store/raised.rs::prepare_raise` and `observe`) | Buckets from the agent's last prompt (else its registration, else its turn start) when raised, and from the raise time when the ask opens |
| Hook redo and replay deduplication | Buckets from the ingress frame's timestamp |
| `rimz agents attribution` | Every bucket |

A windowed view that skipped older buckets says so. It sets `older_omitted` in non-follow JSON, or prints a faint stderr hint that names the `--all` command (`crates/rimz/src/cli/transcript/mod.rs::write_older_history_hint`), even when the selected scope is empty. The text view drops that hint when it prints the archive hint, which names the same command. The flag reports that the workspace has older files, not that the scope has older entries, since the skipped files are never opened.

Hook redo and replay deduplication read from the ingress frame's timestamp (`hook_drain::frame_timestamp`) instead of the floor. An earlier apply attempt stamped its entries at apply time, at or after ingress, so the buckets from the frame's timestamp hold them. A redo matches its earlier copy by entry kind and `ingress` key. This assumes the host clock does not step backward across a bucket boundary between ingress and apply.

`read_bucket` is the one decode point, and it drops legacy paste fragments (`is_legacy_paste_fragment`). A fragment is a `Prompt` with no `from` and no `message_id` whose whole trimmed text is one `<pasted_content id="X">` or `</pasted_content id="X">` tag line, written by RimZ 0.4.3 and earlier before the prompt sanitizer peeled Claude Code's paste envelope. The predicate is a frozen description of those historical fragments that never needs to grow, and it runs unconditionally on every entry read, so a human prompt whose entire text is one such tag line is dropped too. Matching a whole entry exactly is the only form safe to apply to text RimZ never normalized, and that loss is its accepted cost. A genuine prompt with a wrapper pair mid-text has several lines and never matches. The same decode reads the legacy `from: "you"` as `"user"`. No reader rewrites the files.

Three nearby reads use other sources. Supervised-run streaming tails the provider-native transcript through the adapter-owned source ([scripting.md § Output and input projections](./scripting.md#output-and-input-projections)). The context and spend gauges read the provider's own sources ([model.md § Enrichment](../agents/model.md#enrichment)). The message audit trail in the event log carries no text ([messaging.md § Storage and audit](./messaging.md#storage-and-audit)).

## Entry kinds

| Kind | Records | Human rendering |
| --- | --- | --- |
| `Prompt` | A human prompt, or a headerless system prompt or command with `from: "rimz"` | `user` chip for a human prompt. A system prompt or command renders with the `rimz` chip in one-agent views, and hides with the output of the turn it opens in channel and room views |
| `Message` | An inter-agent delivery or a launched child's brief, with the sender's handle as `from` | `@sender: @receiver, text` |
| `SubagentReport` | A fleet digest, agent report, team report, or workflow report, with the header's sender as `from` (`@rimz`, or `@<child>` on a legacy per-child report) | Renders with the `rimz` chip in one-agent views; hides with the output of the turn it opens in channel and room views |
| `Wait` | Any non-report harness notice, including restarted-child, stalled-child, queued, undelivered, and unknown `@rimz` notice headers | Renders with the `rimz` chip in one-agent views; hides with the output of the turn it opens in channel and room views |
| `Assistant` | A root turn's final assistant message | `@receiver: text` |
| `Ask` | A blocking question or plan approval with parsed questions, or a Codex async question | The agent's question |
| `Answer` | The effective answer: from the native prompt UI, from `rimz answer`, from the delayed `auto-approve` helper (stamped `from: "rimz"`), or the first direct human prompt submitted while a question is open | `user` to the agent, folded into its ask card. An auto-approved answer renders with the `rimz` chip in one-agent views and hides in channel and room views. An orphan uses its recorded question as an answer card, or a plain body when no question text was recorded |
| `Error` | A hook-decoded provider turn error newly merged into `AgentContext.turn_error` | `@receiver: error text`, styled as an error |

`rimz transcript --json` includes every hidden entry. `crates/rimz/src/transcript.rs::TranscriptEntry::origin` is the single read-side origin decision for every transcript consumer. It derives `EntryOrigin` from the entry kind and `from` with no stored origin field so the human is what remains once neither the entry kind nor a sender handle accounts for the entry, ensuring RimZ-introduced text never reads as the user's for lack of a sender. For `rimz agents history`, `crates/rimz/src/agents/turns.rs::turn_openers` pairs each provider turn with the entry that opened it so `TranscriptEntry::origin` can supply a headerless turn's sender: the pair needs the same agent, the turn's first-section text after the hook's prompt sanitizing equal to one entry or to the in-order run of entries one submission wrote for a pasted batch (whitespace aside), and an entry within `crates/rimz/src/agents/turns.rs::OPENER_LEAD` before the turn's start through `crates/rimz/src/agents/turns.rs::OPENER_LAG` after it. `OPENER_LEAD` allows for the hook and the provider stamping one moment from two clocks, and `OPENER_LAG` leaves headroom for a late Antigravity lifecycle frame. Turns take their entries in time order, each entry once. A turn's text holds only the first section of a pasted batch, so taking any entry of a submission takes the rest of that submission too, and a batch is labeled by its first member.

Human answers record `from: "user"`, auto-approved answers record `from: "rimz"` (`HARNESS_FROM`, written by `crates/rimz/src/launcher/answer.rs::record_answer_if_missing`, `crates/rimz/src/agents/hook_types.rs::HookOutput::native_answer_entry`, and `crates/rimz/src/agents/observation.rs::AgentLifecycleObservation::ask_queue_transcript_entries`), and typed human prompts carry no `from`. Callers read `TranscriptEntry::origin()` directly, and conversation counts count only human-origin prompts as input from the user. Every human-origin entry renders as the `user` chip, and every harness-origin entry renders in human views as the `rimz` chip (`crates/rimz/src/cli/transcript/chat.rs::human_sender`) while keeping its stored `from` in JSON. Stage lines take their origin from the flip's author instead: a flip by `user` is human, and any other author is an agent.

## Writing entries

The write side has one classifier and one inverse. `classify_submitted_prompt_with_pool` gives each section of a submitted prompt a `SectionOrigin`, and `SectionOrigin::entry_kind_and_from` turns it into the entry kind and `from` that `TranscriptEntry::origin` reads back. A round-trip unit test pins that only a human section reads back as the user. Human is the residue: text becomes the user's only when no header, record, or run accounts for it, so RimZ-introduced text never reads as the user's for lack of a sender.

### Order in the turn-start hook

The receiver's turn-start hook (`hook_drain/lifecycle/mod.rs`) runs these steps in order:

1. Record the lifecycle event and fold it into the snapshot, inside the hook transaction.
2. Resolve the turn's run: the supervised run named in the environment (`harness::launch::ENV_RUN_ID`), else the row's open peer or team run (`session_run_id`).
3. Read this card's in-flight records through `Store::list_messages`, then confirm delivery. In-flight means `Sent` or `awaiting_late_ack()`, wider than the queued-only pending list.
4. Resolve the run again when step 2 found none, so a turn that the delivery just claimed is seen.
5. Classify the submitted sections once, against the confirmed and in-flight records.
6. Record spend user input, then write the transcript entries (`record_conversation`).

The fold in step 1 runs before any record is read, so it uses the record-less classifier (`prompt_is_harness_delivered`). A headerless system prompt can therefore restart `user_turn_started_at`. Spend and transcript consume the same record-aware sections after confirmation. `crates/rimz/src/store/message.rs::human_opened_turn` decides whether the human opened the turn, and spend records user input only when it says so and the turn carries no run (step 2 or 4). It answers false for any signal other than `TurnStarted`, a provider-native child's observation, a supervised turn, and a task-notification turn (checked on the raw hook payload because sanitized prompt text drops task notifications). Otherwise it needs one human section whose record, if any, passes `is_user_input()`, which excludes automated and `Resume`-gated records. A turn with no readable prompt text counts when nothing was confirmed or a confirmed record passes `is_user_input()`. Classification changes no message status: `TurnStarted` confirms only prompts, and `Compaction` only commands.

Step 6 also appends one [session-effort](../agents/spending.md#session-effort-ledger) record per written entry that counts as conversation: `FromUser` for a human-origin `Prompt` and `FromAgent` for a `Message`.

### Section classification

A batched delivery splits at each blank line that is followed by a recognized header type (`split_batched_prompt`), so each section becomes its own entry. An unknown notice type also requires the next line to be exactly `From: @rimz`. When the confirmed records align with the paste (`align_submitted_prompt`), the record boundaries win over the split. Each section then parses the [message header](./messaging.md#the-message-header) once.

| Header `Type` | Entry |
| --- | --- |
| `AGENT_MESSAGE` | `Message`, with the header's sender as `from` |
| `AGENT_REPORT`, `TEAM_REPORT`, `WORKFLOW_REPORT`, or `SUBAGENT_REPORT` | `SubagentReport`, with the header's sender as `from` |
| Any other harness notice, including an unknown `@rimz` type | `Wait`, with the header's sender as `from` |
| No recognized header, and a confirmed or in-flight record accounts for it | The record sender's origin: human is `Prompt` without `from`, agent is `Message` from its handle, a child or report is `SubagentReport`, any other harness notice is `Wait`, system is `Prompt` with `from: "rimz"` |
| No recognized header, and nothing accounts for it | Human `Prompt`, subject to the cases below |

A header's origin wins over a matched record's sender. An unaligned section matches a confirmed record by exact body text, in order. A section with no header can also match an in-flight record, but only one that ships headerless (the user's or a system prompt, or any command) with the same trimmed text, and each record matches once. A system `/compact` is therefore harness-authored even before its compaction acknowledgement, while an operator's command keeps that operator's human or agent origin.

Three cases change the mapping:

- When this turn start, or a completed compaction that carries a prompt, cleared the agent's waiting state and the transcript holds its unanswered `Ask` (`transcript::latest_open_ask`), the first direct human `Prompt` section becomes that ask's id-stamped `Answer`, unless `records/auto-approve.json` holds a sent claim for that ask id (`crates/rimz/src/store/auto_approve.rs::is_sent`). An attributed queue record never answers a question. A question that wrote no `Ask` entry gets no fallback answer. When an `Answer` with that id is already on record (`rimz answer`, the `auto-approve` helper, or a native hook got there first), the section is written as the human `Prompt` it was. Immediately before sending the first once-allow keystroke (under the pane write lock, after every check passes), the `auto-approve` helper persists `keys_sent: true` while keeping `provisional: true` (`crates/rimz/src/store/auto_approve.rs::mark_sent`) so both the helper's `deliver_native_answer` write and any racing native-answer hook (`crates/rimz/src/hook_drain/lifecycle/transcript.rs::record_native_answer`, which reads `AgentLifecycleReceipt.cleared_ask_id` across hook replay and checks `is_sent`) stamp `from: "rimz"` (`HARNESS_FROM`), then immediately re-samples `crates/rimz/src/launcher/answer.rs::check_pane_hold` under the same lock, treating only the first sample's live viewer set as accounted. If that re-sample returns `PaneHoldReason::Restart { at, viewers }` (recent input from a placed or unplaced viewer, a fresh focus anchor, or an arrival or leave since the first sample, resolved to the latest instant) while the pane write lock is still held, `crates/rimz/src/store/auto_approve.rs::release` (`Some(AutoApproveRestart { at, viewers })`) drops the provisional claim (clearing `keys_sent`) and records the restart floor (and live viewer set on a viewer-change hold) under the pane write lock without pressing; if it detects unreadable client views (`PaneHoldReason::FocusUnreadable`), `release` (`None`) drops the provisional claim under the pane write lock without pressing; once keystrokes are attempted, `deliver_native_answer` waits for confirmation and writes the confirmed `HARNESS_FROM` answer, then `settle` (`keys_sent: sent_any`) settles the claim with `provisional: false` (clearing `keys_sent` back to `false` when the first keystroke fails with nothing typed so the user's later answer stays `HUMAN_FROM`).
- A record-less human section that matches the turn's run prompt takes the run's origin ([run launch prompts](#run-launch-prompts)).
- Text around a confirmed headered batch becomes separate direct-input `Prompt` entries ([messaging.md § Confirmation and retry](./messaging.md#confirmation-and-retry)).

### Run launch prompts

A record-less human section on a turn with a run can be that run's launch prompt. The writer loads the run once per turn and compares the section with `RunRecord.prompt`, after `agents::peel_rimz_blocks` removes registered RimZ wrappers from both sides. `RunRecord::prompt_origin` decides the origin:

| Run | Origin | Entry |
| --- | --- | --- |
| Subagent, peer, or team run | `Parent` | `Message` from the parent's or launcher's handle. An unresolved launcher gives a harness `Prompt` with `from: "rimz"`, never the user |
| Any other run with a `loop_task` or a `loop_fire` | `Harness` | `Prompt` with `from: "rimz"` |
| Any other run with a `reader`: an agent's `-p` launch, an `agent` call with `stay: false` among them | `Parent` | `Message` from the launcher's handle, as a subagent's |
| Any other run | `Human` | Human `Prompt` |

A retry carries the same `subagent`, `reader`, and `loop_task` fields, so it keeps its origin without loading `retry_of`. Text that does not match the run prompt follows ordinary classification.

Persistent peers and team seats carry no run id in their environment, so step 2 finds their open run from the row (`harness::run::open_peer_run`, `open_team_run`). An open run suppresses the human-input spend window, as a supervised run does. Once the run settles, later turns carry no run: even identical launch text is then human-authored and opens a spend window.

An agent-launched interactive peer gets its run before its prompted pane opens (`crates/rimz/src/launcher/mod.rs::prepare_peer_prompt`), so its launch prompt has launcher origin from the first hook. `rimz message --create` from an agent takes the same path. User launches and promptless or resumed launches create no launch-prompt run, and their launch text is the user's.

### Wrappers and sanitizing

RimZ composes its `SystemReminder` and `PreviousAttemptFailure` wrappers through one registry, `crates/rimz/src/agents/payload.rs::RimzBlock`, guarded by `xtask/src/invariants.rs::ensure_rimz_block_registry` so `RimzBlock::ALL` lists every variant and wrapper tags are spelled in no other non-test Rust file under `crates/rimz/src` or `xtask/src`. Adapters hand lifecycle prompts over only as `SanitizedPrompt` (`crates/rimz/src/agents/payload.rs::sanitize_user_prompt`). The sanitizer peels `<user_query>` envelopes (only when the prompt opens with `<user_query>`, keeping prompts that quote the tag intact, and dropping trailing text after `</user_query>` as appended harness noise), then unwraps balanced `<pasted_content id="X">` / `</pasted_content id="X">` standalone tag lines (`unwrap_paste_envelopes`: RimZ delivers queued prompts via bracketed paste, which Claude Code 2.1.278 wraps in that non-XML format with repeating ids across sequential pastes, so unwrapping keeps pasted text intact for transcripts, delivery confirmation, user-input spend ledgers, turn-start resets, and card tasks while leaving unmatched or inline tags untouched), then peels balanced registered RimZ blocks so run matching and recording see authored text (malformed block nesting returns the original trimmed text so a quoted tag is not rewritten). A prompt holding only a RimZ block yields no prompt. Both RimZ tags stay in `crates/rimz/src/agents/payload.rs::CONTROL_TAG_PREFIXES` as a backstop: `sanitize_user_prompt` rejects any cleaned text containing a prefix in `CONTROL_TAG_PREFIXES` (synthetic turns or malformed blocks), while `crates/rimz/src/agents/state.rs::usable_description` (`looks_like_control_text`) shares `CONTROL_TAG_PREFIXES` as a presentation backstop checking only `trim_start().starts_with(...)` so both guards share one tag list.

### Turn output

The turn's final assistant message (`HookOutput::final_message`) becomes an `Assistant` entry when `TurnEnded` carries one.

An `AwaitingInput` event with parsed questions writes an `Ask` entry: the ask id, the questions, and the agent's assistant text at ask time. Both the `Assistant` and the blocking `Ask` copy `turn_opened_by` into `reply_to` ([causality](#causality)).

A provider turn error becomes an `Error` entry when a hook decodes it (`HookOutput::turn_error`) and the merge into `AgentContext.turn_error` changes the record (`merge_turn_error_marker_and_transcript`). Replays write none. A statusline-only detection stays card enrichment, because the statusline path takes no workspace lock and writes no transcript.

`record_conversation` writes nothing for an observation that carries a provider-native parent (`AgentLifecycleObservation::parent_agent_id`), except the asks and answers of a Codex ask-queue edit. A pane-backed launched child is a full session and writes its own entries.

### What the origin guarantee covers

The guarantee covers recorded message and run origins, not raw keystrokes. `rimz pane send` carries no message record by design, and its caller is the author. One launch path falls outside it: an agent-launched peer whose adapter lacks native `turn_started` or `turn_ended` (`Capabilities::native_signals`, read by `harness::run::peer_can_report`) gets no launch-prompt run, so nothing accounts for its launch text and it is recorded as a human prompt.

## Causality

Three optional field groups link entries. Each defaults empty, so older JSONL lines decode unchanged.

`message_id` stamps an entry with its matched queue record. Confirmation returns every confirmed record in the submitted batch, and each section takes the record that [section classification](#section-classification) matched to it. A headerless in-flight match also supplies `message_id` and `reply_to`, even while the record remains `Sent`. Hand-typed prompts and unmatched text carry no `message_id`.

`enqueued_at` accompanies a matched `message_id` and copies the queue record's creation time, however long delivery took. The entry's `at` stays the record time, which for a message is delivery confirmation, so bucket placement is unchanged. The reader derives `ChatLine.at` from `enqueued_at` when it is present and exposes the record time as `delivered_at`. `ChatLine.at` is the stamp: it drives the header, `--json`, header grouping, and the flip window. A header also prints the delivery time when delivery lagged creation by 60 seconds or more (`DELIVERY_STAMP_SECS` in `crates/rimz/src/cli/transcript/chat.rs`). Order is arrival, `ChatLine::arrived_at` (`delivered_at`, else `at`), which for every log entry is the entry's own `at`. The sort and the live-cohort split key on arrival, so a line that waited sits where it landed. Nothing is backfilled from the message store, so entries written before the field keep their delivery stamp. A scheduled message is stamped with its creation time, with no floor at the scheduled moment, and sorts at its delivery. A requeue is a new record with its own creation time.

`reply_to` carries parent message ids. The loop that fills it runs through the agent context:

1. A turn start replaces `AgentContext.turn_opened_by` with every matched message id. An empty list clears the previous turn's value. A mid-turn prompt whose sections all have `Harness` origin leaves `turn_opened_by` intact; a mixed mid-turn report replaces it with only its non-harness section ids.
2. An agent-authored enqueue copies its sender row's `turn_opened_by` into the new record's `in_reply_to`, the row resolved as for sender notices ([messaging.md § Sender notices](./messaging.md#sender-notices)). A human sender, `--no-from`, a sender that resolves to no row, or missing context starts a new root.
3. The turn's final `Assistant` entry and any blocking `Ask` copy `turn_opened_by` into `reply_to`. A Codex async `Ask` carries none.

A requeued message keeps `in_reply_to`, so retried text keeps its causal position.

`parent_agent_id` and `parent_agent_kind` name the direct parent of a pane-backed launched child (`stamp_parent`). The reader folds `parent_agent_id` presence from any entry into the session identity, which keeps the child's conversation out of channel, `@all`, and parent-focused scopes after the live store row is gone. Targeting the child directly shows it.

## Reading it back

`rimz transcript` renders a channel or one agent as a threaded chat. `rimz agents logs` and the transcript on `rimz agents show` render the same view. `crates/rimz/src/cli/transcript/mod.rs::chat_view_with_mode` builds it in this order, and the sections below give each rule:

1. Read the buckets: the 30-day window, or every bucket under `--all`. Collect the `reply_to` ids of every `Ask`, for harness-turn hiding.
2. Drop [superseded asks](#superseded-asks).
3. Resolve the scope and keep the entries in it, then join the lane's [stage flips](#stage-lines).
4. Sort by arrival (`ChatLine::arrived_at`, see [causality](#causality)).
5. [Hide harness turns](#harness-turn-hiding) when `mode.hidden == Hidden::Skip && scope.focus_keys.is_none()`. One-agent views (`scope.focus_keys.is_some()`) and `--json` (`Hidden::Show`) keep every entry and skip this step.
6. Split off the [prior-session archive](#scope-and-the-current-life) at the live boundary.
7. At render: [assemble threads](#thread-assembly), [resolve answers](#answer-resolution), and [cut the tail](#tails-and-follow-mode).

### Scope and the current life

`crates/rimz/src/cli/transcript/scope.rs::resolve_scope` resolves a one-agent target through the live resolver first, then searches historical transcript identities within the requested channel (exact session ids ignore the channel). When no running agent matched in any channel (`TargetErr::NoMatch`, or `TargetErr::NoMatchInChannel` where every match across channels from `crates/rimz/src/address.rs::resolve_many` satisfies `crates/rimz/src/agents/state.rs::AgentState::session_over`, such as an ended launched child whose parent is still visible or a failed swap holder), no explicit `#channel` or `-w` was passed, and the inherited channel holds no historical match, it retries `matching_identities` across every channel: one match resolves with that identity's channel, and several refuse through the ambiguity arm. When any cross-channel match in the snapshot is still running, `TargetErr::NoMatchInChannel` keeps the live correction. Under `--follow`, a one-agent target resolves once and stays pinned through `crates/rimz/src/cli/transcript/scope.rs::PinnedAgent` ([tails and follow mode](#tails-and-follow-mode)), while channel and `@all` targets resolve on every poll.

The reader computes a current-life boundary: the earliest `registered_at` among the live agents in scope (`crates/rimz/src/cli/transcript/scope.rs::live_boundary`). For a channel view those are the channel's live root agents, and for an agent view they are the focused sessions, a child included. Entries that arrived before the boundary are the prior-session archive, so a message created earlier and delivered after the boundary stays in the live view. The archive is hidden by default, and `--all` renders it under a dated marker. A text view that shows its whole live part prints a stderr hint that counts the hidden entries and names the `--all` command, and `--json` reports the count as `archived_count`. When every selected entry predates the boundary, or no live agent is in scope, the whole view renders as archive. The buckets are never rewritten.

### Superseded asks

`crates/rimz/src/cli/transcript/scope.rs::dedup_asks` keeps, for each agent, only its newest `Ask` and every `Ask` that an `Answer` in the read closes by id. An unanswered ask that a newer one replaced leaves the view. It runs on the whole read, before scoping.

### Harness-turn hiding

Channel and room human views (`scope.focus_keys.is_none()`) drop harness turns as units before assembly (`crates/rimz/src/cli/transcript/thread.rs::hide_harness_turns`); one-agent views keep them and render every `EntryOrigin::Harness` entry with the `rimz` chip (`crates/rimz/src/cli/transcript/chat.rs::human_sender`). A turn's openers are the resolved `reply_to` parents of its output, or, when none were recorded, the session's latest preceding opener (skipping any harness-origin `Prompt` that carries a `message_id`, since turns such a prompt opened record that id on their output), which in an arrival-ordered view is the last one delivered before the output ran. An `Assistant` or `Error` entry whose openers are all harness entries hides with them. The exception is a turn that asked: when an `Ask` anywhere in the log, superseded ones included, shares one of those openers, the output stays, since that turn ends in a reply to the user's answer. `Ask` entries and agent-sent `Message` entries always stay. A kept output whose fallback opener was hidden is marked so that assembly roots it, instead of attaching it to an older visible opener.

### Thread assembly

The reader makes one pass in view order (`crates/rimz/src/cli/transcript/thread.rs::assemble_threads`). Prompts, messages, subagent reports, waits, and flips are ordered entries. Each joins its link target's thread only while that thread is current, otherwise it starts a thread at the margin, and each ordered entry makes its thread current. An ordered log entry targets its latest preceding eligible `reply_to` parent: the parent is not human-authored, and its sender is the entry's receiver, so a hand-off to a third agent starts a new exchange (`thread_edge`). Turn output (`Assistant`, `Ask`, `Error`) joins its latest preceding opener's thread. An `Answer` takes its ask's lane, block, and archive membership, without changing the current thread or the sender a flip attaches to. Missing or forward anchors leave entries at the margin. Two openers answered by one turn therefore stay separate, with the output under the later opener.

Threads emit in the order of their first entry, with members in view order. This keeps arrival order among ordered entries while late output sits under its opener. `--flat` skips assembly and renders arrival order.

### Answer resolution

One resolver links each answer to an earlier ask (`crates/rimz/src/cli/transcript/mod.rs::answer_asks`). An id-stamped answer links to the ask with that `AskId`, with no fallback when the id is unmatched. Only an id-less answer falls back to its agent's latest earlier unanswered ask. Resolution uses source order even after threading moves asks in display order. Placement, folding, archive selection, follow ticks, and tail counts share the resolver. A folded pair counts as one card, and an archive or tail cut keeps or drops both. A follow tick carrying an answer reprints its ask card.

### Stage lines

The reader joins the lane's `team.stage` flips (`harness::team_stage::stage_flips`) by time as flip lines. A flip targets the flipping agent's latest preceding line that is neither an answer nor another flip, within the five-minute grouping window (`crates/rimz/src/cli/transcript/chat.rs::GROUP_WINDOW_SECS`). It inherits that line's lane only when the line belongs to the current thread, and otherwise opens at the margin ([loops.md § Team signals](./loops.md#team-signals)).

### Tails and follow mode

The text view of `rimz transcript` keeps the last 20 cards by default (`DEFAULT_TAIL_ENTRIES`) and prints a faint `⋯ last N of M entries · -n 0 for all` hint when that cut drops any. The cut runs after any channel-view hiding, so in a one-agent view RimZ entries take tail slots. `--last N` (`-n`) sets the count, `-n 0` keeps everything, and `--json` keeps everything unless `--last` is given. The cut runs on display order, not arrival order (`crates/rimz/src/cli/transcript/thread.rs::keep_last_blocks`). It keeps the last N cards, counting an ask and its folded answer once, and widens the cut back to the head of the block it lands in, so a shown thread keeps the entry that opened it.

`--follow` (`crates/rimz/src/cli/transcript/follow.rs::follow`), shared with `rimz agents logs -f`, rebuilds the whole view through `crates/rimz/src/cli/transcript/mod.rs::chat_view_for_scope` from the 30-day window once a second, so one-agent follow views keep RimZ entries and channel or room follow views hide them. The rebuilt view is not append-only: an archive split can shrink it, a later entry can hide an earlier turn in channel and room views, and a late arrival can sort before the tail. Progress is therefore a set of fingerprints of printed entries (`FollowCursor`), and each poll prints the entries whose fingerprint is new. `rimz transcript` refuses `--follow` with `--all`. JSON follow prints one line per new entry.

A one-agent follow pins a launch (`crates/rimz/src/cli/transcript/scope.rs::PinnedAgent`) rather than a handle or a session: a handle pin would switch to a later namesake or fail cross-channel when a closed agent resumes in its own channel, and a session-only pin would drop the agent across a fresh restart or molt. Membership goes through `crates/rimz/src/agents/state.rs::launch_members` queried with the pinned kind-scoped launch keys alone (`crates/rimz/src/agents/state.rs::AgentState::launch_key`, read from `crates/rimz/src/store/mod.rs::Store::audit_rows` for a closed agent, or the focused session id itself when neither runtime nor retained rows hold it) so another kind sharing a session id text, or carrying a `launch_id` equal to a known-launch session's id, never joins while a cross-kind molt on one launch id does; place targets leave the pin empty and keep resolving on each poll. Each joined row's `launch_key` is absorbed into the pin because `crates/rimz/src/store/writer.rs::swap_identity` does not copy `prior_launch_ids`, so a picker-revived agent would otherwise drop on its next restart or molt. The first read runs the same expansion so a launch-mate already in the runtime snapshot (a live successor when the target named an ended session, a provider fork, or a `/clear` predecessor still live) does not dump its whole history as new entries on the second poll, while keeping the first view identical to a one-shot read whenever the runtime snapshot holds no other row of the resolved session's launch (the resolved session is its launch's only row in the runtime snapshot, or the runtime snapshot holds none, counting ended rows the runtime snapshot retains such as an ended launched child under a visible parent or a failed swap holder). Launch identity is the only link follow reads. A hand-started root's `/clear` successor inherits the root's session id as its `launch_id` when the store proves the same pane and agent process (`crates/rimz/src/store/snapshot/project.rs::inherit_launch_identity`), so follow stays with that agent across `/clear` through `launch_members` without a pane heuristic; a different process started later in the same pane, a successor whose predecessor is not retained on the same instance (for example after a mux rebirth or carryover prune; [Launch identity across conversations](../agents/instances.md#launch-identity-across-conversations)), or a provider-native subagent keeps no `launch_id` and does not join the pin. Focused sessions stay pinned with no "gone" detection, so pruned store rows or swept transcript buckets wait silently. `crates/rimz/src/cli/transcript/mod.rs::chat_view_for_scope` ends the follow with exit `1` when preparing runtime paths, reading the transcript, or reading the store snapshot (`crates/rimz/src/store/mod.rs::Store::snapshot_cached`) fails (plus `Store::audit_rows` on a closed agent's first read); a workspace record that disappears or stops parsing reads as no store (`crates/rimz/src/cli/mod.rs::open_existing_store_at`) and leaves a pinned follow waiting, and a failed stage-flip read (`crates/rimz/src/harness/team_stage.rs::stage_flips`) drops the flips from that poll. `crates/rimz/src/cli/transcript/scope.rs::sender_matches_focus` requires every matching channel identity of a sender handle (or the exact session identity across channels for a bare `@<session_id>`) to lie inside `focus_keys`, keeping peer-recorded sends and stage flips matched across a multi-session swap without admitting a namesake outside the pin.

## Asks and answers

An agent holding a permission prompt, diff review, plan approval, or blocking question reserves its pane input: [delivery check 15](./messaging.md#the-ordered-check) holds queued text, and [model.md § Waiting and asks](../agents/model.md#waiting-and-asks) owns the `is_awaiting_input` guard that decides whether the ask holds. The ask records described here turn that reservation into structured data a script can read and answer. Codex async questions join them without reserving anything.

### Recording an ask

A blocking hook gets an `ask_` id at ingestion (`crates/rimz/src/hook_drain/lifecycle/observe.rs::record_lifecycle_observation`), written onto the `AwaitingInput` signal. The reducer projects it to `AgentState.open_ask` and clears it on the same edges that clear `waiting_since`. An event recorded without an id replays as a waiting row with no structured ask. What else is recorded depends on the ask kind:

- A question or plan hook with parsed questions appends a transcript `Ask` entry with the same id ([turn output](#turn-output)).
- A question with no parsed questions, such as a Pi extension dialog, opens `open_ask` and writes no `Ask` entry.
- A permission hook keeps a short tool summary on `open_ask` and writes no `Ask` entry. The adapter's safe option is synthesized at read time from `HookCapability::answer_actions`.

A blocking ask closes in the transcript in one of two ways. An adapter that reports the native answer writes an `Answer` through `record_native_answer`: Claude's and Codex's `PostToolUse`, Codex's `UserPromptSubmit`, OpenCode's `permission_replied` and `question_replied`, and Pi's `tool_execution_end` for `ask_user_question`. The writer acts only while the agent counts as asking: this hook cleared its waiting state, the row `is_awaiting_input()`, or the transcript holds an unanswered `Ask`. It stamps the ask this hook cleared, else the row's open ask, else the newest `Ask` in the transcript even when closed, so a native answer that lands after `rimz answer` is deduplicated instead of written id-less. A replay writes nothing when no `Ask` id is found. Otherwise the next turn start classifies the first direct human prompt as the `Answer` ([section classification](#section-classification)), which closes the durable ask even when the provider emits no answer event. Every id-stamped answer goes through `transcript::append_answer_if_missing`, which checks and appends under one workspace lock, so a native hook racing `rimz answer` yields one record.

A Codex async question arrives as an `ask_queue` edit on an ordinary observation, not as a waiting signal. Ingestion gives each queued question an ask id, reusing the id of a listed question with the same native key, and maps each answered key to its listed id. The writer then appends one `Ask` entry per queued question, with empty text and no `reply_to`, and one id-stamped `Answer` per answered key. A replay writes no queued `Ask`. The fold keeps the list on `AgentState.queued_asks` ([model.md § Waiting and asks](../agents/model.md#waiting-and-asks)), and the Codex wire is in [adapter_codex.md § Asks and answers](../agents/adapter_codex.md#asks-and-answers).

### Reading an ask

[`AgentState::actionable_asks`](../../../crates/rimz/src/agents/state.rs) is the one list of open asks, in this order, tagged `blocking`, `async`, or `raised`: the blocking `open_ask` while the row `holds_open_turn()` and `is_awaiting_input()`, then every queued async question, then the raised ask while the row has not ended. `crates/rimz/src/agents/open_ask.rs::read_open_ask` materializes one entry for `rimz asks`, `rimz answer`, `rimz agents show`, the palette (`crates/rimz/src/cli/palette/mod.rs`), `auto_approve` (`crates/rimz/src/cli/agents_cmd/auto_approve.rs`), and `workflow_run` (`crates/rimz/src/store/workflow_run.rs`). A blocking or async `Question` or `PlanApproval` joins its transcript `Ask` entry and ask-time assistant text (`context`) by exact ask id, even behind newer entries. Without a matching entry, and always for `AskKind::Permission` and `AskKind::DiffReview`, the materializer synthesizes one question from `open.detail` (falling back to `open.kind.short_label()`) and the options on `HookCapability::answer_actions`. Raised questions materialize directly from their attached `RaisedAsk` record without consulting an adapter or transcript, and answering one dispatches a normal attributed prompt in place of native keys. Attention audit events are not transcript entries.

The materializer also computes `AskRoute` (`Shell`, `Pane`, or `AsyncPane`), routing async asks to `AsyncPane`, raised asks to `Shell`, and native asks to `Pane` when `HookCapability::answer_actions` does not support the kind or a permission/plan ask has no options. `rimz answer` refuses a pane-routed ask with exit 3 and a focus command before sending anything. For a `Shell`-routed native ask, `OpenAskDetail::pane_actions` carries `answers.pane_actions(open.kind)` (choices only the pane offers, such as Claude's deny and persistent grants on a permission); pane-routed, async, and raised asks carry `None`. `rimz asks show` prints it on an `in the pane:` footer line under the shell answer command only for a `Shell`-routed ask (`crates/rimz/src/cli/ask_commands.rs::AskCommands::show_footer`); a `Pane`-routed ask prints only the focus command.

### Answering

For a raised question, `rimz answer` validates the same selectors or text and re-reads the row, refusing with exit 2 when the raised ask was answered or replaced. It then dispatches the text as a normal `Boundary` message gated on `Done`, from the caller (`crates/rimz/src/cli/answer.rs::answer_raised`). Last, it withdraws only the answered ask id and audits `ask.closed` with cause `answered`. A dispatch failure leaves the ask open, and an ask that replaced it during dispatch stays, unaudited. No native keys, transcript answer entry, or native confirmation wait belongs to this path.

For a native ask, `rimz answer` constructs a typed `AnswerRequest` bound to the open ask (semantic permission or plan decision, or validated `QuestionAnswers` with ask-scoped `OptionRef` picks) and drives the prompt UI through `AgentDefinition::plan_answer` over `HookCapability::answer_actions`, which emits keys, typed text, and pastes and distinguishes `AnswerErr::Unsupported` from `AnswerErr::Invalid`. Claude, Codex, Pi, and Antigravity declare supported kinds, and the trait default leaves every kind unsupported. The key mapping for each lives on its adapter page: [Claude](../agents/adapter_claude.md#asks-and-answers), [Codex](../agents/adapter_codex.md#asks-and-answers), [Pi](../agents/adapter_pi.md#hooks-and-lifecycle), [Antigravity](../agents/adapter_antigravity.md#permission-asks-and-delayed-auto-approve). The command runs in this order:

1. Resolve the agent and its ask: an ask id selects that ask, and an address selects the agent's first actionable ask. A provider-native subagent's ask is answered through its parent's pane (`crates/rimz/src/cli/mod.rs::ask_pane_owner`). Refuse a pane-routed ask, then validate every reply against the questions and build the plan. Nothing touches the pane on a failure.
2. Open the owner's writer through `crates/rimz/src/launcher/agent_pane.rs::open_writer`: read the hosting lookup for the owner's launch, wake the pane it answers, take its [pane write lock](./messaging.md#writing-to-the-pane), and read again. The keys go only to a pane both reads answer and that holds the owner's own session (`AgentPane::holder`). An owner hosted nowhere ("has no live bound pane"), one that left the pane during the wake, another session in the pane, and a failed read each exit 2 with no key sent; a failed lock keeps its "sending answer to" error.
3. Re-read the rollup and require the ask id to be among the agent's actionable asks. This compare-and-swap stops a stale answer from reaching a newer prompt (exit 2, "was answered or replaced before any key was sent").
4. Send the plan's steps, paced like message segments (`message::send::Pacer`).
5. Poll every 100 ms, up to 30 seconds by default (`--wait`), until the ask leaves the actionable list or a transcript `Answer` with that id appears. On timeout the command exits 4 and says not to resend.
6. Append the structured `Answer` entry when the transcript does not already hold one for that id.

`--no-wait` skips steps 5 and 6, so the command never records an answer the agent did not acknowledge. The full exit-code table is in [cli/asks.md § Exit codes](../../reference/cli/asks.md#exit-codes).

## See also

- [messaging.md](./messaging.md): the delivery pipeline that writes the confirmed prompts this log records.
- [model.md § Waiting and asks](../agents/model.md#waiting-and-asks): when an agent counts as waiting, and the async question queue.
- [attribution.md](../agents/attribution.md): the PR footnote that counts human-origin prompts across the whole log.
- [cli/transcript.md](../../reference/cli/transcript.md) and [cli/asks.md](../../reference/cli/asks.md): the user-facing flags.
