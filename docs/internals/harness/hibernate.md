# Agent hibernation

An agent has one state besides running: hibernating. Its provider process is stopped, a small process keeps its pane, and the provider's own saved conversation is what comes back. The guide says what a user sees ([agent hibernation](../../guide/configuration.md#agent-hibernation)); this page says why it is built this way and what a change must keep.

Three terms run through the page. The **wrapper** is the `rimz agents exec` process that hosts a provider in a pane. The **hold** is what the wrapper becomes while the agent sleeps. The **record** is `records/hibernation.json`, with one entry per sleeping session (`crates/rimz/src/store/hibernate.rs`).

## Why the provider is stopped

The alternative is to freeze an idle provider in a cgroup and page its memory out, which keeps its login and its in-memory approvals. It works only on Linux with a delegated cgroup, every signal and close has to thaw the process first, and what comes back can be older than the RimZ and the configuration around it. It also never replaces a real stop, so a frozen agent needs a second threshold and a second way up. Stopping the provider works the same on Linux and macOS and leaves one way up, which a restart shares.

The price is that a wake is a cold start. It needs a working login, takes seconds, and forgets what the provider kept only in memory, such as a permission granted for the session. That is why the default threshold is hours: `HibernateConfig::after` (`crates/rimz/src/config/agents.rs`) is the only timer, and an agent idle for less keeps its memory.

## The record is the one signal

A sleeping hold wakes when its entry is gone. Every wake from outside the pane is therefore a withdrawal, and the byte sent to the wrapper's control socket only saves the hold its next poll. The signal is this weak on purpose: it is the only one a hold from an older release understands, and holds keep running across installs.

- **The v1 wire names stay.** Older holds also read a file they cannot parse as "gone", so a format change would wake every sleeping agent on the machine at once. `WireCurrentEntry` keeps the old names and the fields old readers require, new fields are optional, and an older binary that rewrites the file may drop them, so losing one must never lose an agent. Tests in `store/hibernate.rs` pin both directions against a sample from the older release.
- **An unreadable record is not "gone".** `crates/rimz/src/cli/agents_cmd/exec/supervisor.rs::hold_loop_with` wakes on a readable record without its entry, and on an unreadable one only when it is nudged, since someone then asked for this pane.
- **Nothing rewrites an unreadable record.** `crates/rimz/src/store/hibernate.rs::update` refuses, because the write would drop every entry it could not read and wake those agents. A hold whose own entry could not be written keeps it, tries again on each poll, and does not take its absence for a wake.
- **The wake marker comes before the withdrawal.** `crates/rimz/src/harness/hibernate.rs::record_wake_pending` runs first, and a refused wake records its entry before it clears the marker, so one of the two stands for as long as the provider is down. They are two files, so a refusal can still land between a reader's two reads, and `read_rest_and_wake` reads the entry again when it finds neither. Closing a pane withdraws the entry too, so `mark_pane_closing` comes before that withdrawal and tells the hold not to start a provider.
- **A pane is ready when its provider is.** A wake whose conversation is gone starts a fresh session, and the launch's new row stands before the provider runs. The marker therefore names the launch beside the old session (`WakePending::launch`), and only a registered session of either counts as the start (`WakePending::started`), so the pane reads as waking and nothing types into it until then. A kind that reports no start on a resume is taken as ready one delivery window after its spawn instead.

`hibernate.lock` serializes a stop against a wake. A wake that cannot get it in time goes ahead without it, because a stuck holder must not keep a user out of an agent. One that comes from outside the pane (`crates/rimz/src/harness/hibernate/wake.rs::wake_workspace_unlocked`) then holds off automatic hibernation for the whole room for one threshold.

An entry whose wrapper is dead describes a pane nobody holds. `crates/rimz/src/harness/hibernate/wake.rs::reconcile_at` drops these when a live room is entered, and the wrapper of a resumed agent drops its own agent's (`crates/rimz/src/harness/hibernate/wake.rs::withdraw_dead_entries_at`), since one left standing holds back every message. A room that died is rebuilt first: [rebirth](./fleet.md#rebirth) reopens each recovered sleeper as a hold, starting no provider, and its reconcile spares exactly those entries.

## The hold and the wake

**Every failure returns to the hold.** Stopping the provider is the one step that cannot be undone. From then on, a wake that fails at any point ends in a hold again: same pane, same session, queued messages untouched. Because of this a refused wake is a state to show, never an agent to recover.

**The current binary does the whole wake.** On a wake the hold executes the target of `crates/rimz/src/reload.rs::wake_reexec_target` with its own request file, before it reads configuration, profiles, or the agent's row. That is the installed binary, or, for a wrapper that runs from a staged build, the build its room's record names. That image starts as a hold, then builds the launch with `crates/rimz/src/launcher/relaunch.rs::build_relaunch`. An agent asleep since an older release thus wakes on the current code and the current profile, and the hand-over between releases is one small file, `crates/rimz/src/harness/launch.rs::HibernateHoldRequest`. Keep it small: each release must take over panes that an older one left asleep.

An older release may still send:

- a `--hold-unloaded` argument from a wrapper that was running during the install
- an `ExecRequest` with `unload_wake` from a hold that prepared its own wake
- a hold request with `unloaded_at` or `frozen_at` in place of `since`
- a batch request from a sidebar that still asks for freezes, which `HibernateBatchRequest::take_file` drops without an error

**The launch comes from the store, not from the process that slept.** `build_relaunch` serves a wake and a restart alike: it replays the row's posture, login, and session, and starts a fresh session when the conversation is gone. A wrapper that remembered its own argv would bring back a profile the user has since edited.

A provider that exits with an error soon after a wake refused it. The agent has not ended. `crates/rimz/src/cli/agents_cmd/exec.rs::hold_after_refused_resume` then rests again and quotes the pane (`crates/rimz/src/cli/agents_cmd/exec/refusal.rs::describe`), since only the provider's own words tell the user what to fix.

## What wakes an agent

A key in the pane, focus, a message, an answer or pane input, and a restart wake an agent. `crates/rimz/src/harness/hibernate/wake.rs::WakeCause` names them, and `is_automatic` marks focus and a message, the two that a refused wake holds back.

- **Terminal reports are not keys.** A terminal writes to the pane without anyone typing: colour scheme changes, colour and cursor replies, focus and mouse reports. If any byte woke an agent, one theme change would wake every sleeping pane. `crates/rimz/src/cli/agents_cmd/exec/hold_input.rs::HoldInputClassifier` drops them, split reads included.
- **Focus waits for a dwell**, so passing through a tab wakes nothing. `wake_focused` needs the room's sidebar host, which sees the focus change. `rimz pane focus` and `rimz agents focus` wake the pane themselves, with no dwell.
- **RimZ's own upkeep never wakes one.** Idle compaction, cache pings, and budget parks go through `ensure_loaded_pane` or skip the row, because a stopped provider has nothing to compact, keep warm, or interrupt.
- **Messages wait for the provider, not for the pane.** `crates/rimz/src/message.rs::provider_start_pending` holds every delivery kind while the row projects a sleeping or waking agent. The row that the write path rereads (`crates/rimz/src/message/send.rs::row_under_lock`) has no such projection, so `crates/rimz/src/message/send.rs::LiveTarget::decide_now` reads the pane's state again. Dropping either check types into a pane with no provider.

### After a refused wake

`refuse_wake` alone counts refusals and sets the next time. `crates/rimz/src/harness/hibernate.rs::wake_is_due` applies that time to automatic causes only, so a key, an answer, pane input, and a restart always try at once.

Nothing schedules a retry. Whoever wants the agent asks again: the sidebar host while the pane has focus, the message sweep while a message waits. An agent nobody wants is not tried again, because an unattended login failure would otherwise start a provider in every sleeping pane for days. RimZ does not watch logins either, so a user who fixes one waits for the next gap or presses a key. `WAKE_RETRY_MAX` keeps that wait bounded.

The refusal is display only. The card, the rest screen, `rimz agents show`, and the message receipt give the reason and the next time from `wake_error` and `wake_retry`. The agent's status does not change, since that would also move its card, notify, and settle waits.

An automatic wake that works after a refusal is an assist (`crates/rimz/src/harness/assist_log.rs::Assist::WakeRecovery`), written once `wake_proved` holds: a provider that reports its start on a resume must have done so, and any other must have stayed up. A wake into a fresh session counts under the session that slept.

## Restart in place

`rimz agents restart` is a hibernation and a wake of the same pane, so a refused start costs nothing: the agent is asleep with everything it had. What a restart adds (another account, a continue, the run it carries) is a `crates/rimz/src/agents/state.rs::RestartOrder` on the entry, so a later wake, whoever starts it, still carries it out.

- **Every check runs before the stop** (`crates/rimz/src/cli/agents_cmd/restart.rs::restart_resolved`). After it there is no running agent to fall back to.
- **The hold carries the order out, not the command.** That lets an agent restart itself, although its command dies with its provider. On the host, `Restart::order` drains pending hook ingress before recording the restart, and the lifecycle hibernation fence admits queued hook ingress timestamped before `entry.since.min(order.ordered_at)` while still fencing post-order shutdown hooks. The command only watches (`crates/rimz/src/launcher/restart.rs::Restart::wait`), and puts the order back or starts the wake itself when an older wrapper or hold ignores it. A wake that starts the provider without the order has dropped it: the command puts it back once, and after a second drop gives the agent a replacement pane, as it does for an agent without a wrapper. A hold whose own wake code fails drops the order too. An older one clears its marker before it writes its entry back, so a marker that goes without a resume stamp proves no start until a second has passed.
- **An agent with no live wrapper** has nothing in its pane to become a hold. `Restart::replace_unwrapped` opens a pane that starts as a hold with the order, and closes the old pane only after that hold has bound. That hold marks its pane as waking and never writes the session's one entry, which a replaced hold that comes to rest a moment later would overwrite. Once it has attached it withdraws the old pane's entry and marks that pane as closing (`crates/rimz/src/harness/hibernate/wake.rs::take_over_rest`), so a hold asleep there does not take the missing entry for a wake.
- **Molt still replaces the pane.** It starts a different session on another profile or provider from the agent's own turn, and the old session must stay usable until the new one binds. A restart resumes the agent's own session, or replaces one whose conversation is already gone, so there is nothing to keep.

## When an agent may hibernate

`crates/rimz/src/harness/hibernate.rs::common_holds` decides from memory in the sidebar host. The detached helper then asks `crates/rimz/src/harness/hibernate/execute.rs::check_hibernate_holds`, which repeats it and adds what needs the process table and the store. The same function answers `rimz agents hibernate`, which skips only what the table marks automatic.

| Hold | What it protects |
| --- | --- |
| `Disabled` | The user's switch for manual and automatic hibernation alike. |
| `Ended`, `ProviderSubagent` | A row with no process of its own. |
| `AwaitingInput`, `BudgetPark`, `Compacting`, `Busy` | Work that lives only in the running provider. `Busy` also covers a resting row lifted by a request with no recorded turn ([displayed status](../agents/model.md#displayed-status)); the lift is off while the agent hibernates, or it would read as working asleep. |
| `Clock` (automatic) | An agent that rested too recently. The clock starts at the latest of `turn_ended_at`, `last_activity`, and the last unstopped rest, leaving out a rest that only a keepalive ping reached (`crates/rimz/src/harness/idle_stop.rs::rested_since`). |
| `WakeClock` | A wake in progress, and the wake grace below, which is automatic only. |
| `Focused` | A pane someone is looking at. An unreadable client view counts as focused. |
| `RemoteControl` | A phone session, whose viewer RimZ cannot see. |
| `KeepWarm` | A prompt cache the user pays to keep. A stopped provider cannot be pinged. |
| `NoWrapper` | A pane that nothing would hold after the stop. |
| `ProvisionalSession`, `NotResumable`, `SessionPersistenceDisabled`, `ResumePreflight` | A conversation that could not come back. |
| `LaunchedChild`, `SupervisedRun` | A parent or a run that would take the stop for the end of the work. |
| `Owed`, `Message`, `OpenRun` | An agent that a wait, a message, or a run would wake at once. |
| `AlreadyHibernating` | The standing entry, with its order and its refusals. |

A hold that only a new wrapper or a new rest can clear is remembered (`crates/rimz/src/harness/hibernate/execute.rs::classify_hold`). Without that, each pass would start a helper for every idle agent that can never hibernate. Give a new hold its class there.

**The wake grace** keeps a woken agent from going straight back to sleep: every wake, a look included, holds the agent awake for one full threshold (`crates/rimz/src/harness/hibernate.rs::wake_stamp_holds`). A shorter grace after a look would stop the provider soon after the user leaves, which drops a half-typed draft and makes every glance one more resume that can be refused.

## Agents an older release froze

`crates/rimz/src/harness/hibernate/release_frozen.rs` releases agents that an older release left frozen or swapped out, and drops their entries. It runs on room entry, on `rimz reload`, and before any wake, close, hibernation, or restart that meets such an entry, since an older sidebar can call the new binary before a reload.

Once no supported upgrade starts from a release that froze, delete it whole, with its calls, `LegacyEntry` and `drop_legacy_entries` in `store/hibernate.rs`, the `has_legacy` half of `read_with_legacy` with the branches on it, and `WireBatchStage`. Keep that read's `None`, which is how the hold tells an unreadable record from an empty one. The v1 names in `WireCurrentEntry` serve holds, not frozen agents, and stay until no such hold can be running.

## Accepted gaps

- On Zellij, the mouse wheel over a focused sleeping pane wakes it. Zellij sends the wheel as arrow keys, and turning alternate scroll (mode 1007) off does not stop it.
- A provider that stays open when its session is missing never counts as refusing. Only an exit does.
- A kind with no conversation check (`crates/rimz/src/harness/resume_preflight.rs::resume_session_present`) cannot be refused before the stop, so a lost conversation shows only at the wake.
- The key that wakes an agent counts as typing in its pane, and so does the rest of a sentence, which can reach the provider without its first letters. A waiting message lands once `harness.typing_hold` ends.
- A done card turns idle once a wake is tried, refused or not, because the wake is recorded as a resume.
- An agent that an older release's room host launched runs from that release's staged build and wakes on it, not on the installed one. A restart moves it into a replacement pane on the current build.
- An older wrapper drops a restart order. An agent that restarts itself under one stays asleep until its next wake, since no command is left to put the order back.
- Going back to a release that does not know `--hibernate-hold` closes the panes of the agents asleep at that moment: it rejects the argument, so a key, a message, or a look ends the hold with no visible error. An agent awake under a newer wrapper loses its pane the same way when the older release hibernates it. The conversations and queued messages survive, and `rimz agents resume` reopens the sessions in new panes.

## Live check

In a held tmux [sandbox room](../../contributing/sandbox-rooms.md#hold-a-room), with `ROOT`, `STATE`, and `rz` from [Run a command in the room](../../contributing/sandbox-rooms.md#run-a-command-in-the-room). Use `@reviewer#probe`. The opening `Build` message holds `@coder#probe`: at rest until it times out after about two minutes, and queued for as long as the agent works. `rz message cancel <id>` clears it while it is queued, with the id from `rz message list --system`, and refuses once it is sent.

1. Give the agent a session with a saved conversation, and look at another tab, since a focused pane never hibernates.

   ```sh
   PANE=%8   # the reviewer's pane id from the room card, without "tmux:"
   SID=$(cat /proc/sys/kernel/random/uuid)
   DIR="$ROOT/home/.claude/projects/$(printf %s "$ROOT/home/room-worktrees/probe" | tr -c 'A-Za-z0-9' '-')"
   mkdir -p "$DIR"
   echo '{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}' > "$DIR/$SID.jsonl"
   SESSION=$SID scripts/live-check/feed-claude-turn.sh "$ROOT" '@reviewer#probe' start
   rz pane focus tmux:%0
   ```

2. Hibernate it and wake it with a key. `show` reads `hibernating since`, and the last line of the log has `"trigger":"key"`.

   ```sh
   rz agents hibernate '@reviewer#probe'
   rz agents show '@reviewer#probe'
   target/debug/xtask sandbox in "$ROOT" -- tmux -S "$ROOT/runtime/rimz/tmux/server" send-keys -t "$PANE" x
   sleep 5
   tail -n 1 "$STATE/audit/hibernate.log.jsonl"
   ```

3. Make the provider refuse, and wake it with a message. The card leads with `!`, `show` quotes the provider, and the message stays queued.

   ```sh
   mv "$ROOT/home/bin/claude" "$ROOT/home/claude.good"
   printf '%s\n' '#!/bin/sh' '[ "$1" = "--resume" ] && { echo "Your login has expired."; exit 1; }' 'exec "$HOME/claude.good" "$@"' > "$ROOT/home/bin/claude"
   chmod +x "$ROOT/home/bin/claude"
   rz agents hibernate '@reviewer#probe'
   rz message '@reviewer#probe' 'live check'
   sleep 5
   rz agents show '@reviewer#probe'
   ```

4. Let the provider start again and touch nothing. The waiting message wakes the agent when the first gap ends, in the same pane, and `rz stats --assists` shows `Wake recovery: 1`.

   ```sh
   mv "$ROOT/home/claude.good" "$ROOT/home/bin/claude"
   sleep 75
   rz stats --assists
   ```

The stub never reads its terminal, so text a message typed is still unread there and wakes the next hibernation at once, with `"trigger":"key"` and a large `input_bytes`. The hold reads it on that wake, so the hibernation after it stays. For automatic hibernation, run `rz config set agents.hibernate.after 1m`.
