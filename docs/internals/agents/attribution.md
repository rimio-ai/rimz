# Attribution

This page owns how RimZ credits effort to the agents that worked a lane: which records a report admits, how several sessions fold into one contributor, and where each figure comes from. The command surface, `rimz agents attribution`, is [agents.md](../../reference/cli/agents.md#attribution). The fold, the report, and the `LaneLifetimes` type are [`agents/attribution.rs`](../../../crates/rimz/src/agents/attribution.rs). Lane lifetimes are resolved from the filesystem by [`worktree::lane_lifetimes`](../../../crates/rimz/src/worktree.rs).

Attribution reads the audit rollup (`RuntimeScope::Audit`), so a teammate stays eligible after its pane exits and the runtime projection hides it from live cards. No multiplexer observation participates in correctness.

The seat fold has six consumers. Only the attribution report selects a lane and applies a branch. The others call `crates/rimz/src/agents/attribution.rs::slot_groups`, which applies no lane or branch filter.

| Consumer | Call site | What it takes from the fold |
| --- | --- | --- |
| `rimz agents attribution` | `cli/agents_cmd/attribution.rs` → `attribution::build` | the whole report |
| `rimz agents show` | `cli/agents_cmd/show.rs` → `slot_groups`, then `spending::slot_effort` | seat effort and active time. For a launched child, the fold runs over launched-child records alone and without their parents, so the figures cover that child's slot: its own continuations, and any other launched child with the same channel, kind, and role, launch cell, or explicit name. |
| `rimz agents list --json` | `cli/agents_cmd/list.rs` → `slot_groups` | seat active time |
| `rimz teams list`, `rimz teams show` | `crates/rimz/src/cli/teams/list.rs::live_instances` → `slot_groups` | member cost |
| the sidebar's finished-cohort receipt | `crates/rimz/src/sidebar/refresh/cohort_spend.rs::compute_cohort_effort` → `slot_groups` | cohort and seat totals |
| launch middleware `ctx.agents` | `crates/rimz/src/launcher/middleware.rs::LaunchFactReader::read_agents` → `slot_groups` | seat active time |

## Selecting records

A report runs three filters in order: lane selection, lifetime admission, and branch membership. Every consumer applies lifetime admission, and `crates/rimz/src/agents/attribution.rs::fold_seats` drops unbound swap reservations beside it.

### Lane selection

Lane selection picks root records, and launched children join through their durable parent link regardless of their own lane stamp. The CLI handler (`cli/agents_cmd/attribution.rs`) resolves a channel filter as `agents list` does: the `SCOPE` when given, else the caller's current channel unless `--all` is set. With a filter, it takes the roots `address::agent_in_lane` places in the lane the filter selects. Without one, it takes the roots whose lane path is the caller's checkout, or every root under `--all`. It sets provider-native subagents aside for the [subagent breakdown](#the-subagent-breakdown). The branch a report filters on also defaults from the selection, as the reference's `--branch` row describes.

### Lifetime admission

A lane lifetime decides which records still belong to their checkout. `worktree::lane_lifetimes` resolves one `LaneLifetimes` snapshot per report, keyed by each record's `crates/rimz/src/agents/state.rs::AgentState::lane_path` (its `lane.path()`, else its `checkout`, else its `worktree_path`):

| Checkout at that path | `LaneLifetime` | Admits |
| --- | --- | --- |
| does not exist | `Removed` | nothing |
| holds a [worktree marker](../harness/worktrees.md#the-one-rule-rimz-touches-only-what-it-marked) | `Since` | records registered at or after the marker's `created_at` |
| exists without a marker | `Unbounded` | everything |
| cannot be read | `Unreadable` | nothing. CLI handlers warn once per path on stderr (`render::warn_unreadable_lanes`), the sidebar logs the omission and publishes the remaining figures, and launch middleware (`crates/rimz/src/launcher/middleware.rs::LaunchFactReader::read_agents`) leaves those sessions out of the fold silently. |

A record with no lane path is always admitted, and `crates/rimz/src/agents/attribution.rs::LaneLifetimes::admits` fails closed for any stamped checkout path absent from the snapshot map. The snapshot is a required parameter of the fold, so no consumer can skip admission.

Admission judges each record alone, by its own lane path and its own `registered_at`, before the fold separates roots from launched children. An excluded parent is not revived by an admitted child, and an admitted child does not follow an excluded parent out. A record with no `registered_at` has no birth to compare, so a marked lane excludes it. The attribution handler sets provider-native subagents aside before the fold (`crates/rimz/src/cli/agents_cmd/attribution.rs::attribution`), so they reach its report only through an admitted parent. The other consumers pass them in (except `agents show` of a launched child, which folds launched children alone), and `fold_seats` admits and keys them by the root rules.

Exclusion rewrites and deletes nothing. The audit records, the event log, and provider transcripts all remain, and `agents show`, `agents list --json`, and launch middleware still report an excluded session's own figures when they hold its row, through the single-record fallback of `crates/rimz/src/sidebar/enrich/agents.rs::slot_records_for_agent`. `AttributionScope::since` publishes the lifetime boundary when the selected roots share one marked checkout (`LaneLifetimes::common_since`). It resolves from the selection, not from what survived admission, so a lane that admission emptied still names the timestamp that emptied it.

### Branch membership

Attribution alone filters by `AttributionScope.branch`, after lifetime admission and on roots only. A root qualifies when its `worktree_branches` set holds the branch, and launched children follow their admitted parent without a branch check. How the rollup accepts a branch into that set is [model.md](./model.md#the-rollup).

Figures stay whole-identity, so an identity observed on several branches reports its full effort under each. The rollup accumulates `worktree_branches` from the active event log, and rotation carries the set forward in the carryover row ([store.md](../store.md#rotation-and-carryover)). Rotated archives are never reread. A record that no event observed on a branch has an empty set and fails every branch filter.

## The seat fold

One contributor can span several session records. Compaction continuations, `/clear` conversations, and swaps (a molt or a restart) mint fresh session ids while the contributor keeps its seat, so the fold keys each record by `SlotKey`: its channel, its provider kind, and the first stable slot it carries, in this order:

1. Team and role (`Slot::Role`).
2. Launch group and ordinal (`Slot::Cohort`).
3. An explicit name (`Slot::Name`).
4. The launch id (`Slot::Launch`).
5. The pane id (`Slot::Pane`), for a record with no launch id.
6. The session id (`Slot::Session`), for a record with neither.

A record with a launch id takes the whole key of its launch's earliest session that passed admission and, in the attribution report, the branch filter, by `(epoch, registered_at)` in `crates/rimz/src/agents/attribution.rs::LaunchRoots::new` (a session with no `registered_at` sorts last in its epoch, and `last_activity`, then the session id, break ties), so one launch is one seat even when a swap moved it to another pane or provider, or `/clear` dropped its explicit name. Several launches still fold when they carry one role, launch cell, or explicit name. Two launches that share only a recycled pane id stay separate. A hand-started session's `/clear` successor (at epoch 0, same kind) and its swaps (at epoch 1 and later, any kind) both take that root session's id as their launch id ([instances.md](./instances.md#launch-identity-across-conversations), [Agents, sessions, and epochs](./instances.md#agents-sessions-and-epochs)), so they take that root session's key; at epoch 0 an equal id on another provider kind stays separate. Only a standing row (`crates/rimz/src/agents/state.rs::AgentState::stands`) qualifies as an unstamped launch root in `LaunchRoots::new`, so an unbound row sharing a resumed launch's id does not adopt that launch. A swap's reservation that has not bound its pane is excluded by `crates/rimz/src/agents/attribution.rs::is_unstood_swap` and joins no seat. A rebound record (`prior_launch_ids`) keys itself under its current `launch_id` alone in `LaunchRoots::new`.

Records of different launches with equal kind and slot in different channels stay separate seats. Within a seat, records sort by `registered_at`, then `last_activity`. The newest record (latest `last_activity`, ties broken by `registered_at`) supplies the member's identity, and its `model` and `effort` per field, from its joined context before its durable scalars. The member's `registered_at` is the earliest across the seat's own sessions, and its `last_activity` is the latest.

A pane-backed child joins the seat of the parent that launched it (`attribution::fold_seats`), and the child's own continuations fold into one child slot inside that seat. The parent must be among the admitted roots that passed the branch filter. When several of them answer to a child's parent id (`crates/rimz/src/agents/state.rs::AgentState::parent_is` also matches `prior_launch_ids`), `crates/rimz/src/agents/attribution.rs::parent_of` picks one for pane-backed and provider-native children alike: the session with that id, then a session whose current launch id it is, then one that held it before a resume. A child whose parent is not there, because the parent left the audit rollup or a filter excluded it, keeps its own slot under `Slot::Orphan`. Attribution drops an orphan slot, since it holds no parent identity, while `slot_groups` returns it to the other consumers as a group of its own.

A member's figures cover two different extents. Tokens, `cost_usd`, model rows, and active time are all-in: the seat plus every child it spawned. Asks, tool calls, compactions, and messages count the seat's own sessions only.

### The subagent breakdown

The breakdown groups a member's children by kind, merging provider-native and pane-backed children. A native child's kind comes from its `task`, and a launched child's from the `profile` of its newest continuation. `attribution::subagent_type` trims and lowercases the label, then keeps it only when it is non-empty, at most 24 characters, and free of whitespace and control characters. Any other label, or none, groups as `other` (`task: null` in JSON), which keeps multi-word task descriptions out of the report (known gap: the check judges shape alone, so a short one-word description shows as a kind).

Each native child id counts once: the rollup's subagent records under the seat's sessions, plus any child id the parent's transcripts carry without a record. Each launched child slot counts once, however many continuations it holds.

The breakdown is a share of the member's all-in figures and never adds to them. Native child spend comes from the parent session's spend transcripts ([spending.md](./spending.md#session-and-seat-folds)), and launched child spend from each child's own. Child transcript entries keep their child id through deduplication, so cost can group by kind without changing the member's total.

## Where the figures come from

Each figure keeps its source boundary.

| Figure | Source |
| --- | --- |
| identity, `registered_at`, `last_activity`, presence, `sessions`, tool calls, compactions | the audit rollup records of the seat's own sessions. Presence is `live` when any of them is not over (`AgentState::session_over`), and `sessions` counts them. |
| prompts from you, messages from teammates, asks and answered asks | RimZ's append-only conversation transcript (`transcript::read_all`), per session. Every `Message` entry recorded on a session counts as from a teammate. An ask is answered when an `Answer` entry carries its id. |
| messages to teammates | the `from` handle on teammates' received `Message` entries, matched by `crates/rimz/src/agents/attribution.rs::credit_sent_messages` first against any session id folded into a member's seat when `from` is a bare `@<session_id>` (across channels), and otherwise against each member's `petname::sender_handle` (role, name, kind) and channel, never the displayed list handle. A `#channel` suffix on `from` overrides the entry's own channel (using the lane's routing name, `root` for trunk), and `credit_sent_messages` credits the matching member registered last at or before the entry, with ties broken by [member order](#membership). A member with no `registered_at` takes the credit only when no dated one qualifies. When every matching member registered after the send, nobody is credited. Best-effort. |
| tokens, cost, model rows | each session's spend transcripts, parsed once by its adapter and priced through the shared price book (`spending::slot_effort_breakdown`) |
| member active seconds | per-session active-time sidecars, projected by `store::active_time::display_secs_for_keys` under the silence grace `agents.attention.active_grace_secs` and summed across the seat and its launched children by `attribution::seat_active_secs` ([model.md](./model.md#activity-clocks)). A native child pulses its parent's record. |
| kind active seconds | the same sidecars, summed over every continuation of each launched child slot in the kind. Native children contribute no separate time, including in a kind that mixes both origins. |
| model `tokens_per_sec` | transcript `CachedEntry.timing` through `SlotEffort`: summed timed output over summed milliseconds per model, rounded. Report rows fold the raw counters over retained members, never member rates. |
| member `fast` | transcript `CachedEntry.fast` (wire key `f`) through `SlotEffortBreakdown.own_fast`: set when any counted turn of the seat's own sessions ran fast. Native and launched children never set it, and neither does the launch record. |
| kind `fast` | set when any counted turn of a child grouped into the kind ran fast |
| totals | `EffortTotals` per team group and for the whole report, summed over retained members. `wall_clock_secs` runs from the earliest member `registered_at` to the latest member `last_activity`, and is zero when no member has a `registered_at`. |

A prompt counts as from you when `TranscriptEntry::origin` reads it as human. System nudges carry a sender stamp and read as RimZ. A nudge recorded without the stamp, which older logs hold, reads as human and counts. The transcript reader drops legacy paste-fragment prompts ([transcript.md](../harness/transcript.md#the-log)), so they never count.

Model rows split the member's all-in tokens and cost by transcript model id, from the same deduplicated entries. A blank or missing id joins the unnamed row (`unknown` in the panel, `null` in JSON), and a row with no tokens and no cost is omitted. The pricing read itself is [spending.md](./spending.md#token-pricing).

A missing time, cost, or throughput reads `null`, never zero:

- `active_secs` is `null` when none of the records it sums has a retained sidecar. Runtime GC can remove a sidecar before the audit record or transcript disappears.
- `cost_usd` is `null` when no counted entry carries a finite positive price, so a transcript without pricing reads `null`, and so does a priced total of zero.

Report throughput is scoped to the retained members, not to the account-wide windows that stats use ([spending.md](./spending.md#response-timing)). Token splits and counters have no `null`: a missing transcript reads as a zero split, and a session absent from the conversation transcript counts zero.

## Membership

A folded seat stays in the report when it has a contribution (`crates/rimz/src/agents/attribution.rs::AttributionMember::has_contribution`), or when it opened a turn and the output is not Markdown (`--md` sets `require_contribution`).

A seat opened a turn when any of its records carries `turn_started_at`. That field is durable in the rollup, so a contributor stays eligible after GC removes its active-time sidecar, including on adapters whose transcripts supply no spend or named tools. A promptless launch has no `turn_started_at` until its first real turn, and a launch with a prompt stamps it at once. Which edges advance the boundary is [model.md](./model.md#edges). A completed compaction is a contribution in itself: it raises `compaction_count` even on a launch that never opened a turn, and that seat then appears in every output, Markdown included.

Retained members group by the team of their newest record: teams in name order, then one group for members with no team. Within a group, members order by launch ordinal, then first registration, then handle. Markdown rendering (`crates/rimz/src/cli/agents_cmd/attribution.rs::render_markdown`) folds each group's members by kind (`role`, else `config::display_profile_name(profile)`, else `provider`) and keeps the top five kinds globally, leaving the schema 10 JSON document and terminal panel per-member.

## See also

- [agents.md](../../reference/cli/agents.md#attribution): the `rimz agents attribution` command and its flags.
- [model.md](./model.md): the rollup attribution reads.
- [worktrees.md](../harness/worktrees.md): the marker whose `created_at` bounds a lane's lifetime.
- [spending.md](./spending.md): transcript spend and pricing.
