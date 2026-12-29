# The sidebar on screen

This page is the reference for what the sidebar draws: every line, glyph, bar, and notice, and every key it answers to. Use it to look up something you saw. To learn how to read the column and how it decides which agent needs you, start with [the sidebar guide](../guide/sidebar.md). To restyle any color, glyph, or animation shown here, see [theming](../guide/theme.md).

The frames are plain text in the default Unicode glyph set, laid out the way the renderer prints them. Names, counts, ages, and dollar figures are examples. On screen each mark also has a color from your palette, but shape carries the meaning, so the column reads the same under `NO_COLOR`.

## The whole frame

The sidebar stacks three zones and a footer. The [cockpit](#the-cockpit) at the top and the [provider dashboard](#the-provider-dashboard) and [footer](#bottom-chrome) at the bottom stay fixed. The [agent cards](#the-agent-cards) scroll between them.

```
 ⌘ query-engine                     ~/code/query-engine     ← workspace name and path

 ◎ 91                           ◇ 32M ↘ 28M ↗ 3M ◌ 472M     ← sessions in the spend window, their tokens
 ¤ 16 ⑃ 1                                       $420.00     ← live agents, open PRs, spend
 ──────────────────────────────────────────────────────
 ? 3   ! 0   ⏸︎ 0   ✓ 8                  ⢿ 3   ☾ 1   ○ 1     ← make-up line: units by status

▎⑂ feature ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ ⇡3  +127 -43  ⑃ main🮇    ← worktree header: lane, commits, diff, PR state
▌⢄ claude · Opus 4.8 · high · 200k                $1.27▐    ← status, handle, model, effort, window, cost
▌  store refactor                                      ▐    ← what the session is on
▌  ▣ ━━━━━━━━━━━━╺━╺─────────────────────── 38.2% ◔  7m▐    ← context meter and own quiet age
▌  ▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k                        ▐    ← selected card's tokens in the window
▌  ⧉ subagents (2) · ⧖ waits (3)      ✓ done (1)  $0.42▐    ← subagents and waits line: totals, open waits, done count, every child's cost
▌    ⠁ Explore · audit the trust hash                  ▐    ← running subagent
▌      ▤ 3k · Opus 4.8                               3m▐    ← its tokens, model, muted runtime
▌    ◷ timer · in 12m                             ◔ 18m▐    ← timer wait, time since it was armed
▌    ⣾ shell · Run the test suite                 ◔  4m▐    ← background shell
▌      cargo test                                      ▐    ← its command
▌    ⌁ signal · pr.merged                         ◔  5m▐    ← signal wait
▌    ▸ +1 done                                         ▐    ← done pile: earlier rounds and overflow, ten more per click
▎○ zsh                                                 🮇    ← process row

 ──────────────────────────────────────────────────────
 Claude v2.1.169 · Claude Max                      ⇅ rc     ← provider, version, plan, remote control

  ▐▛███▜▌  ◎ 53  ◇ 16M ↘ 13M ↗ 2M ◌ 198M        $188.88     ← provider sessions, tokens, spend
 ▝▜█████▛▘ 5h  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱▱ ↻  1h47m     ← 5-hour budget left, time to reset
   ▘▘ ▝▝   7d  ▰▰▰▰▰▰▰▰▰▰▰▰▰╱▰▰▰▰▰▰▱▱▱▱▱▱▱▱▱▱▱ ↻  5d22h     ← 7-day budget left, model sub-cap tick

  ── Total: ───────────────────────────────────────────     ← fleet store
  W: ◎ 420  ◇ 202.9M ↘ 175.1M ↗ 27.8M ◌  5.2B $3,888.88     ← last 7 local days, all providers
  M: ◎ 860  ◇ 420.0M ↘ 366.0M ↗ 54.0M ◌ 10.8B $8,666.66     ← last 30 local days

 ⇄ 210ms                                     ? for help     ← footer
```

The cockpit counts this room only: its project root and the worktrees grouped under it. The provider dashboard and the fleet store count every session on the account, in any project.

## Reading the glyphs

One glyph vocabulary runs through the whole sidebar. The tables group it by where a glyph appears and show the default Unicode set. `[theme.glyphs]` can switch to a Nerd Font set or override single glyphs without changing a meaning ([theming: glyphs](../guide/theme.md#glyphs)).

### Status glyphs

A status glyph leads every agent card and labels every bucket of the cockpit's make-up line.

A running or waiting card with async questions adds a yellow `?` line below its description: the oldest question, clipped to the card width, followed by `+N` for additional questions. This reuses the waiting glyph and color without changing the card's status glyph, attention ordering, or notifications. Answer it [in the Codex pane](../reference/cli/asks.md#questions-while-codex-works) with Shift+Left; `rimz answer` refuses async questions.

| glyph | status | meaning | needs you |
|-------|--------|---------|-----------|
| `?` | waiting | asked you something: a permission, a diff review, a plan approval, a question, a raised question over a resting card, a turn that sent no request to the model, or one of its current subagents is waiting on you | yes |
| `!` | failed | a manually raised alert, or the turn errored, died on a provider API error, ended on a refused tool call, went silent past the stall window (also a launched child whose first turn never started), or repeated one tool call 20 times, or rests on a model its provider refuses on that account (the description quotes the provider's sentence) | yes |
| `⏸︎` | paused | stopped mid-turn on a provider rate limit, overload, or dropped connection, or on Claude's auto-mode safety check returning no verdict, or one of the children it launched is; the description quotes the reason in italics while the provider recovers; a pause that can no longer resume, or one on a model the provider refuses on that account, becomes `!` | after recovery: prompt the parked agent to continue, or let [auto-continue](../guide/loops.md#auto-continue) do it (off by default) |
| `✓` | done | the turn finished cleanly | a look |
| `⢿` | working | running a turn, waiting on in-flight work, or running a background shell or script; active turns animate through braille frames (`⣾`, `⣽`, ...), while a resting turn uses the waiting head below | no |
| `☾` | sleeping | resting on a watch, a signal, or a timer, including through a child | no |
| `○` | idle | alive, nothing in flight | no |

`?` is always yellow, `!` always red, and `⏸︎` always blue, whatever the card's age. What each status means in an agent's life is [the agent lifecycle](../guide/sidebar.md#the-agent-lifecycle). The mux tab bar reuses `!`, `?`, `⏸︎`, `⢿`, and `✓` as a static suffix on the tab name ([the sidebar guide](../guide/sidebar.md#glance-jump-answer)). A suffix always draws in these compact Unicode shapes, even when the column runs a configured [glyph set](../guide/theme.md#glyphs). A tab RimZ named after its agents goes back to the shell's name once they all exit; a tab you named yourself keeps its name.

A Codex permission on a recorded Auto or Auto-approve launch stays Running during its first 60 seconds of automatic review. A rollout showing that the asking Code Mode cell finished closes the ask and keeps the card Running. Otherwise, if still open, it becomes `?` on the next refresh, with a fresh unread episode at the 60-second visibility instant rather than the hook time. Questions and plan approvals remain immediate ([Codex asks](../internals/agents/adapter_codex.md#asks-and-answers)).

On a process row, `!` means the process is stuck ([process rows](#process-rows)). On a [not-tracked row](#not-tracked-rows), `○` means RimZ reads nothing from that agent, not that the agent is idle.

A running agent can show a head in place of `⢿`. Whichever head it shows, it counts as working in the cockpit.

| glyph | head | meaning |
|-------|------|---------|
| `⠁` | thinking | the turn has not edited a file yet; a research turn that never edits stays here to the end |
| `▇` | compacting | condensing its context window |
| `⢄` | waiting on handed-off work | delegated to running children; their entries are listed under the card; also a turn that ended waiting on a shell, team, or peer agent, or a background shell or script; a waiting child replaces this head with `?`, and a launched child's provider park replaces it with `⏸︎`, or `!` once it can no longer resume |

Each head's frames, color, effect, and speed are configurable under [`[theme.animations]`](../guide/theme.md#animations). On a card, each head takes the card's emphasis like the status glyph it replaces.

### Card glyphs

| mark | meaning |
|------|---------|
| `▣ ━━━╺━───┤ 75.0%` | context meter: progress toward the effective auto-compaction ceiling when known, otherwise the share of the session's usable window in use with an open track; `▢` while nothing is in use, and dim `▢ ───────── –` (`value.unsupported`) when the adapter does not report live context usage |
| `┤` and `372k/1M` | effective auto-compaction ceiling (provider-native or RimZ-enforced): the wall and `372k` share dim violet, while the model capacity `/1M` recedes (Codex pairs its point with catalog capacity, such as `372k/872k`; OpenCode predicts its default point, such as `835k/1M`; Antigravity marks its RimZ-enforced line, such as `372k/1M`); the wall stays on idle and narrow cards even when the label drops |
| `↻ ─────────` / `↻ ━──────── 5.0%` (Nerd Font: ``) | compacted context awaiting its first real reading: a green glyph on an empty muted track without a size estimate, otherwise a flat estimate fill and percentage; a positive estimate below 0.1% reads `<0.1%` with a sliver; no stats line in either case |
| `▤ 76k` / `▤ –` | tokens in the context window (`▤ 0` while a reading is pending on an adapter that reports live context; dim `▤ –` with `value.unsupported` when the adapter does not report live context usage) |
| `◌` `◍` `↘` `↗` | cache-read, cache-write, fresh input, and output tokens. The cockpit, dashboard, and fleet store have no `◍` column, so their `↘` includes cache writes. |
| `◇` | total tokens: `↘` plus `↗`, with `◌` counted beside it and not in it |
| `97%` | session cache hit: green from 90%, yellow from 70%, red below |
| `↻ 2` | completed context compactions |
| `⟲ 5` | consecutive identical tool calls, shown from 3 through 19 |
| `◔ 8m` | an age, never a duration. The face rounds down to completed quarters (eighths with Nerd Font), with a minimum first face. Card and wait ages fill over an hour and stay full past it, never ringed. Child quiet fills over `stalled_after_secs` and keeps `◉` past that window; `◉` also leads the cache-expired line, not a card age. |
| `9m`, `2h` | plain muted runtime, frozen for finished children, and the inactive receipt's age, which carries no face; pipeline durations use two units from an hour up, such as `4h12m`. |
| `200k`, `1M` | the model's published context size, falling back to its usable window |
| `ϟ` (Nerd Font: ``) | fast mode, after the model on a card, after the effort on a subagent row (after the model when the row has no effort): bold amber, always still on child rows; on cards, still at rest and crackling only while running |
| `yolo` | launch permission tag on the card identity line from L1 in `alarm`, shown when the launch mode RimZ recorded for the agent runs as yolo (including `auto-approve` on kinds that run it as yolo); absent when RimZ recorded no mode (an agent started by hand, or [raw permission flags](../reference/agent-support.md#permission-modes) after `--`), and does not follow a mode switch made inside the agent; drops whole-word before handle, model, bolt, or cost |
| `after clear` | italic `muted` on the card description line before the successor session has an activity description, when its direct predecessor in the same pane ended with a provider-reported clear |
| `retrying #2 in 2s` / `retrying` | italic `muted` on the card description line while a running provider without a turn error is backing off to retry a request, showing the retry attempt and wait when reported |
| `↪` beside the model | tier routing passed over an earlier entry; `rimz agents show @<handle>` names the tier and every reason. The default mark is the same in both glyph sets (`card.tier_move`). |
| `❄︎` (Nerd Font: ``) | hibernating agent, one space after the handle on identity and stale lines (`card.hibernating`); steady `cool`, yields before the handle and identity-line message marks |
| `$1.27` | cost in dollars, two decimals |
| `⋯ bg` after the description | the turn finished while background work it started is still running; shown on cards and on nested subagent entries (on a child line, the description clips before the marker yields) |
| `↧ N` (Nerd Font: `󱃚 N`) | N open messages are due for this agent, from any sender; delivery can still be waiting on another gate |
| `✎` (Nerd Font: `󰏫`) | recent counted input would hold a message sent to this pane now |
| `C 34%` `M 512M` `⇅ 8M/s` | a working process row's CPU, resident memory, and I/O rate |
| `· not tracked` | a recognized agent pane whose reporting is known to be unavailable |
| `tip:` | how to enable reporting; the label drops below 32 pane columns |
| `…` on a not-tracked row | the label or fix has been shortened to fit |

Each token marker keeps one color everywhere: `◇` blue, `↘` deep red, `↗` cyan, `◌` green, `◍` violet.

### Worktree header glyphs

| mark | meaning |
|------|---------|
| `⑂ name` | a lane with a home checkout, named by its label; `· branch` follows when the checkout's branch differs from the label (muted after a worktree label, and on the root lane `root ·` is muted while the glyph and branch take header weight) |
| `↩ name` | a worktree group whose work has landed |
| `# name` | a channel stamped on a row written before lanes were stored, with no listed marker-backed checkout |
| `✓` `✕` `◌` beside the name | the trunk's HEAD-commit CI, or a branch's open or merged pull request's CI: passing, failing, running |
| `#91` | the branch's pull request |
| `#522→#530→#540,#541` | a same-repository PR stack, bottom first; comma-separated branches end the stack |
| `→` (`worktree.pr_stack`) | the next level of a PR stack |
| `⇡3 ⇣1` | commits ahead of and behind the trunk |
| `+127 -43` | lines added and removed against the trunk |
| `⟳` `✓` `✕` `⇉` `↯` `⑃` `≡` `⑂` before the trunk name | where the work stands; see [worktree headers](#worktree-headers) |
| `▸` | a collapsed inactive group |
| `▸` / `▾` (`worktree.inactive_closed` / `worktree.inactive_open`) | the inactive chip, closed / open; both glyph sets use these shapes |
| `+3 more` / `− less` | hidden idle rows; click to expand or collapse |

### Pipeline glyphs

Each declared stage gets one dot; `Done` has no separate slot. These roles live under `[theme.glyphs.<set>.pipeline]` independently of the clock and status glyphs.

| role | Unicode | Nerd Font | meaning |
|------|---------|-----------|---------|
| `passed` | `●` | `●` | before the current stage |
| `current` | `◉` | `◉` | current stage |
| `future` | `○` | `○` | after the current stage; in the `warn` tone when the run already reached it |
| `done` | `●` | `󰗠` (U+F05E0) | replaces the last dot at `Done` |
| `check_passed` | `◆` | `◆` | a reached check on a workflow rail, not used by team stages |
| `check_future` | `◇` | `◇` | an unreached check on a workflow rail, not used by team stages |

### Subagent and wait glyphs

| mark | meaning |
|------|---------|
| `⧉` | subagents: on the subagents and waits line, every retained child of the card, of any round |
| `⊘`, muted (dimmed on inert entries) | a finished provider-native subagent whose provider reported it cancelled |
| `⧖` | waits the agent has armed |
| `◷` | a timer wait |
| `⌁` | a signal wait, or an awaited agent whose run ended and is reporting or that has no card |
| working spinner, in violet | a running shell, a background shell, or a background script |
| `▸ +3 done` / `▸ +3 more` | the last line of an open subagents and waits section, holding current-round finished entries past ten, entries from earlier rounds, and finished booked launches; each activation lists ten more, newest finish first |
| `✓ done (N)` | dimmed, on the subagents and waits line whenever at least one finished entry exists, at the right end or left of the subagents' cost: how many finished entries the section holds |
| `▷` (Nerd Font: `󰃰`) | a booked launch: the `▷ booked (N)` half of the subagents and waits line (counting every booking on the card, finished included) and the stand-alone `▷ booked (N)` line of a resting card (unfinished bookings only), its mark in the violet of `⧉` and `⧖`, and each unfired or `starting` entry, muted |
| `▶` | an agent or team the card's agent launched: the `▶ launched (N)` half of the subagents and waits line (counting every launched entry on the card, of any round), its mark in the violet of `⧉` and `⧖`, and a `starting` entry, muted |
| `–` | a fired booked launch with nothing left alive, a closed launched solo without a `✓` or `!` verdict, or a closed launched team whose board did not reach `Done` |
| `⚠`, in the warning tone | a booked launch that needs a fix, with the loop's reason |

### Dashboard glyphs

| mark | meaning |
|------|---------|
| `▰▰▰▱▱` | budget bar: the filled part is the budget left, the quieter track the share spent; where pixels paint, one slanted bar in the same cells, its spent part a thinner solid strip ([budget bars](#budget-bars)) |
| `╱` | a model's own sub-cap, as a tick on its parent window's bar |
| `╎` | a tighter longer window's allowance, measured on this bar's scale |
| `5h` `7d` `mo` | an included budget window, labeled by its length (`mo` covers 28 to 31 days) |
| `cr`, `bld`, `dep` | a quota the provider or a plugin names |
| `$` | the organisation spend limit of a Claude apps gateway |
| `ex` | paid extra usage |
| `api` | an API-key, Claude Console, or unmetered platform-grant spend budget |
| `bal` | a provider's topped-up (normal) prepaid wallet balance in its native currency (separate from `api` spend) |
| `bns` | a provider's granted (bonus) prepaid wallet balance in its native currency, shown only when positive |
| `↻ 1h47m` | time until the window resets |
| `⟳ 2` in a block header, green | auto-redeem would spend a credit if the longest window ran dry now |
| `⟳ 2` in a block header, muted | auto-redeem would wait for the window's natural reset instead |
| `▬ 2` in a block header | banked reset credits that are yours to redeem ([`rimz accounts redeem`](../reference/cli/accounts.md#redeem)); nothing to do now |
| `▬ 2` in a block header, green glyph | the longest window is nearly spent and a credit will be worth redeeming when it runs out |
| `▬ 2` in a block header, green and bold | a window is dry, or the credit a redemption would spend expires within a day, and redeeming one credit now is worth it; the glyph breathes while an agent on that account is stopped on a limit |
| `· 23d` after the credit count | time until the nearest credit expires: muted from a week out, then coloured as it nears; absent when the credit has no expiry date |
| `∞` | no limit |
| `–` | the provider reports no figure for this slot |
| `⇅ rc` | remote control is on for this provider: green when its server is up, red when a configured server is down |
| `W:` `M:` | fleet totals for the last 7 and 30 local calendar days, including today |

### Cockpit and chrome glyphs

| mark | meaning |
|------|---------|
| `⌘ name` | the workspace |
| `◎ N` | sessions that ran in the spend window |
| `¤ N` | agents alive right now |
| `⑃ N` | open pull requests on the room's worktree groups, including groups kept by live workflows and stacked pull requests |
| `↑ 2 need you` / `↓ 2 need you` | the card that most needs you is above / below the view |
| `▌` ... `▐` | the selected card's left and right spines |
| `▏` inside an entry's indent | the selected child entry; held when the sidebar takes focus |
| muted subagent or launched headline | paneless reopenable child or closed reopenable launched solo: opens its pane on click; error labels keep their italic emphasis |
| dimmed subagent or launched entry | provider-native child, paneless child whose recorded session cannot resume, closed non-reopenable launched solo, or closed launched team: inert, click falls through to the parent card |
| muted in-flight reopen entry | paneless reopenable child or closed reopenable launched solo while `rimz agents resume` is opening its pane; ignores a second activation until the pane lands or the command finishes |
| `▎` ... `🮇` | the selection lane: every row of the group that holds the selection |
| `┄` | the dotted seal on the selected group's header |
| `┄ external ┄` | panes with no channel or known containing place |
| `─` | a section rule |
| `▐` / `▕` on the right edge | scrollbar thumb and track, drawn over the right spines while the cards scroll |
| `┤ Tab ├` | the active dashboard tab under `NO_COLOR` |
| `zᶻ idle`, `zᶻ away` | you are away from the terminal |
| `⇄ 210ms` | SSH link round-trip time |
| `↑ ▰▰▰▱▱▱ (⌃V cancel)` | a paste uploading from `rimz remote connect`, filled to the share received |
| `⧗ stall mem 34%` | machine resource pressure: time tasks spent stalled, not utilisation |
| `mem 6%↓` | a fading stall; its ten-second average has eased while the minute average remains high |
| `/ auth` | the text search, above the dashboard |
| `⚠` | a notice or alert |

`🮇` is from Unicode's Symbols for Legacy Computing block. A font without it may show a placeholder at the lane's right edge; nothing else depends on it.

## The cockpit

The cockpit is the top block. Its lines stay put as agents change status; the unread banner adds or removes a row. The make-up line is absent in an empty or process-only room.

```
 ⌘ query-engine                     ~/code/query-engine

 ◎ 12                           ◇ 88k ↘ 24k ↗ 64k ◌ 68k
 ¤ 6 ⑃ 1                                          $4.20
 ──────────────────────────────────────────────────────
 ? 2   ! 1   ⏸︎ 0   ✓ 0                  ⢿ 2   ☾ 0   ○ 1
 ↑ 2 need you
```

Lines 2 and 3 cover the spend window, `[sidebar] spend_window`: `"session"` (the default) starts at your first prompt after five idle hours, `"24h"` is the trailing 24 hours, and `"today"` starts at midnight ([configuration](../guide/configuration.md#sidebar-rendering)).

| line | shows |
|------|-------|
| 1 | `⌘` and the workspace name in green. The project path sits on the right with your home directory as `~`; when space runs out the path loses its left end behind `…`. |
| 2 | `◎` sessions that ran in this room during the spend window, and their tokens on the right: `◇` total, which is `↘` input including cache creation plus `↗` output, then `◌` cache-read beside it. When the full breakdown does not fit beside the sessions count, only `◇` total and `◌` cache-read show. |
| 3 | `¤` live agents, `⑃ N` open pull requests on the room's worktree branches when there are any, stacked pull requests included and each counted once, and the room's spend for the window on the right. |
| 4 | the make-up line: units by status. |
| 5 | the `↑ N need you` or `↓ N need you` banner, only while it applies. |

Before any spend arrives the token breakdown shows zeroes and the spend shows `$0.00`. When an agent's cost moves, the spend counts up to the new figure within 1.2 seconds. Spend that grew while you were on another tab shows its current figure when you arrive, without counting up. It never decreases inside one window and resets when the window rolls. How every figure is computed is [Token Insight](../guide/insight.md).

The spend scope uses the project root, listed worktree roots, and the configured worktree home, so cleaned-up checkouts still count. Grouping instead uses the deepest known place and follows no symlinks: a shell whose cwd resolves outside those places goes to `external`.

The `⑃ N` colour reads each worktree's own open pull request, since stacked pull requests without their own group carry no facts. The first matching rule wins: red when any CI fails or the merge queue removed a pull request, amber-orange when any conflicts with its base at its current head, yellow while any CI runs, green when every open pull request's CI passes, and blue otherwise.

With `NO_COLOR` the count has no hue, but a conflict still has its own header glyph. On a 16-colour terminal, amber-orange may share yellow's colour; the header glyph still distinguishes a conflict from running CI.

### The make-up line

The make-up line counts units: a team's members within one worktree group, or one solo agent. Process rows, including not-tracked rows, are no unit. The left cluster is `?` waiting, `!` failed, `⏸︎` paused, `✓` done; the right is `⢿` working, `☾` sleeping, `○` idle. Every bucket shows even at zero, including a room holding only landed results.

Any member can add `?`, `!`, or `⏸︎`. A staged board at `Done` gives `✓`, even without an owner. Otherwise a visible owner's displayed status decides `⢿`, `☾`, or `○` (an owner showing `✓` also gives `○` until the board reaches `Done`). Other members add attention only. Without a usable pipeline and owner, the team's calm bucket is working first, otherwise sleeping, idle, or done. A solo unit follows its row. The calm bucket counts beside attention only when it is `⢿`. Only `✓` excludes inactive groups. For example, a working team with idle teammates is `⢿ 1`, `○ 0`; a team with a waiting member and working owner is `? 1`, `⢿ 1`. The same team name in two worktree groups counts twice; cards in `external` count solo. `¤` still counts agents, so the buckets need not sum to it.

Picking a status shows every member of every unit that counts in that bucket. A filter chooses only which cards appear: shown cards keep their provider colour and selection opens only the selected card, exactly as without a filter. Selection keys (`j`/`k`, `g g`/`G`, pages, `H`/`M`/`L`, `J`/`K`) reach every shown card; clicks, `Enter`, and the `n`/`N` walk keep their usual behaviour within the shown roster. Changing the filter keeps a still-shown selection, without starting a browse pick; typing a search highlights its first visible row. Unread and needs-you lenses keep per-card membership; open-PR keeps per-group membership. Needs-you includes waiting and failed cards (including a parent whose current child waits and a parent lifted by a provider-native child's failure), but not paused cards or process rows. While active, a muted `needs-you: N` line below the make-up buckets counts matching cards across the room. Digits instead address room-wide birth slots, even when a filter hides the target.

Click a non-zero bucket or the `⑃` count to filter the cards to it; press `f u` to filter to unread cards. The filter applies in every tab of the room and stays on while you move between matching cards. The active filter is drawn as a filled chip, or in reverse video under `NO_COLOR`. To clear it, click it again, press its key again, press `F`, or pick another filter. It also clears when its count reaches zero. Work kept unfolded by a layout hold still counts; a pick supported only by that work clears when the hold ends. The filter keys are in [Keys and mouse](#keys-and-mouse).

At narrow widths the right-hand buckets clip from the idle end. A bucket without room for its full click target is not clickable; existing filter keys still work when their bucket is clipped.

### The unread banner

`↑ N need you` or `↓ N need you` counts units with at least one unread waiting or failed member. It appears when the card that most needs you, the oldest unread `?` or `!`, has scrolled out of view. The arrow points toward that card: up when above the painted view or hidden by the filter, down when below. During a wheel glide its visibility reflects where the cards will land, so it does not appear or disappear midway through the motion; its arrow follows the painted position. It is yellow for a waiting card and red for a failed one. Click it to reveal that card where it sits without changing selection, or scroll to the top if the filter hides it; press `n` to jump to the next card that needs you. It disappears when that card is on screen or nothing is waiting for you.

### An empty room

A room with no agents has no make-up line:

```
 ⌘ query-engine                     ~/code/query-engine

 ◎ 0                                    ◇ 0 ↘ 0 ↗ 0 ◌ 0
 ¤ 0                                              $0.00
 ──────────────────────────────────────────────────────
```

## The agent cards

The body holds one card per pane, grouped under the worktree the pane works in. When the cards outgrow the space they scroll between the cockpit and the dashboard, and a scrollbar shows on the right edge while the view moves, fading about a second after it stops (`[theme.display] scrollbar` pins or removes it). The selected card keeps its screen row while any line of it is visible; otherwise the topmost visible card holds the view. Cards above it growing, shrinking, expanding, collapsing, or re-sorting, and the unread banner appearing or disappearing, leave it in place. A card born above it is the one exception at the top of the list: a view resting at the top stays there, and the older cards move down by the new card's height. Previous selections stay open while the layout freeze is armed, even when there is room to collapse them. Only data or configuration changes with no room to absorb them still move the card at the top or bottom.

Selecting a card already on screen, even partially, scrolls nothing. Selecting an off-screen card with this sidebar's keys or mouse brings it into view with the least motion; a card taller than the view lands by its first line. Native tab switches, outside focus commands, and the initial focus on attach move the highlight without scrolling, unless the focus lands on a card born under it: a launch whose pane takes the focus within 2 seconds of its card appearing, or a launch in place of the focused shell. A new shell pane, or an agent exiting to its shell, is no such card, and the agent's own registration after its launch scrolls nothing again. A card born under the focus is shown whole beneath its group's header, with room for the four lines it draws once it starts working, by the least motion. When header and card do not fit, a card leading its group lands with the header on the top row; another shows alone at that height, or by its first line when even that does not fit. Until its first turn starts, the header keeps its row, and cards born above the new card push the new card down; scrolling, selecting another card, or that first turn ends the hold, and on the first turn the card is shown whole once more. A click into another tab places the card on the same row within that tab's card view. A toggle (`+K more`, a delegation header, or the `▸ +N done` line) preserves the viewport instead of pulling it toward the selection. Opening the inactive chip scrolls only far enough to show the first receipt it reveals; closing brings the chip back into view and clamps the offset to the remaining content. Unfolding an inactive group also brings the member it focuses into view with the least motion.

A mouse wheel tick glides the cards to their new position over about a tenth of a second without moving the selection; under load the glide drops frames rather than slowing down. The view then stays anchored to what it shows, without the unchanged selection pulling it back. Only the wheel and a born card's reveal glide, the reveal only when it moves at most one view height and not on a sidebar's first draw or on arrival at another tab: selection reveals, the unread-banner click, jumps, and corrections for changes above land in one frame. Those corrections alone do not wake the scrollbar; a born card's reveal does.

When a native switch or outside focus command leaves the focused card off-screen, a named edge marker appears after 500 ms on tmux or 300 ms on Zellij: `↓ <name>` below the view, or `↑ <name>` above it. It replaces an edge line without moving the cards. The unread banner takes priority over the up-marker; the down-marker can show alongside it. Click the marker to reveal the card with the least scrolling, without changing the selection. It disappears when the card comes into view or you select another card with the sidebar's own input.

Here the focused card sits below the view after a tab switch:

```
 ⑂ alpha
 ⣾ codex
   task-0
   ▢ ──────────────────────────  0.0%
 ⣾ codex
   task-1
   ▢ ──────────────────────────  0.0%
 ↓ codex
 ────────────────────────────────────
```

### The card

The selected card includes its stats line:

```
▌⣾ claude · Opus 4.8 · high · 200k                $1.27▐    ← identity line
▌  store refactor                                      ▐    ← description line
▌  ▣ ━━━━━━━━━━━━╺━╺─────────────────────── 38.2% ◔  7m▐    ← context meter and own quiet age
▌  ▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k                        ▐    ← selected card's stats line
```

| line | shows |
|------|-------|
| identity | The status glyph (the failed `!` while a hibernating agent's last wake stands refused), then the agent's handle in its provider's brand color: its team role, explicit name, or profile, else the agent kind. A hibernating agent adds a steady `cool` `❄︎` (`card.hibernating`) one space after the handle; it keeps its cells ahead of the model and other capability tokens, and drops before shortening the handle or displacing identity-line message marks. Then, dimmer, the model (series, then line name, then version, then the rest, as `GPT Sol 6.1` or `Gemini 3.1 Flash Lite`, with the series word in its dimmed brand colour; an agent whose model leads with one of its own provider's line names drops the series, so Codex reads `Sol 6.1`, Antigravity `Neon 4`, and Claude `Opus 4.8`; when the identity line runs short of width, the words after the version (after the series word or line name in a name with no version, such as `Gemini Pro`) drop from the right, whole words only, before the line is cut at the pane edge), the agent's reasoning setting as its provider names it (an effort level such as `high` or `xhigh`, or `thinking`), and the context size: `372k/1M` for Claude, `372k/872k` for Codex, or `835k/1M` for OpenCode when compaction-scaled, otherwise the published capacity alone (falling back to the usable window). Codex shows the context size and compaction point only once it reports a window, when its first turn starts. The point shares the wall's dim violet; `/capacity` is muted. Codex's capacity is its catalog maximum, falling back to its session's raw window. From L1, when it fits without shortening the handle, a fast model adds a bold amber bolt immediately after its name, before reasoning or context size: still at rest, crackling only while running. A provider's live fast-mode reading wins; a fast launch supplies the badge only while the live reading is unknown. When the agent's launch mode runs as yolo ([card glyphs](#card-glyphs)), a whole-word `yolo` tag in `alarm` appears on the identity line from L1 after model, bolt, tier mark, and reasoning and before context size (or after the handle when no model is resolved), omitted whole-word when it does not fit. The session's cost sits on the right once it rounds to at least `$0.01`, and counts up like the cockpit spend. |
| description | The open ask while waiting on its own input, when available: the permission tool and optional target, or `plan` with its bounded plan excerpt, or the first line of its first structured question, then ` +N` for N more questions in that ask, wrapped over at most two lines. Without structured questions, the ask's summary supplies the text. Otherwise, when a waiting subagent turned the card to waiting, `@<child>: <detail>` (or `@<child>: waiting for input`) in italics; else the reason a hibernating agent's last wake was refused, or the displayed error or pause reason, in italics; else, while running with no turn error and a provider-reported request retry, `retrying #N in <wait>` or `retrying` in italic `muted`; else the first working wait's label while working through a wait or first sleeping wait's label while sleeping; else what the session is on: the first of the session name, the provider's thread preview, the launch description, the agent's task, the session's first prompt, and its latest prompt; else, before the session has an activity description, its direct same-pane predecessor's clear reason (`after clear`) in italic `muted`. Codex's automatic title and Claude's `--name` or `/rename` count as the session name; a name that only repeats the start of the prompt is skipped. While the agent runs its own turn (not waiting, stalled, compacting, parked, or delegated) and reports an active tool, `<name> <target>` (or `<name>` alone) pins right in `muted` ahead of any message marks, without adding a line: the description keeps at least half the line, the target ellipsizes and drops before the name shortens, and the name drops rather than cutting below four cells. Optional `✎ ↧ N` message marks pin right on its last line, after any ` +N`; the text clips first, without adding a line. |
| context meter | Progress toward the effective auto-compaction point when known (including Codex's own point when RimZ sets none, OpenCode's predicted default point, and a RimZ-enforced ceiling such as Antigravity's when below the model window and any provider point); otherwise the percent of the session's usable window in use. The label shows one decimal, except for `<0.1%` below a tenth and `100%` at the ceiling. A compaction-scaled track ends in `┤`, reserved inside the existing bar width. Fill and percentage stop at 100%, reaching but never covering the wall. When a reading carries a latest-call split, the fill shows where the context went: a run of cache reads first, then a segment each for cache writes and fresh input, each starting with `╺`; occupancy-only and percentage-only readings draw a flat fill. The bar runs from green toward red as the selected scale fills, at the stops set in [`[theme.display.context_meter]`](../guide/theme.md#display). Once the prompt cache expires, the fill becomes one solid greyed-red run with no segments or caps; the measured fraction and percent stay the same, and `▣` wears the same expired-cache tone. A no-cache card never takes the expired-cache tone. After a compaction completes, `↻` stays until the first real context reading from a model call. A positive provider-reported compacted size fills the track as a flat estimate with a percentage and the glyph in the fill's tone; an estimate below 0.1% reads `<0.1%` with a sliver. Without a positive estimate, the glyph is green and the empty track stays muted, with no percentage. The wall stays through both states. An agent that reports no context usage keeps this state after its first compaction. For measured usage, `▢` means exactly empty, while any positive fraction uses `▣`. An engaged card without a usage reading keeps `▢` and `0.0%` while the adapter may report live context, or dim `▢`, track, and `–` (`value.unsupported`) without a pixel bar when the adapter does not report live context usage; a fresh, never-prompted card has no meter. |
| stats line | On a selected or held engaged card, or under `expanded` density: `▤` occupied tokens in the window when known (`▤ 0` while a reading is pending on an adapter that reports live context, or dim `▤ –` when the adapter does not report live context usage), beside the joined call's cache-read, cache-write, fresh input, and output parts when a call split is present (an occupancy-only reading draws `▤` alone; a percentage-only reading omits the `▤` count), then the session cache hit, `↻ N` compactions, and `⟲ N` repeated tool calls. Hidden entirely between a compaction and its first real reading, even when the meter shows an estimate; the reading restores it, including `↻ N`. From 46 columns the age is on the meter; below that it pins right on this line, or stays on the meter while the line is hidden if the card has a cache. |
| cache line | On a selected or held engaged card, or under `expanded` density, below the meter and any stats: a countdown once the cache warning band starts, then the expired-cache notice and available rebuild estimate. Hidden on no-cache cards. |
| subagents and waits | Present while the current round holds any subagent, wait, launched entry, or unfinished booked launch, and with an empty current round on a card that opens its section over finished entries: total counts in order (`⧉ subagents (N)`, `▶ launched (N)`, `⧖ waits (N)`, `▷ booked (N)`), with `✓ done (N)` and every subagent's cost pinned right. See [Subagents and waits](#subagents-and-waits). |
| booked | On a card holding an unfinished plan of booked launches whose shape has no subagents and waits line: the `▷ booked (N)` line alone, on every shape, stale included. See [Booked launches](#booked-launches). |

With native compaction configured at 372k on a 1M model, this [58-column frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_unicode_color_measured.snap) measures 279k as 75.0% toward the wall. The stats line still counts the occupied tokens:

```
▌⣾ claude · Opus · high · 372k/1M                        ▐
▌  index docs                                            ▐
▌  ▣ ━━━━━━━━━━━━━━━━━━━━━╺━━━━━━╺━━────────┤ 75.0%      ▐
▌  ▤ 279k · ◌ 200k ◍ 60k ↘ 19k                           ▐
```

The [expired-cache](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_unicode_color_expired.snap), post-compaction [estimate](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_unicode_color_estimate.snap), and [unknown-size](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_unicode_color_empty.snap) frames keep that wall, as do idle cards. Window-scaled cards keep the open-ended track shown above.

Codex pairs its effective point with the model capacity: [372k/872k](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__codex_compaction_capacity.snap), [244k/872k on a smaller session window](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__codex_compaction_lowered.snap), or [300k/872k from its own setting when RimZ sets none](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__codex_compaction_own.snap):

```
▌⣾ codex · Sol 6.1 · high · 244k/872k                    ▐
▌  index docs                                            ▐
▌  ▣ ━━━━━━━━━━━━━━━━───────────────────────┤ 40.8%      ▐
▌  ▤ 100k                                                ▐
```

The compaction label yields in whole tokens after the other identity fields. These [53-column](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_label_unicode_53.snap), [50-column](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_label_unicode_50.snap), and [49-column](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__compaction_label_unicode_49.snap) frames keep the handle, model, bolt, tier mark, effort and cost fixed:

```
▌⣾ claude-docsmith · Opus ϟ ↪ · high · 372k/1M $1.20▐
▌⣾ claude-docsmith · Opus ϟ ↪ · high · 372k $1.20▐
▌⣾ claude-docsmith · Opus ϟ ↪ · high       $1.20▐
```

After compaction, without a size estimate (58 columns, window-scaled):

```
▌○ claude · Opus 4.8 · high                         $1.27▐
▌  store refactor                                        ▐
▌  ↻ ────────────────────────────────────────            ▐
```

With a provider-reported estimate, the same mark keeps the flat fill and percentage until the first real reading; both variants hide the stats line:

```
▌✓ codex                                                 ▐
▌  compact the context                                   ▐
▌  ↻ ━━╸────────────────────────────────────┤  5.5%      ▐
```

When an adapter does not report live context usage (54 columns), the context meter and stats line hold their slots with dim `–` marks instead of `0.0%` and `▤ 0`:

```
▌⣾ amp                                               ▐
▌  implement the fix                                 ▐
▌  ▢ ────────────────────────────────────     –      ▐
▌  ▤ –                                               ▐
```

While a running agent reports an active tool (54 columns), the tool name and optional target pin right on the description line in `muted` without changing card height:

```
▌⣾ claude · Opus 4.8 · high · 200k              $1.27▐
▌  store refactor                    Read src/main.rs▐
▌  ▣ ━━━━━━━━━━━━╺━╺──────────────────── 38.2% ◔  7m ▐
▌  ▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k                      ▐
```

A resting fast-mode card at L2 (54 columns):

```
 ⌘ query-engine

 ◎ 0                                  ◇ 0 ↘ 0 ↗ 0 ◌ 0
 ¤ 1                                            $0.00
 ────────────────────────────────────────────────────
 ? 0   ! 0   ⏸︎ 0   ✓ 0                ⢿ 0   ☾ 0   ○ 1

▎⑂ root · main ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄🮇
▌○ codex · Sol 6.1 ϟ · xhigh                    $1.00▐
▌  Ship the badge                                    ▐
 ────────────────────────────────────────────────────
  W: ◎ 0  ◇ 0 ↘ 0 ↗ 0 ◌ 0                       $0.00
  M: ◎ 0  ◇ 0 ↘ 0 ↗ 0 ◌ 0                       $0.00

                                           ? for help
```

A waiting description leads with the tool name (in `warn`) and optional target when the card holds a blocking permission ask with a typed tool, or with `plan` (in `warn`) followed by the bounded plan excerpt when the card holds a blocking plan-approval ask whose adapter supplies the plan body, skipping question-sentence extraction so commands, URLs, and plan prose stay whole; otherwise it starts from the first line of the first structured question, not the form title, and without questions keeps the ask's summary. It selects the first sentence ending in `?`, or the whole summary when none does. Sentences end at `.`, `!`, or `?` followed by whitespace or the end of the text; a colon stays with its question. The selected text word-wraps at the description's two-cell indent. Short asks stay one line; text beyond two lines, or a word wider than a line, leaves `…` at the end of the last shown line. When the ask holds more questions, ` +N` follows the text, after any `…`, with its width reserved so it is never cut. N counts the other questions in this same ask, including questions beyond an adapter's stored-question cap. Optional message marks follow that count on the last line, clipping text rather than adding another line. The card does not show options. The separate queued-question line keeps its one-line form and its `+N` counts other queued asks instead.

The [short](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__waiting_question_count_short.snap), [wrapped](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__waiting_question_count_truncated.snap), and [16-column](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__waiting_question_count_narrow.snap) frames show ` +2` intact, including after `…`.

A card has no prompt cache when its meter draws `▢`, including before any usage reading, or between compaction and the next prompt. It shows no age pin or cache line and never wears the expired-cache tone. A keep-warm hold does not restore its pin. Its stale one-line age keeps counting, muted.

Before expiry the card reads `◷ cache expires in 8m`, in the clock's yellow-to-orange-to-red tone; minutes round up, so the card reads `in 1m` through its last minute. When the clock has a resolved lifetime and is the provider's recorded request (`CacheClock.recorded`, Claude today), the last minute counts whole seconds instead, rounded up (`in 43s`), held warm or not; the cache is expired once its age equals the lifetime. After expiry it reads `◉ cache expired · ◍ ~$1.40 to re-warm`: the notice uses the muted expired-cache tone, the seam stays muted, and the estimate uses the cache-write tone. Below 46 columns these become `◷ expires in 8m` and `◉ expired · ◍ ~$1.40`. The estimate rounds to two significant figures, keeping cents below $10 and whole dollars above; an unknown price or a figure below half a cent leaves only the expired notice. There is no cache line while calm, held warm (outside a non-assumed recorded clock's last minute), inside the assumed one-hour ceiling for an agent without a resolved lifetime (no countdown or seconds count), without a cache clock, or on a no-cache card. Like stats, it stays on previously selected held cards and shows on every engaged card under `expanded` density, including teammates.

On a narrow sidebar the identity line drops the reasoning token below 46 columns, then the model, `yolo` tag, and context label below 32, and keeps the handle. At 46 columns and wider, when the `yolo` tag is shown, reasoning is admitted only when both reasoning and `yolo` fit so the tag never vanishes as the pane widens. A tier move adds `↪` beside the model at 32 columns and wider; below 32 columns it drops with the model. Within either capability tier, the compaction label yields space after the handle, model, bolt, tier mark, reasoning, `yolo` tag, and pinned cost: `372k/1M`, then `372k`, then nothing, never a partial token. The context label shows on non-idle cards only; the compaction wall stays even on idle and L0 cards. At 46 columns or wider, every context meter reserves a fixed five-cell age cluster after its percent, blank on no-cache cards or until five minutes quiet. Below 46 columns the meter keeps its full bar and the age moves to the right of the selected or held card's stats line. While stats are hidden after compaction, only a card with a cache keeps the meter's age slot at every width. Selected, resting, and compact meters all use the same slot, keeping their bars and percentages aligned.

This 46-column [rendered frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__tier_move_card.snap) shows a tier move beside the model:

```text
 ⌘ query-engine

 ◎ 0                          ◇ 0 ↘ 0 ↗ 0 ◌ 0
 ¤ 1                                    $0.00
 ────────────────────────────────────────────
 ? 0   ! 0   ⏸︎ 0   ✓ 0        ⢿ 0   ☾ 0   ○ 1

▎⑂ main ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄🮇
▌○ codex · Astra ↪                           ▐
▌  route the work                            ▐
 ────────────────────────────────────────────
  W: ◎ 0  ◇ 0 ↘ 0 ↗ 0 ◌ 0               $0.00
  M: ◎ 0  ◇ 0 ↘ 0 ↗ 0 ◌ 0               $0.00

                                   ? for help
```

On the selected or held card's stats line (every engaged card under `expanded` density), a column that is zero or unreported is left out. A provider that reports only session totals, as stock Droid does, shows `◇ total ↘ input ↗ output ◌ cache-read` on this line instead, and its meter stays empty. The cache hit is cached input divided by all input, and it is absent until the session has input counters.

The meter draws denominators up to 256k tokens linearly and larger ones on a log curve that reaches full strength at 1M, using the compaction point when scaled to it and the model window otherwise. The percent is the unwarped share on that scale, capped at 100%. On cards with a cache, the age face fills over the first hour of the age its label shows, then stays full (`●`, or `circle_slice_8` with Nerd Font): full means an hour or more, not cache expiry or the end of a hold. Tone and expiry follow the agent's resolved prompt-cache lifetime: its newest split cache write, then sign-in or plain settings, built-in defaults (Claude 1h; Codex subscription 12h, API key or unknown 30m; Antigravity off), then the fallback (default off). [`[harness.prompt_cache_ttl]`](../guide/configuration.md#idle-compaction) configures the static chain. Its warning band and cache countdown start after half that lifetime, or in the last ten minutes if earlier (the whole lifetime when shorter than ten minutes), and never more than an hour before expiry, so the countdown reads at most `60m`. The clock stays muted before the band, then slides from yellow through orange to red at expiry. From the moment the age equals the lifetime it keeps its hour-scale face and, with the meter's fill and lead glyph, takes the greyed-red expired-cache tone: no action can save a cache that has already expired. The separate cache line keeps `◉ cache expired`. A card with tokens whose static chain ends in `off` or `infinite` (with no split write overriding it) gets a display-only assumed one-hour ceiling: it keeps its muted age pin with no warning band, countdown, or hold until one hour after its last request, then takes the same expired-cache tone on the meter, pin, and stale-line age and shows `◉ cache expired` with its re-warm estimate where the cache line appears (automation never reads this assumed hour). For a card with a cache, while a [keep-warm horizon](../guide/configuration.md#keep-warm) is actively holding the cache, the clock stays steady green on the same hour scale; once the horizon passes or its stage condition stops holding, the usual ramp resumes from the last request. Wait ages also fill over an hour and stay full past it, never ringed. The card's breathing keeps the hour scale; child quiet uses the configured stall window and keeps its ring past that window, and durations never heat. Held or not, a resting card's age clock counts from its last cache request, pings included, so a ping restarts the number and ramp without reading as work; on Claude the request is the provider's own record of it, read from the transcript, while no newer prompt, tool event or ping has landed, and the hook estimate otherwise. A request the provider refuses for a usage limit (a rate or spend limit) does not count: once the limit error reaches the card, the clock reads from the last request that ran, the one before the prompt when the provider refused the prompt itself. A working or asking card counts from the later of its own activity and that request. Child activity never refreshes that age, so a parent waiting on its subagents keeps counting while they work: its own session is making no call, and its cache ages the whole wait. The children's own times ride their entries under the card. The context meter's bands, log scale, and tones are set under [`[theme.display]`](../guide/theme.md#display).

From a minute up, coarse ages share one scale: whole minutes (`12m`), hours (`3h`), then days (`2d`), floored and capped at `99d`. Each fits in three cells. Child runtimes keep `<1m` below a minute; card age pins stay hidden below five minutes.

A card you close with `card.close` (or `rimz sidebar close --pane`), and every card in a tab you close with `tab.close` (or `rimz sidebar close --tab`), turns `muted` on every line, in every client's view, from the moment the close command starts until the card leaves. Its context meter's bar empties to the bare track across the whole bar, with no fill or compaction wall and never as a pixel image, and the rest of the meter's line stays: `▣ ──────────────── 52.8%`. Closing a launched child's pane mutes that child's entry inside its parent's card and leaves the parent's own lines as they are. While the card's delegation section is collapsed, the entry is not drawn and nothing shows the mark. A close that is refused, fails, or closes nothing restores the card's colors and its meter, and a mark that nothing ends fades after 10 seconds. The mark moves no line and changes no height.

### Card shapes

A card's slots are set by its stage, age, density, and selection reach. Data fills those slots in place; a waiting description can take a second line.

| card | lines |
|------|-------|
| stale: read idle or done, quiet past `stale_after_secs` | one line: state, handle, description, optional message marks, age in a fixed column, and cost pinned right; with an unfinished plan of [booked launches](#booked-launches), the `▷ booked (N)` line under it; selection, a held expansion, or a subagents and waits section clicked open restores the card |
| fresh: idle, never prompted, including selected and held cards | identity, plus the launch description except under `compact` density |
| engaged, resting: after its first prompt | identity, description, meter, with `▢ 0.0%` until data arrives |
| engaged, with subagents or waits | adds the subagents and waits line |
| any shape above holding an unfinished plan of booked launches | adds the `▷ booked (N)` line when the shape has no subagents and waits line, fresh, compact and closed cards included; the line goes when every booked stage is finished |
| selected or held, engaged | adds the stats line (`▤ 0` until a reading arrives; omitted on a percentage-only reading with no other stats or narrow age pin) below the meter and lists the subagent and wait entries below the card; only the live selection lights the spines |

Selecting an engaged card inserts its stats line below the meter and appends entries; the lines above the meter stay in place. Selection opens only that card; it does not change teammates' shapes. Previous engaged selections keep their own stats and entries until the layout freeze expires, without opening their teammates. Fresh cards stay at identity plus any launch description even when selected or held, with no meter or compose dots; Compact keeps identity alone. The first prompt, turn, history, or context usage makes the card engaged. Wheel ticks, unread-banner jumps, and toggles keep previous selections open; explicit section toggles still apply immediately. Only the live selection wears the selected spines. `card_density = "expanded"` keeps stats on every engaged card and lists entries everywhere, teammates included.

`[theme.display] card_density` changes how much a resting card shows:

| value | resting cards |
|-------|---------------|
| `auto` (default) | the shapes above |
| `expanded` | every engaged card keeps its stats line and lists its subagent and wait entries |
| `compact` | idle: identity. Running and waiting: identity, description, meter. Paused, done, sleeping, failed: identity and description. Selecting an engaged card restores its full shape; a fresh card stays at identity. |

`[theme.display] stale_after_secs` defaults to 86400 (24 hours); `0` disables shrinking. Only read idle and done cards shrink, using the card's last activity including its children. Stale takes priority over `compact`; `expanded` never shrinks cards. Every width tier keeps the coarse age and cost on the stale line, clipping the description (and at the narrowest widths the handle) to leave at least two blank cells before the age. A hibernating agent shows `❄︎` one space after the handle ahead of the description, dropping it before shortening the handle or displacing message marks. The age's right edge sits two cells left of a 6-cell cost slot at the right edge, held even with no cost; a wider cost shifts the age left on that row only. The age uses the same own cache clock and tone as the meter's age pin, without a clock face; on a no-cache card the number stays, always muted. A keepalive refreshes the number without reopening the card; child activity still postpones shrinking but never refreshes the displayed age.

Message marks sit on the description's last line, right-aligned with the context meter's percentage: pen first, then the queued-message glyph and count, separated by one space. No mark reserves space when it does not apply. Description text clips before the marks; on an ask's last line, the text shortens with `…` before its intact ` +N` and the marks. The marks never add a line or change an ask's wrapping height, and never appear on process rows.

On cards without a description slot (compact idle and fresh unlabeled cards, including selected fresh cards), the marks use the same percentage column. If the right-pinned cost or a stale card's age takes that column, they yield left: one blank cell before the cost or two before the age. The cost and age keep their columns. A line too full to hold every mark at that column moves the marks right toward the edge before any glyph drops. Below 32 pane columns the queued count drops but both glyphs remain. On identity-only and stale cards, if even the glyphs cannot fit beside the full handle and cost, they drop rather than shortening the handle. The pen is accent-colored, the queued glyph cool, and the count body text; their shapes remain distinct under `NO_COLOR`.

This [46-column frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__message_marks_unicode_false_both.snap) shows both marks, with the description yielding first:

```text
▌⣾ coder                                $1.27▐
▌  store refactor with a very lon ✎ ↧ 3      ▐
▌  ▢ ────────────────────────────  0.0%      ▐
▌  ▤ 0                                       ▐
```

The count includes queued and claimed messages whose schedule has arrived, whose conditions have been recorded as met, and which have not expired, across all delivery gates and senders. Already-sent and terminal messages do not count. A condition newly true but not yet recorded waits for the next delivery sweep. The pen uses the configured [`typing_hold`](../reference/cli/message.md#when-a-message-lands) window (30 seconds by default); setting it to `"off"` removes the pen. On Linux, counted terminal input belongs to the pane even after its viewer leaves; on other platforms, recent input follows clients currently viewing it. [Messaging](../guide/messaging.md#park-steer-interrupt-or-schedule) explains the Linux timing gaps.

### Subagents and waits

```
▌  ⧉ subagents (2)                  ✓ done (1)  $0.42▐
▌    ⠁ review · audit the trust hash                 ▐
▌      ◇ 3k · Haiku 4.5                           <1m▐
▌    ✓ Explore · locate the render seam         $0.42▐
```

A card with waits uses the same entry layout:

```
▌  ⧖ waits (4)                                       ▐
▌    ◷ timer · in 12m                           ◔ 18m▐
▌    ⣾ shell · cargo                            ◔  4m▐
▌      cargo xtask gate --name foo_test              ▐
▌    ⌁ signal · pr.merged                       ●  1h▐
▌    ◷ stop · after 3m idle, in 1m              ◔  2m▐
```

`⧉ subagents (N)` counts every retained child on the card, working or finished, of any round, both the provider's native subagents and children launched with [`rimz subagents`](../reference/cli/subagents.md). A child belongs to the current round when it was active since your latest prompt to the agent, or is a launched child still running. The round ends when you send the agent a new prompt or run `/clear` or `/compact`; messages from other agents and RimZ's own deliveries leave it running, and so does a prompt sent while the agent's finished turn still has background work running. Earlier-round children stay in the line's total and page behind the section's `▸ +N done` line. Halves appear in fixed order whenever their count is above zero: `⧉ subagents (N)`, `▶ launched (N)` for [launched agents or teams](#launched-agents-and-teams) (every launched entry on the card, of any round), `⧖ waits (N)` for open waits, and `▷ booked (N)` for [booked launches](#booked-launches) (every booking on the card, finished included). `⧖ waits (N)` counts armed one-shot waits (the agent's [shells](../reference/cli/shell.md) and [watches](../reference/cli/watch.md), one-shot signals, and timers), the agents it waits on that have no current-round entry under `⧉` or `▶` (a peer another agent launched, a child or launched entry of an earlier round), a pending [`stop --when-idle`](../reference/cli/agents.md#stop) request, the [workflow runs](../reference/cli/workflow.md) it started that have not yet reported their end, and, for Claude, Antigravity, and Grok, the shell commands they left running in the background. On the right side sit any unfinished booking summary, the dimmed `✓ done (N)` count over all finished entries whenever at least one entry is finished, and the known cost of every child on the card, of any round, running or finished. The card's cost on the identity line already includes that child spend, so do not add the two.

Selecting a card opens the section. Clicking the line opens or closes it and focuses the card's own live pane, even when one of its child panes is focused. The open or closed choice outranks selection and `card_density` until the agent's current round ends, while the client view is retained, and follows the client view between tabs; then the section returns to its default, open when selected, held, or under `expanded` density. A card with no children, waits, launched agents or teams, or booked launches has no section, whatever was chosen. One subagents and waits line format draws in every state and reads the same open or closed: while the current round holds any subagent, wait, launched entry, or unfinished booked launch, and with an empty current round whenever the section is open, the card is selected or held, or `expanded` density opens it over at least one finished entry (a selected, held, or `expanded` card whose section a click closed keeps the line so a click reopens it). Long labels (`⧉ subagents (N) · ▶ launched (N) · ⧖ waits (N) · ▷ booked (N)`) draw from 46 columns only where the long halves, the full `⚠` segment, the widest booking summary, `✓ done (N)`, and the cost all fit; otherwise all halves shorten together first to `⧉ N · ▶ N · ⧖ N · ▷ N`. As width narrows further, any booking summary steps down and drops next, then any `⚠` reason clips down to its glyph and a cell of its words, then the cost drops, then `✓ done (N)` drops, then any `⚠` segment drops once it cannot keep its glyph and a cell, and the short halves trim last at the pane edge. In `compact` density, select the card first.

Click a launched child's entry (either line while working, or its one line once finished, whether listed unasked or paged in) to focus its live pane, across tabs when needed. A launched child without a live pane whose recorded session can resume (a real session id rather than a launch placeholder, a recorded worktree, and a provider that resumes that id) is also a click target and a cursor stop: clicking it or pressing `Enter` runs `rimz agents resume <session id>` in a detached helper to reopen it in its parent's subagent zone, painting the entry in a static in-flight tone and ignoring a second activation until its pane lands, the helper exits, or the in-flight bound passes, and showing a `reopen failed` chip on the footer on failure (the error goes to `rimz doctor`). Provider-native children and paneless children whose recorded session cannot resume draw dimmed and inert, with no click target and no cursor stop, so a click falls through to the parent card. A current waiting child turns a non-actionable parent card to `?` (`waiting`), naming the child on the second line (`@<child>: <detail>` or `@<child>: waiting for input`), opening an unread episode and notification, and counting the parent in the cockpit's `?` bucket. When the parent's `waiting` status comes from a waiting launched child with a live pane, `n`/`N` (without a committed search) focuses that child's live pane; with no such pane it focuses the parent. The parent's own waiting or failed status takes precedence. Focusing a child selects its parent card and puts the entry cursor on that child when its entry is open. The light `▏` in the indent marks that cursor on the entry's line or lines; it stays when the sidebar gains focus. The parent keeps its selection band, and moving to the parent card or another card removes the entry mark; with the section closed, only the parent band shows. Focusing the waiting child's answering pane or dwelling on a tab that shows it marks the parent read; while a waiting launched child has a live pane, focusing the parent's own pane or dwelling on the parent's tab does not mark the parent read, and focusing a non-waiting child does not mark the parent read either. Without such a pane-backed wait, the parent clears when you focus it or dwell on a tab that shows its pane.

With the sidebar focused, `j`/`k` and the arrows walk each card, then its interactive delegation entries in the order they draw (live-pane subagents, live-pane awaited agents, live-pane launched agents and teams, live-pane booked launches, then listed finished entries that hold a live pane or can reopen), then the `▸ +N done` line. Other waits and dimmed inert entries are skipped. `Enter`/`l` focuses a live entry, reopens a closed reopenable subagent or launched solo, or, on the `▸ +N done` line, lists ten more finished entries without moving focus; once the last page lists, the line goes and the cursor returns to the card. Worktree, end, page, screen-edge, digit, needs-you and search motions remain card-level and clear the entry cursor; `m` still marks the parent.

Each entry starts with its live state or wait icon, then who or what it names and a ` · ` separator before the headline. An agent, a subagent included, is named by its launch profile, else its kind (an awaited agent with no known profile reads `agent`), then `#lane` when it runs in a named lane (`coder#feat-x`); its handle never shows. A team is named by the muted `team` tag, its name and its `#lane` (`team forge#feat-x`), where trunk's lane and `external` show no lane. A wait of any other kind is named by its type word. A live or reopenable subagent's type word, and a starting, live, or closed reopenable launched solo agent's name, wear their own provider's brand color at the soft weight of a calm card's handle, even when running on a different provider from the parent (a launched solo with no recorded provider kind keeps the body tone); inert entries (provider-native subagents, paneless subagents whose recorded session cannot resume, closed non-reopenable launched solos, and closed launched teams) dim every span to the faint tone, and awaited-agent, booked-agent, and wait type words keep the body tone. Without a headline, the separator disappears too. A subagent's headline uses its description, else task, else first usable prompt, skipping each when it repeats the type. An ordinary headline on a paneless reopenable entry is muted. A launched child's displayed error label replaces that headline in body-tone italics, for both paused and failed states. Detail sits on an indented second line for working subagents, shells, and unfired or needs-fix bookings; finished subagents, every launched entry, and fired bookings stay on one line. A model name's series word wears its dim brand tone (plain dim for a series no adapter declares), and the rest of the name stays muted. A working launched child in fast mode adds a still, bold amber bolt one space after its effort, or after its model when it has no effort. Without a model, there is no bolt. The model column reserves no bolt cells, so a non-fast sibling has no blank bolt slot and effort columns remain aligned. Compactions follow the bolt and drop before it as the line narrows. The bolt drops whole if it cannot fit before the clock, without shortening the model or effort. Provider-native children never show a bolt.

| entry | lead | type · headline | right side | second line |
|-------|------|------|------------|-------------|
| running subagent | `⠁` while it reasons, `⢿` while it acts | launch profile or kind · description, else task, else first usable prompt; each skipped if it repeats the type | cost, when known | `▤` tokens in the child's window when the child reports its context, else `◇` tokens over its whole run, then model, effort with its optional fast-mode bolt, and `↻ N` completed compactions when above zero, dropped whole when the line is too narrow; plain muted runtime pins right, replaced from five minutes quiet by a face and quiet age heated toward the configured stall threshold |
| compacting subagent | `▇` while it condenses its context or is still owed the continue after a compaction, unless it is waiting, failed, or paused | as for its status | as for its status | as for its status |
| parked subagent | `⏸︎`, or `!` once it can no longer resume | launch profile or kind · limit label in italics, else description, task, or first usable prompt | cost, when known | tokens, model, effort with its optional fast-mode bolt, then `↻ N` completed compactions when above zero, dropped whole when the line is too narrow; plain muted runtime pins right, counting while parked and frozen once failed |
| stalled subagent | `!` | launch profile or kind · `silent Nm` | cost, when known | tokens, model, effort with its optional fast-mode bolt, then `↻ N` completed compactions when above zero, dropped whole when the line is too narrow; quiet age (counting from the same silence clock as `silent Nm`) pins right with a face, in alarm at and past the stall threshold |
| subagent with background work | `✓` once its turn ended (or its live `running` or `sleeping` glyph when a listed shell, script, or wait lifts it) | launch profile or kind · description, else task, else first usable prompt, followed by `⋯ bg` (description clips and drops before `⋯ bg` does; without a headline, `⋯ bg` follows the type) | cost, when known | tokens, model, effort with its optional fast-mode bolt, then `↻ N` completed compactions when above zero, dropped whole when the line is too narrow; plain muted runtime pins right, frozen at the turn end while `✓` and counting while sleeping; a running one takes the running subagent's clock |
| finished subagent | `✓` or `!` | launch profile or kind · description, else task, else first usable prompt; each skipped if it repeats the type | cost, when known | never |
| awaited agent | its live state glyph, animating as a subagent's does, or `▇` while it condenses its context, unless it is waiting, failed, or paused; `⌁` once its run ended and its report is on the way, or when it has no card | `coder#feat-x · store refactor`: the agent's profile, its named lane, and its card's activity text; `reviewer · completed, reporting` once its run ended; the profile alone without activity text, and `agent` alone when it has no card | time since its run started | never |
| team | `⌁` | `team forge#feat-x · ◉ Review`: the team's lane clips before its name, and the stage never clips; `stage unknown` when its board is unavailable, and the `team` tag alone when the wait names no team instance | time since armed | never |
| timer | `◷` | `timer · in 12m`, or `timer · due` once the time passes | time since armed | never |
| shell | working spinner | `shell ·` its label, else program name (`shell · cargo`) | time since armed | full command, with the program path trimmed |
| background shell | working spinner | `shell ·` description, else program name, else just `shell` | time since the transcript step that backgrounded the command (Antigravity), else since RimZ first saw it | command when known, with the program path trimmed |
| background script | working spinner | `shell ·` the script description, else `script`; listed once it has run 30 s, and not while the agent's open ask came from that script | time since RimZ first saw it | never |
| signal | `⌁` | `signal · pr.merged` (selector) | time since armed | never |
| watch | `⌁` | `when · pr=merged` (expression) | time since armed | never |
| idle stop | `◷` | `stop · after 3m idle, in 1m`: the requested rest, then the time left or `due` while the agent rests and its clock runs | time since requested | never |

Entries list in a fixed order:

1. Working subagents: the current round's children without a verdict, including paused, stalled, and background-work (`⋯ bg`) children, in the order they started. They are never paged. A child whose turn ended cleanly with background work still running stays here with `✓`, `⋯ bg`, and its runtime frozen at that turn end; ending its session finishes it at that finish instant, while reaping it rests it at idle.
2. Waits: the agents the card waits on, in wait order, then timers by due time, then shells, then background shells, then background scripts, then signals and watches. A wait leaves the list when it fires or its job ends.
3. Working launched agents and teams, as [launched agents and teams](#launched-agents-and-teams) lists them.
4. Booked launches not yet finished, as [booked launches](#booked-launches) lists them.
5. Current-round finished subagents and launched entries, newest finish first, the first ten unasked, then any paged entries from the done pile, then the `▸ +N done` line while anything stays hidden.

The current round's finished subagents and launched entries list newest finish first right below the working bands, the first ten unasked. Current-round finished entries past ten, every entry from earlier rounds, and finished booked launches join one done pile behind the muted `▸ +N done` line, the last line of the open section. With an empty current round, the open section lists the pile's first ten under the subagents and waits line unasked. Each click on the pager line, or `Enter` with the cursor on it, lists above it the ten that finished most recently among those still hidden; the line then reads `▸ +M more` for the rest and leaves once none remain. A subagent's finish is its verdict's instant, else the instant it came to rest; a launched entry's is the instant it came to rest (for a team, the latest rest instant of its members with its board at `Done`), or its close when it closed without resting, pane open or closed; a booked launch's is its end; and an unstamped finish reads newest. A child that finishes leaves the working entries and lists first among the current round's finished entries, and nothing else moves. Paging starts over when the parent's next prompt starts a new round and whenever the section closes. Working subagents share one token and model column grid; finished subagents draw on one line with lead, name, text, and cost only, so they need no metadata columns. The line from [the selected bands frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__delegation_bands_selected.snap), under two running children, a wait, seven current-round finished children, and one earlier-round child:

```text
▌  ⧉ subagents (10) · ⧖ waits (1)   ✓ done (8)  $5.90▐
▌    ⣾ task-1                                   $0.10▐
▌                                                 21m▐
▌    ⣾ task-4                                   $0.10▐
▌                                                 21m▐
▌    ⌁ signal · deploy.done                     ◔ <1m▐
▌    ✓ task-2                                   $0.10▐
▌    ✓ task-7                                   $0.10▐
▌    ✓ task-0                                   $0.10▐
▌    ✓ task-8                                   $0.10▐
▌    ✓ task-5                                   $0.10▐
▌    ✓ task-3                                   $0.10▐
▌    ✓ task-6                                   $0.10▐
▌    ▸ +1 done                                       ▐
```

The first page on a card with an empty current round (from [the paged frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__delegation_paged_with_more.snap)):

```text
▌  ⧉ subagents (22)                       ✓ done (22)▐
▌    ✓ worker-22 · task p22                          ▐
▌    ! worker-21 · task p21                          ▐
▌    ✓ worker-20 · task p20                          ▐
▌    ✓ worker-19 · task p19                          ▐
▌    ✓ worker-18 · task p18                          ▐
▌    ✓ worker-17 · task p17                          ▐
▌    ✓ worker-16 · task p16                          ▐
▌    ✓ worker-15 · task p15                          ▐
▌    ✓ worker-14 · task p14                          ▐
▌    ✓ worker-13 · task p13                          ▐
▌    ▸ +12 more                                      ▐
```

Paged in beside a running child (from [the paged inert frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__delegation_paged_with_inert.snap)):

```text
▌  ⧉ subagents (4)                         ✓ done (3)▐
▌    ⣾ current · task cur-wide                       ▐
▌      ◇ 1M · Opus 4.8                               ▐
▌    ✓ worker-03 · task p03                          ▐
▌    ✓ worker-02 · task p02                          ▐
▌    ✓ worker-01 · task p01                          ▐
```

A working subagent's `▤` glyph heats from green to red on the worse of window percent and window tokens when the child reports its window size, using the same bands as a card's context line. Without a reported window size, it heats on tokens alone. A running subagent's clock keeps its own quiet-age ramp over the configured stall window, counting from the latest of the child's activity, the request its provider recorded for the open turn, and your answer to a wait it raised, the clock its `silent Nm` label reads. A wait's clock stays muted, since a wait is pending by design, and a wait has no clock when its arm time is unknown. A finished subagent always draws on one line without metadata or runtime; a shell shows its command on a second line. Subagents never get a card of their own while their parent's card is visible. Which fields each provider reports for a child is in [sidebar internals](../internals/sidebar/sidebar.md#sub-agent-lists).

### Booked launches

A booked launch is a one-off [loop task](../reference/cli/loop.md) that an agent booked and that starts an agent or a team later (added with `rimz loop add --agent` or `--team`). It shows on the card of the agent that booked it, or the nearest living agent up its booking chain, as the last half of the subagents and waits line and as entries below the card's own ones. This [46-column frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__booked_selected_ended_upstream_46.snap) shows a selected card whose team stage ended without a pull request:

```text
▌  ▷ 8 1 running · 2 ended, no PR  ✓ done (1)▐
▌    ⣾ coder · type the workflow langua    1h▐
▌    – team forge#lane-readers          no PR▐
▌    – coder · try the parser           no PR▐
▌    ▷ writer · document the lane readers    ▐
▌      forge#lane-readers ended · no PR      ▐
▌    ▷ writer · document the language        ▐
▌      pr[workflow-language]: #1640 open     ▐
▌    ▷ coder                                 ▐
▌      once at 2026-11-14 03:00              ▐
▌    ▷ coder · release the language          ▐
▌      after writer                          ▐
▌    ▸ +1 done                               ▐
```

On the subagents and waits line, `▷ booked (N)` counts every booked launch the card holds, finished included; finished launches also count in `✓ done (N)` and join the done pile. Its `⚠` segment and right-side summary read unfinished launches only. After the halves, ` · ⚠ <task>: <reason>` names one unfinished launch that needs a fix with the loop's own reason, or ` · ⚠ N need a fix` counts several (a finished launch keeps its `⚠` on its own entry in the done pile); that segment alone takes the warning tone. The right-side summary, muted, sits left of any `✓ done (N)` and cost, reading `N running` (fired launches with something alive and not finished), then ` · K ended, no PR` (fired launches with nothing alive whose branch has no pull request); with neither, the reading of the first next launch that is not waiting only on an unfired sibling. When space runs short, all long labels shorten together first (so long labels draw from 46 columns only where the full `⚠` segment, widest summary, `✓ done (N)`, and cost all fit), then `N running` drops, then the reading, then `K ended, no PR` shortens to `K no PR` and drops before `⚠` clips; next the fix reason clips down to its `⚠` and one cell of its words, then the cost drops, then `✓ done (N)` drops, and `⚠` drops only when it cannot keep its glyph and a cell beside the short halves. Below 46 columns the half reads `▷ N`; below 32, the fix segment keeps only the task or count, and `N running` reads `N` with the working spinner.

While a card holds an unfinished plan, a stand-alone `▷ booked (N)` line counting unfinished launches only (with no `✓ done (N)` or cost, and following the same width rule) stays on every card shape without a subagents and waits line, fresh, compact, closed and stale cards included, so a planner at rest still shows what it booked:

```text
 ✓ claude · Workflow language re…  2d
   ▷ booked (6)                     2 running
```

A fired launch is finished once its branch's pull request merged; once its team's board, in the checkout the team launched in, reads `Done` while no unfired launch on the card waits on it, which stays true after the team's panes and checkout close and stops being true when the board moves on from `Done`; or once nothing it started is alive, nothing waits on it, and it runs in no worktree at all, so it has no branch whose pull request could be read. A team booked into its `#lane` names that lane's branch from the start; any other launch names a branch once the agents its fire launched register in a RimZ worktree, the branch in that worktree's marker, and keeps it after the tree is removed. An agent booking names no branch before it fires, whatever its launch flags say. An ended launch with a branch and no pull request stays unfinished, counted in `K ended, no PR`. An unfired launch, and a fired one still starting, is never finished.

A timed or one-shot booking (`--at`, or a `--when` without `--repeat`) leaves the loop's task list when it fires, and its entry stays: while anything it launched is alive, or, while its launch has registered nothing and has no end, for 15 minutes after its fire; then, for a launch into a worktree, until its pull request merges or its checkout is removed (an ended launch with no pull request stays as `ended, no PR`), and for a launch with no worktree, for 15 minutes after its end. A booking removed with `rimz loop remove` before it fires has no entry. When every launch is finished, the line goes; the entries still list in the open section.

Entries follow the subagents and waits and use the same layout. A waiting launch has no right side; a fired launch is one line in every state, with runtime counting while alive and its pull request reading (else frozen runtime) pinned right once nothing is alive.

| entry | lead | type · headline | right side | second line |
|-------|------|-----------------|------------|-------------|
| needs a fix | `⚠`, warning tone | profile or team · task | none | the loop's reason |
| waiting on a sibling launch | `▷` | profile or team · text | none | `after <sibling>`, `<sibling> starting` while nothing its fire launched has registered yet, or `<sibling> ended` once it ended, then the blocking term's reading (`#1640 open`, `no PR`) and ` +N` for further unmet terms |
| waiting on any other term | `▷` | profile or team · text | none | the term as written, then its reading: `pr[workflow-language]: #1640 open` |
| waiting on a time | `▷` | profile or team · text | none | the loop's timing words: `once at 2026-11-14 03:00` |
| fired, starting | `▷` | profile or team · `starting` (until the launched agent's first row or the launch's end) | none | none |
| fired, a team running | the team member's state, including its `?` or `!` | `team forge#lane-readers · ◉ Build`: the board stage behind its mark, or `stage unknown` | runtime | none |
| fired, an agent running | the agent's state, including its `?` or `!` | `coder#lane · ` the launched card's activity text, else the booking's text | runtime | none |
| fired, nothing alive | `–` | profile or team · text | its branch's pull request reading (`#1630 merged`, `no PR`), else frozen runtime, empty with neither | none |

A booking's text is its task's label, else the `--description` its launch passes before any `--`, on one line; with neither, or with blank text, the entry names what it starts alone. A booked agent shows its lane once its fire launched it into a named lane, and a booked team the lane its cohort runs in, else, until a member registers, the lane its target types. Only an entry needing a fix names its task. A sibling is named as its own entry names it, without a team's tag: `after writer`, `forge#lane-readers ended`. A headline stays muted unless the launch needs a fix, has something alive, or ended while a waiting launch depends on it (when depended on, both its text and its right-side reading brighten to the body tone). Who an entry names keeps the body tone. The line keeps one layout at every width: an entry's text clips from its tail before who it names, except a running team's, whose lane clips before its name while its stage and runtime never clip. Below 32 columns `after` drops before a sibling's name. A blocking term whose reading the loop has not made yet shows without one.

Booked launches not yet finished list after the working launched entries in the order the loop gives them: needing a fix, fired in fire order, then waiting to fire, a launch booked behind one that has not fired included. A finished launch joins the done pile behind the section's `▸ +N done` line and pages in with earlier rounds and overflow by its end ([subagents and waits](#subagents-and-waits)).

Click a fired entry with something alive to focus the launched pane, across tabs when needed: the agent's own pane, or the team member the team's focus rule picks (`rimz teams focus`). That selects the launched agent's own card. Every other booked entry focuses the card's own pane. A click never writes, fires, or cancels a booking. `j`/`k` stop on entries with a live pane, as for subagents. A booked launch never counts as a wait: it changes neither `⧖ waits (N)`, the card's displayed status, nor the needs-you counts; a launched team member asking counts on its own card.

### Launched agents and teams

An agent or team that an agent launched itself, with [`rimz agents`](../reference/cli/agents.md) or [`rimz teams`](../reference/cli/teams.md), shows on the launching agent's card while that agent lives, following it across a swap, as the `▶ launched (N)` half of the subagents and waits line and as one-line entries in the section. A team lists once for all its members, and an agent once across a molt or swap. A subagent and a booked launch's fire never list here: they have their own entries. This [46-column frame](../../crates/rimz/src/sidebar_pane/render/snapshots/rimz__sidebar_pane__render__tests__launched_selected_paged_46.snap) shows a selected card with two launches working, one finished in the current round, and one from an earlier round paged in:

```text
▌  ▶ launched (4)                  ✓ done (2)▐
▌    ⣾ coder#feat-x · store refactor      25m▐
▌    ⣾ team forge#lane-reade… · ◉ Build    3h▐
▌    ✓ reviewer · review the parser  #12 open▐
▌    – writer · document the lanes         2h▐
```

`▶ launched (N)` counts every launched entry on the card, live or finished, of any round, and reads `▶ N` below 46 columns or whenever the long labels do not fit beside the full `⚠` segment, widest booking summary, `✓ done (N)`, and cost. It sits after `⧉ subagents (N)` and before `⧖ waits (N)` and `▷ booked (N)`. Earlier-round entries stay in the line's total and page behind the done pile.

An entry lists while anything it launched is alive, while it is registered with no turn begun and its card has not landed yet, and after it closes for as long as its launching agent lives and the room's records still hold its row. Its runtime counts from its first registration and freezes at the instant it came to rest (at `Done` for a team), or at its close when it closed without resting; closing a resting pane moves none of its runtime, its round, or its place in the list. Every launched entry draws on one line in every state:

| entry | lead | type · headline | right side |
|-------|------|-----------------|------------|
| starting: registered, nothing it started has begun a turn, and its card has not landed yet | `▶`, muted | profile or team · `starting` | none |
| an agent working | the agent's state, including its `?` or `!` | `coder#feat-x · ` the agent's card text, else its launch description | runtime |
| a team working | the team member's state, including its `?` or `!` | `team forge#lane-readers · ◉ Build`: the board stage behind its mark, or `stage unknown` | runtime |
| live at rest (pane still open, solo turn finished or team at `Done` with no working seat) | the agent's or team member's state (`✓`, `!`, `○`) | `coder#feat-x · ` the agent's card text, else its launch description; or `team forge#lane-readers · ● Done`, the `Done` stage behind its mark | its branch's pull request reading (`#12 open`, `no PR`), else frozen runtime, empty with neither |
| closed reopenable solo | `✓` in green, `!` in red, or `–` muted | profile and lane in their normal tone · muted launch description | pull request reading, else frozen runtime, empty with neither |
| closed non-reopenable solo, or closed team | `✓` (team at `Done`), `!`, or `–`, dimmed | profile and lane · launch description for a solo, or team and lane alone for a team, every span dimmed | pull request reading, else frozen runtime, empty with neither |

An agent's lane shows when it was launched into a named lane, and a team's when its members run in one other than trunk's. A starting, live, or closed reopenable launched solo's name wears its provider's soft brand color (falling back to the body tone when no provider kind is recorded); a team entry keeps the team name tone. Working entries list after the waits in launch order; current-round finished entries list newest finish first alongside the current round's finished subagents (the first ten unasked), and overflow past ten plus earlier rounds join the done pile behind the section's `▸ +N done` line ([subagents and waits](#subagents-and-waits)).

An agent or team the card waits on that also lists here in the current round lists only here: it leaves the waits and their count; once that entry moves to an earlier round, a remaining wait draws under waits and counts. Click a live entry (working or at rest with a pane open) to focus its pane, across tabs when needed: the agent's own pane, or the team member the team's focus rule picks (`rimz teams focus`). That selects the launched agent's own card. Click a closed reopenable solo, or press `Enter` on its stop, to run `rimz agents resume <session id>` in a detached helper and reopen it in a new tab without rejoining its original run, painting the entry in the static in-flight tone and ignoring a second activation until its pane lands, the helper exits, or the in-flight bound passes, and showing a `reopen failed` chip on the footer on failure (the error goes to `rimz doctor`). Closed non-reopenable solos and closed teams draw dimmed and inert, with no click target and no cursor stop, so a click falls through to the parent card. `j`/`k` stop on live entries and closed reopenable solos, as for subagents. A launched entry changes neither the card's displayed status nor the needs-you counts; a launched agent asking counts on its own card.

### Unread and attention marks

A card is unread from the moment it becomes waiting, failed, paused, or done until you focus its pane or press `m`. An unread card has a soft wash behind it. The one card that most needs you, the oldest unanswered `?` or `!`, also animates across its glyph, name, and description, and the make-up bucket that owns it animates with it. Every other unread card is bright and bold without motion, so one thing on screen moves at a time. A card that is both selected and unread shows the selection. The animation style is `[theme.animations] unread` ([theming: unread attention](../guide/theme.md#unread-attention)).

A waiting or failed card looks like any other card with `?` or `!` in the lead. A waiting card shows its open question on the second line when one is available, otherwise its session label:

```
▌? codex · GPT 5.5 · xhigh · 257k/286k          $4.36▐
▌  Allow the pricing cache write?                    ▐
▌  ▣ ━━━━━━━━━━━━━━━━━━━━━━━━━━╸───────── 75.1% ◑ 40m▐
▌  ▤ 193k · ◌ 185k ↘ 7k ↗ 24k                        ▐
▌  ◉ cache expired                                   ▐
```

When a waiting permission ask reports its tool (and optional target), the tool name leads the second line in `warn` followed by the target inside the same two-row budget:

```
▌? claude · Opus 4.8 · high · 200k              $1.27▐
▌  Bash cargo test                                   ▐
▌  ▣ ━━━━━━━━━━━━╺━╺───────────────────── 38.2% ◔  7m▐
▌  ▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k                      ▐
```

When a waiting plan-approval ask supplies a plan body, `plan` leads the second line in `warn` followed by the bounded single-line plan excerpt inside the same two-row budget (open the palette on that card, press `Tab` for `ACTIONS`, and choose `Plan` to read the full plan in the scrollable output view):

```
▌? claude · Opus 4.8 · high · 200k              $1.27▐
▌  plan # Plan: Append "delta" to notes.txt          ▐
▌  ▣ ━━━━━━━━━━━━╺━╺───────────────────── 38.2% ◔  7m▐
▌  ▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k                      ▐
```

When a turn dies on a provider API error, the description shows the provider's error text for as long as the `!` holds:

```
▎⑂ root · main ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄🮇
▌! claude · Opus 4.8 · high · 200k              $1.27▐
▌  API Error: Bad Request                            ▐
▌  ▣ ━━━━━━━━━━━╺━╺────────────────────── 38.2%      ▐
▌  ▤ 76k · ◌ 68k ◍ 6k ↘ 1k ↗ 2k                      ▐
```

Two checks raise `!` without a report from the agent. A working agent that stays silent for 15 minutes becomes `!`, or `⏸︎` when its provider budget window is spent. Any open native or launched child can also become `!`, labelled `silent Nm`; sleep, pause, and displayed errors exclude it from this check. A parent waiting on a child still displayed as working is exempt. A stalled child no longer holds its turn, and a native child's failure lifts the parent card's attention because it has no pane of its own. A working agent that repeats one direct tool call with the same arguments shows `⟲ N` from the third call on the selected or held card's stats line, or under `expanded` density; at 20 it becomes `!` and the description reads `loop: <tool> ×<count>` ([how loop detection counts](../guide/sidebar.md#the-agent-lifecycle)). Any different call clears the run. All three thresholds are under [`[agents.attention]`](../guide/sidebar.md#tuning).

A sleeping card names its first sleeping wait in the description:

```
▌☾ claude                                  ▐
▌  wakes in 12m                            ▐
▌  ▢ ────────────────────────────────  0.0%▐
▌  ▤ 0                                     ▐
▌  ⧖ 1                                     ▐
▌    ◷ timer · in 12m                 ◔ <1m▐
```

| wait | description |
|------|-------------|
| timer | `wakes in 12m`, then `wakes now` |
| shell | `wakes after <command>` |
| background script, with no working wait | `wakes after <description>`, else `wakes after script` |
| signal | `wakes on pr.merged` |
| watch | `wakes when pr=merged` |
| subagent | `wakes when @calm-fox reports` |
| team | `wakes when forge#feat-x reaches Done` |
| workflow | `wakes when workflow review ends`, for a run the agent started without `--detach`, until its report is sent |

A subagent wait on a current-round child listed under `⧉` draws no separate entry and does not count in `⧖`, since the child's own entry stands for it. Any other agent the card waits on, a peer launched with `rimz agents` or a child of an earlier turn, counts in `⧖` and draws an entry with that agent's live state, profile, named lane and activity text; a click on it focuses that agent's live pane, and an agent with no card in the sidebar draws the entry with the static `⌁` lead and the word `agent`. A team wait counts in `⧖` and draws a static `team forge#feat-x · ◉ Review` entry with its elapsed age, or `stage unknown` when its board is unavailable, unless the card launched that team, which then lists only under [launched agents and teams](#launched-agents-and-teams).

`☾` replaces only an idle or done status, for watches, signals, and timers, including a child's sleeping wait. A shell, an unfinished team, a working child, or a listed background shell or script instead keeps the card working. After the turn ends, that card shows the `⢄` waiting head and still counts as working in the cockpit. A working-through-wait card names its first working wait. Waiting (including a current waiting subagent), failed, and paused (including a launched child's provider park) take precedence, and a standing subscription does not make an agent sleep. Sleeping opens no unread mark and sends no notification, and an earlier unread result stays unread through the sleep.

Hibernation does not change a card's state, ranking, or unread result, and leaves the status glyph alone while the agent's last wake worked. A hibernating agent shows `❄︎` after its handle until it wakes, keeping the same working or sleeping wait classification, or its idle or done state when nothing is pending. When the provider refused to start on the last wake, the card keeps its `❄︎` and leads with the failed `!` in its failed color, and the description gives the reason in italics until the agent wakes. Only the drawing changes: the card stays in its place, counts under its real state on the make-up line, matches the same filters, and is not marked unread. `rimz agents show` carries the hibernation details.

### Process rows

A pane with no tracked agent, such as a shell, an editor, or a build, shows as a process row. Its ordinary lead glyph dims; the program name keeps the normal body tone. It shares the calm cards' newest-first order below asks and failures. An agent launched in that shell pane inherits its place, including after focus leaves and the layout freeze expires; an agent exiting back to the shell leaves its place to that shell. A new pane still enters at the top, and an attention-zone crossing still restamps the card.

```
▌○ codex                                   ▐
▎○ zsh                                     🮇
▎⣾ claude                                  🮇
▎  db migrate                              🮇
▎  ▢ ────────────────────────────────  0.0%🮇
```

Here the shell was first seen between the two agents' launches, so it sits between their cards.

```
 ⣾ cargo                       C  34%  M 512M  ⇅   8M/s
   cargo build --release
```

An idle row is `○` and the program's name. A working row spins, shows the running command on a second line, and shows CPU, memory, and I/O on the right once all three have values. A process stuck in uninterruptible sleep for ten seconds, or left as a zombie, shows `!`. The name is the program the pane really runs: RimZ reads past `env`, `sudo`, `timeout`, `sh -c`, and `node` or `npx` launchers, so `sudo npm install -g @openai/codex` reads as `npm`. Process rows are never counted in the cockpit. They are jump targets, and when a tracked agent starts in the pane the row becomes that agent's card. During an in-place launch, RimZ's launcher and supervised wrapper leave the shell's row idle and without a command detail until the card replaces it. Other RimZ commands, including `rimz agents logs -f`, keep their working row and detail.

### Not-tracked rows

A recognized agent pane with no bound session gets two lines when RimZ knows why it cannot read the agent. This [54-column frame](../../crates/rimz/src/sidebar/scenario/tests/snapshots/rimz__sidebar__scenario__tests__coverage__not_tracked_fixture_frame.snap) shows missing hooks:

```text
▌○ qoder · not tracked                               ▐
▌  tip: rimz hooks install qoder, then restart       ▐
```

The cause is missing hooks, installed hooks blocked by trust or policy, or a reporting mode the integration explicitly cannot follow. The tip gives the fix for that cause. A bound session takes precedence; a pane with working reporting and no known blocker keeps its idle card before the first prompt. If RimZ cannot inspect the integration's reporting, it leaves an ordinary process row rather than guessing a cause.

The suffix `· not tracked` stays visible: a long program label shortens first with `…`. The fix stays on one line, cut at the last whole word that fits, dropping a trailing comma before `…`; a first word wider than the line is cut within the word. Below 32 pane columns, only the `tip: ` label drops. Neither selection nor a stuck `!` adds a third line, a command detail, or resource stats. Clicking either line jumps to the pane.

Not-tracked rows sort as process rows do, never count in the cockpit, and fold under `+K more` like other process rows. After applying the tip and restarting where requested, normal reporting can replace the row with an agent card.

### Worktree headers

Each group starts with a header. Its left side names the work, and its right side shows where the work stands against the trunk.

```
▎⑂ root · main ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ +12 -3🮇    ← root lane: "root ·" quiet, branch bold
▎⑂ feature-migration ◌ #91 ┄┄┄┄ ⇡3 ⇣1  +230 -23  ⑃ main🮇    ← diverged, open PR #91, CI running
▎⑂ fresh-fork ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ ≡ main🮇    ← pristine: no commits of its own
▎↩ feature-landed ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ ✓ main🮇    ← merged: safe to remove
```

On the left: `⑂` or `↩`, the lane's label (`root` for the project checkout's root lane), and `· branch` whenever the checkout's branch differs from that label, followed by the CI verdict (`✓` passing, `✕` failing, `◌` running) and the pull request number when the branch has one. On non-root groups, the glyph and label take the bold header weight and `· branch` is muted. On the root lane, when a branch is shown beside `root`, emphasis swaps so the branch reads first: `root ·` takes the muted unbolded tone while the fork glyph and branch take the bold header weight; with no branch shown (detached HEAD or a branch named `root`), `⑂ root` keeps the bold header weight. A clipped header keeps each part's tone. An open or merged pull request supplies the CI verdict; a non-trunk branch without one shows no CI glyph, while the trunk shows its own HEAD-commit CI. Closed pull requests show no CI glyph. The team badge goes on the pipeline line when one is drawn, on the roster line when the group is folded, and on the header otherwise. In terminals that support hyperlinks, each PR number opens its pull request. A same-repository stack on GitHub or Gitea replaces the single badge with its levels, bottom first: `#522→#530→#540,#541`. Commas join PRs branching from the same level, where the display stops. The stack appears only when the entire run fits beside the full name and CI; otherwise only the branch's own PR number remains. A group outside the project root and not among its listed worktrees adds a muted `· repo` qualifier naming its repo folder, unless that would repeat the label. Colliding labels use the shortest path suffix that tells the checkouts apart; foreign groups deepen their qualifier by the same rule. When the header runs out of room, the name shortens first, then the pull request number is dropped, then the CI verdict last.

On the right: commits ahead of and behind the trunk with zero counts left out, then lines added and removed, then the trunk marker. The line counts include committed, staged, unstaged, and untracked work, so work that `git diff` does not show still counts. The first marker that applies is shown:

| marker | meaning |
|--------|---------|
| `⟳ main` | a local rebase, merge, or cherry-pick is in progress |
| `✓ main`, with `#N` on the left | the pull request merged; muted, and the commit and line figures are dropped |
| `✕ main` | the pull request closed unmerged; red, and the figures stay |
| `⇉ main` (` main` with Nerd Fonts, `worktree.pr_queue`) | the open pull request is in the merge queue; red when the queue removed it without merging it and it has not been re-armed; a removal outranks a conflict, while queued yields to it |
| `↯ main` (` main` with Nerd Fonts, `worktree.pr_conflict`) | the open pull request conflicts with its base at its current head; amber-orange |
| `⑃ main` | the pull request is open |
| `✓ main`, no `#N` | no pull request, and the trunk already contains the work: safe to remove |
| `≡ main` | pristine: a clean tree with no commits of its own, at the trunk's tip |
| `⑂ main` | a plain branch |

Pristine and merged headers show the marker alone. The trunk's own checkout shows no marker, only its commit and line figures. RimZ resolves the trunk per repository from `origin/HEAD`, then `main`, then `master`, preferring a local branch over `origin/<branch>`; set a repository's default branch with `git remote set-head origin <branch>`.

The group that holds the selection is drawn as a lane: a dim `▎` down its left edge, `🮇` down its right, and a dotted seal across its header. Inside it the selected card has bright `▌` and `▐` spines over a recessed background, subagent entries included. Other groups have a blank gutter and a header without the seal. With no live selection, no group has a lane, spines, or a header seal. Previous selections can stay held open; other cards rest at their configured density. Expanded density still lists delegation entries; where a delegation header is shown, its override still controls the entries.

No selection, compact cards:

```
 ⌘ query-engine

 ◎ 0                                  ◇ 0 ↘ 0 ↗ 0 ◌ 0
 ¤ 2                                            $0.00
 ────────────────────────────────────────────────────
 ? 0   ! 0   ⏸︎ 0   ✓ 0                ⢿ 0   ☾ 0   ○ 2

 ⑂ root · main · forge
 ○ planner · Opus
 ○ coder · Opus



 ────────────────────────────────────────────────────
  W: ◎ 0  ◇ 0 ↘ 0 ↗ 0 ◌ 0                       $0.00
  M: ◎ 0  ◇ 0 ↘ 0 ↗ 0 ◌ 0                       $0.00

                                           ? for help
```

```
▎⑂ root · main ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄🮇    ← selected group: lane spine and dotted seal
▌? claude                                              ▐    ← selected card: bright spine on both edges
▌  permission                                          ▐
▌  ▢ ──────────────────────────────────────  0.0%      ▐
▌  ▤ 0                                                 ▐
▎⣾ codex · GPT 5.5 · 257k/286k                         🮇    ← same group, not selected
▎  add tests                                           🮇
▎  ▢ ──────────────────────────────────────  0.0%      🮇

 ┄ external ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ ? 1     ← panes with no channel and no known place, with its own ? and ! count
 ? claude
   Deploy staging?
   ▢ ──────────────────────────────────────  0.0%
```

Panes with no channel or known containing place (scripts, CI, stray shells) collect under the dim `external` divider, after active project groups and before the inactive chip. An agent launched outside the project groups at its own checkout's root, or at its directory when no repository holds it. An agent's git root can make a foreign place outside the project; shells beneath it join that group. The external divider keeps a `? n` or `! n` count so an untethered ask still shows.

A room opened on a plain directory groups git-backed agents by their checkout, each under a full header. The panes the directory itself holds sit under a bold `root` header, the root's channel, with no glyph or git figures, because a plain directory has no trunk to compare against.

```
▎⑂ query-engine · main ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ ⇡2  +12 -3🮇    ← a checkout inside the directory: full header
▌⣾ claude                                              ▐
▌  db migrate                                          ▐
▌  ▢ ──────────────────────────────────────  0.0%      ▐
▌  ▤ 0                                                 ▐

 root                                                       ← the directory's own group: name only
 ○ zsh
```

A group with one staged team and a readable worktree `.rimz/team/blackboard.md` containing a `Stage:` line gets a pipeline line heading the team's own block. It follows the workflow section, when present, and precedes the team's cards; other cohort blocks follow, then solo cards and process rows. Cohort members keep launch layout order, even when asking or failing; other rows keep attention rank. Blocks without a pipeline sort by earliest pane creation, missing last, then cohort name. This partition fills the six-row cap before idle solo rows. The team's members must identify one worktree:

```
▎⑂ pipeline ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄🮇
▎  forge ● ● ◉ Implement 47m ○ ○                  47m🮇
▌⣾ planner                                           ▐
```

The team badge leads, followed by the track; a stage outside the declared pipeline has no track and shows ` · ` between the badge and its name. The dots follow declared stage order: passed, current, then future, with the current stage's name immediately after its dot. Passed dots are green and future dots are muted unless already reached this run, in which case they are yellow: the shape says not done, the color says been there. Flipping backward moves the current dot back and warms the dots it left behind. At `Done`, every dot is passed and the last becomes the green done seal, followed by `Done` to keep the meaning visible without color. A board stage outside the declared pipeline shows its name without a track. The current dot and stage name take the visible stage owner's status color and animation phase, or stay muted when that owner has no visible card. The line itself adds no attention. An unfinished stage with a resolved owner and only idle or successful members, with no attention from their current children, raises `!` on the owner after `[agents.attention] stage_stalled_after_secs` (default 20 minutes) without member activity or a stage flip. Its error line reads `stage <Stage>: nothing running <age>`, with the usual unread and notification behaviour.

Without color there is no revisit cue; a forward re-entry warms nothing to its right.

[`harness.stall_nudge`](../guide/configuration.md#stalled-team-nudge) (on by default) adds no visual state: on the first pass carrying that stuck-stage mark, it queues one notice to the last-active teammate per unfinished stage visit, only with no pending wait or real message. A turn the notice starts restarts the `!` window as any real turn does; keep-warm pings do not.

The stage duration sits immediately after the stage name, such as `Implement 4h12m`; the run total alone is pinned right, such as `4h51m`. Both are muted, without a clock face or slash. Below an hour a duration uses one whole unit (`45s`, `18m`); from an hour it uses two scaled units (`1h00m`, `4h12m`, `1d02h`). An unknown stage time leaves just the name; an unknown total leaves the right side empty. At `Done`, only the frozen total appears. The stage clock sums every visit to the current stage since the run started, counted from parseable entries in the board's `## Progress` (or `## Progress log`) ledger, including an `opened` entry. A backward flip resumes the stage's accumulated time; a same-stage re-flip changes nothing. The total starts at the first parseable ledger entry (or the latest flip out of `Done`, which also clears earlier visits) and runs until now, or until the last `-> Done` entry at `Done`; a `Done -> Done` re-flip does not move the stop. On a RimZ-written board the stage time never exceeds the total. A missing or future start omits that duration, and `Done` without a valid stop omits the clock. If a hand-edited `Stage:` disagrees with the ledger's open stage, the stage clock is absent. Clicking the line focuses the visible stage owner's pane, otherwise the first actionable team member, otherwise the group's first visible row.

### Workflow strips

A strip belongs to a workflow run that has not ended. The run keeps its worktree group, header, PR, CI and queue facts even between steps with no pane. Each live run draws its own strip, so two runs in one checkout draw two. The strips head the workflow section: header, workflow strips, the named step's card, team strip, team cards, other cohort blocks, then solo cards and process rows. A team without live panes leaves no cards behind. When the run ends, its strip disappears; a group with no rows disappears with it unless its PR is open. A loop task's own fire, the run of its command, draws no strip and keeps no group: an agent its command launches shows as an ordinary card in its lane, and the run itself shows in `rimz loop list` and `rimz loop show`.

```text
 ⑂ merge-lane ✓ #91                            ⇉ main
   land ◉ merge queue watching 23m                25m
```

The strip names the workflow, then `◉` and, in bold, the summary of the step it names: the agent or team step whose agent is asking you, else the oldest open step. A word follows for what that step waits on: `asking`, `due`, `held`, `starting`, `running` (a command or an agent), `watching`, `sleeping`, or `calling` (a called workflow). Then come how long that step has been open, `+N` for the run's other open steps, and the run's age pinned right. A run with no open step reads `running`.

With the named step's card in the group, the mark and summary use that card's status tone and animation phase and leave the word to the card. Otherwise the mark and summary use a static running tone, or a waiting tone while the step asks, and `asking` takes the waiting word's yellow.

The strip adds neither a selectable row nor attention. Clicking it focuses the named step's card when one is shown; otherwise it does nothing. A group with no rows has no lane selection, row ordinal, header jump, or unread reminder, and keyboard row navigation skips it. Its header drops churn before shortening its name. Its open PR still contributes to `⑃ N`, and that lens shows the group, counting it once; status and unread lenses exclude it. Search matches its label, qualifier, team, PR number (`#91`), or workflow name, and counts a rowless match once.

On narrow panes, the first fitting shape drops the run's age, then the `+N` count, then the workflow name, then the step's time, and then ellipsizes the summary. The mark and the word never shorten.

A live deployed workflow run keeps its group out of the inactive section, landed or unlanded, with members or rowless. When the run ends, a group with members returns to the ordinary quiet window on its members' clocks, and a rowless group disappears; an open PR holds either, as below. The six-row cap and the header fold still apply to a group with a live run.

An open pull request, drafts included, does the same for its worktree. A listed worktree whose PR is open keeps its group, header, PR, CI, conflict and queue facts with no run and no pane, and a group with members stays out of the inactive section however long it has been quiet. It follows every rule above for a group with no rows, without a strip. When the PR merges or closes, a group with members returns to the ordinary quiet window and a group with no rows and no live run disappears; removing the worktree removes it too. A PR whose branch has no worktree in the room, and the main checkout, keep no such group.

### Row cap and inactive groups

A group shows at most six rows in their section order, folding excess idle cards and process rows, including not-tracked rows, behind a dim `+K more`. Click it to show every row, and click `− less` to fold them again. The unfold survives focus changes and layout-hold expiry; it clears when you fold it or no row past the cap can hide. Working, waiting, failed, paused, done, unread, and selected cards are never folded. When only process panes remain hot, the first hot process row is also exempt, but cooled shells are not. While a filter is active the cap is off, and rows and groups that do not match are hidden.

```
 ⑂ root · main
 ○ codex
 ○ codex
 ○ codex
 ○ codex
 ○ codex
 ○ codex
   +3 more
```

A group becomes inactive once its latest agent launch or non-keepalive prompt is more than an hour old if landed, otherwise more than a day old. Running, asking, failed and parked members, live workflow runs, and open pull requests block folding; unread rows block unlanded groups only. The main checkout and external groups never fold. Landed means a merged or closed PR or work merged into trunk, with a clean or unknown tree state. A dirty merged tree uses the unlanded window. Process-only groups use their latest activity instead of launches and prompts. Every inactive group with an agent collapses to its header and a two-line receipt:

```
 ↩ merged-work                                   ✓ main
 ▸ rimz  ✓ planner  ✓ coder  ✓ reviewer           $4.02
   ◇ 1M ↘ 300k ↗ 80k ◌ 900k · 75%                    2h
```

The first line lists the team name when the members share one, each member's final status and name, `+n` for members and shells that do not fit, and the group's lifetime cost. The second shows its lifetime tokens and cache hit, with time since the latest agent activity pinned right. This compact age is always present, plain and muted without a glyph, even under five minutes (`30s`, `12m`, `2h`). Cache pings do not move it, and process activity counts only in groups without agents. Cost and tokens cover every session the team ran in this worktree, resumed sessions and subagents included; the sidebar shows no work-time figure. When the line is too narrow for one member it reads `▸ +K done`.

Click a member's name or status glyph on a folded group's first receipt line to show the cards and focus that member's live pane, bringing its card into view. Clicking anywhere else on the receipt, or its folded header, does the same for the first receipt member. A member without a live pane opens the cards without moving focus. The cards stay unfolded through focus changes and layout-hold expiry until you fold the expanded header, close the inactive peek, or the group leaves the roster or has nothing left to fold. Focusing any member also shows the cards, in place without changing fold membership or count. Without a user unfold, newly inactive groups with members stay out while selected, focused, or held by the layout freeze; they fold on the first pass after those holds release. Revival is immediate, even during a freeze. The expanded header only folds a user unfold; it does not move focus. A header click on cards revealed only by focus, a layout hold, or a filter leaves that reveal unchanged. The done lens excludes results in inactive groups. Each revealed card shows that member's lifetime cost, so the cards add up to the receipt. A single-agent receipt uses the same status-and-handle chip; until lifetime totals arrive, the receipt pins the hidden agents' current session costs instead. A group with only process rows stays open.

Inactive groups follow all active project work and `external`, at the very bottom. At 54 columns, the closed inactive chip replaces their headers and receipts:

```
 ┄ external ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
 ✓ external
   task-external
   ▢ ────────────────────────────────────  0.0%

 ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ [ ▸ 3 inactive ] ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
```

Click anywhere on the chip, or press `z i`, to peek at the first 10 inactive groups in presented order, most recent activity first, without hiding active work. If the receipts it reveals are below the fold, the cards scroll only far enough to show the first receipt in full, keeping the chip on screen. When the chip and receipt cannot fit together, the chip pins to the top of the card view and as much of the receipt shows as fits. Receipts already in view leave the viewport still. Toggle again to close it and bring the chip back into view; the selection never moves. Closing resets the page count and folds the inactive cards opened through receipts, except those still focused or held. Under `NO_COLOR` the chip is reverse video. The peek changes only when you click the chip or press `z i`. Focus changes, receipt jumps, and tab switches keep its pages and unfolded receipts, with the destination showing it open from the first frame. Clients sharing a view share the toggle; splitting across tabs copies it, after which each copy toggles independently. Returning to a continuing viewer rejoins their view. It starts closed for a new view or host restart. Open groups remain collapsed to receipts until revealed:

```
 ┄ external ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
 ✓ external
   task-external
   ▢ ────────────────────────────────────  0.0%

 ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ [ ▾ 25 inactive ] ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄

 ↩ old-01
 ▸ ○ inactive-a
                                                   2h

 ↩ old-02
 ▸ ○ inactive-a
                                                   2h

 ↩ old-03
 ▸ ○ inactive-a
                                                   2h

 ↩ old-04
 ▸ ○ inactive-a
                                                   2h

 ↩ old-05
 ▸ ○ inactive-a
                                                   2h

 ↩ old-06
 ▸ ○ inactive-a
                                                   2h

 ↩ old-07
 ▸ ○ inactive-a
                                                   2h

 ↩ old-08
 ▸ ○ inactive-a
                                                   2h

 ↩ old-09
 ▸ ○ inactive-a
                                                   2h

 ↩ old-10
 ▸ ○ inactive-a
                                                   2h
   +15 older
```

If more inactive groups remain undrawn, a muted `+K older` line follows the last drawn one at the end of the body. Click it to reveal the next 10 without moving the viewport or selection. Focused, held, individually expanded, and process-only groups also draw beyond the page, and K counts only undrawn groups. Closing and reopening starts at 10 again.

The counts are groups, not agents. `M unlanded` is information, not a filter, and is omitted when M is zero. Every cell of the line toggles the same peek. A focused or held group stays visible below the closed chip without changing the count; process-only groups also stay visible. Any filter or a search suppresses the chip and reveals matching cards uncollapsed, but the done lens never matches inactive groups. Unread results there remain reachable through `f u`; `n` and `N` skip hidden cards, while the actionable `↑/↓ N need you` banner is unchanged. `rimz sidebar frame` starts closed; `--expand` opens the chip and every card without a page cut or older tail; each card still lists at most ten finished delegation entries (subagents, launched entries, and, with an empty current round, finished booked launches). On narrow panes the breakdown drops first, then the label, preserving `[ ▸ N ]`; at widths too small for that frame, only the count remains.

A folded inactive group hides its pipeline line and puts the stage after the team name on the roster line:

```
 ⑂ pipeline
 ▸ forge · Done  ✓ planner  ✓ coder
                                                   0s
```

Expanding the group restores the pipeline line. Cohort blocks keep layout order, including asks and failures. Among other rows, asks and failures lead, newest attention first. Calm solo cards and process rows follow together in hot, cooling, and archived bands, newest order stamp first within each. An in-place launch inherits its shell's stamp; an attention-zone crossing still restamps the card. Process rows cool from the pane's first sighting; after an agent exits, they keep its last-activity clock if its card had cooled or archived, otherwise they age from the exit. Busy work never renews this clock. Groups holding asks or failures lead by urgency, then the main checkout, including when it has no agent. Other active groups put unlanded work before landed work, even when landed members are running. Within each set, groups sort by their newest agent launch, newest first; groups without agents follow by newest pane creation. At equal urgency within an active tier, unlanded groups lead landed ones, and groups with rows precede groups without rows within each set. Those sort by their oldest run's start, newest first, and groups that only an open pull request holds follow by name. Inactive groups with rows sort by latest agent activity, newest first, regardless of landedness. Read state never changes row order. The rules are in [how the column is ordered](../guide/sidebar.md#how-the-column-is-ordered).

## The provider dashboard

Provider budgets belong to an account, so they sit in a fixed panel at the bottom instead of on the cards. Each provider gets one block, for the account the room launches under; sessions still running on another account count toward none. Pi can use several backing credentials under that account: its block follows the selected Pi card's credential, in tabs and in stacked mode, while sessions, tokens, and spend stay whole-account. Without a Pi card reporting a known credential selected, it holds this view's last selected credential while available, then uses the provider found by the account check. If nothing is known yet, the header and stats remain without a plan or budget row. A provider whose account has metered budgets or recorded usage keeps its block even when none of its sessions runs in this room, and RimZ refreshes its budgets between turns.

```
 ─── Claude ──── Codex ────────────────────────────────

           Claude Max · v2.1.169                   ⇅ rc
  ▐▛███▜▌  ◎ 53  ◇ 16M ↘ 13M ↗ 2M ◌ 198M        $188.88
 ▝▜█████▛▘ 5h  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱▱ ↻  1h47m
   ▘▘ ▝▝   7d  ▰▰▰▰▰▰▰▰▰▰▰▰▰╱▰▰▰▰▰▰▱▱▱▱▱▱▱▱▱▱▱ ↻  5d22h
```

With `provider_tabs = "auto"` (the default), two providers stack and three or more share the panel under a tab rail, one block at a time. The selected card's provider takes the first tab and is the active one. A process row keeps the last agent's provider there, and the first provider in order takes it only when neither is available. The rest follow in rank order, or in `provider_list` order when it is set, and the rail stops at the first tab that does not fit, so on a narrow pane a lower-ranked provider's tab can stay hidden until you select one of its cards or pick its tab. `←`, `→`, or a click picks a tab by hand until you select a card of another provider. A pick highlights its tab where it sits, and `←` and `→` step along the rail and wrap; a pick of a tab the rail hides takes a place after the tabs that still fit beside it. Under `NO_COLOR` the active tab is marked `┤ Claude ├`. `[theme.display]` sets tabs or stacking with `provider_tabs`, the providers and their order with `provider_list`, and the most stacked blocks with `max_provider_blocks`, 3 by default ([theming: display](../guide/theme.md#display)). By default providers with sessions in this room come first, then the recently used, then the recently logged in.

| line | shows |
|------|-------|
| header | In tabs: the plan, then the version. Stacked: the provider and version, then the plan. The version reads `v?` until a source reports it, and the plan is absent until the account names one or while subscription access is lapsed. `⇅ rc` and the reset-credit marker (`⟳ N` where RimZ redeems, `▬ N` where you do, then the nearest expiry) sit on the right; a lapse suppresses reset credits too. Where the line cannot hold everything, an expiry a week or more out drops first, then the version; once the version is gone, that expiry comes back if it fits beside what remains. |
| stats | `◎` sessions in the [spend window](#the-cockpit), the `◇ ↘ ↗ ◌` tokens with cache creation counted in `↘`, and the provider's spend. A provider with no usage history keeps the row: `◎` counts its sessions active in this room, and the token and dollar slots show `–`. |
| budget rows | the two shortest time windows (or the sole window), with a label, bar, and reset countdown; a longer spent cap shows alone, or leads usable extra usage. Named-quota accounts draw every enforced quota and bypass those substitutions. Lifted windows appear only when no enforced window remains. While lapsed, one bold alarm row replaces every bar |

An emblem taller than the stats and bars (counting at most three of those rows) raises one row into the header, or the spacer in wide stacked blocks. Three-row emblems with one bar save a line; two-bar blocks keep their layout. Four-row emblems keep their existing crest and three body rows; two-row emblems already fit a one-bar block.

Stacked blocks (`provider_tabs = "never"`):

```
 Claude v2.1.169 · Claude Max                      ⇅ rc

  ▐▛███▜▌  ◎ 53  ◇ 16M ↘ 13M ↗ 2M ◌ 198M        $188.88
 ▝▜█████▛▘ 7d  ▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱ ↻  5d22h     ← spent: empty track, red on screen
   ▘▘ ▝▝   ex  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱      $43     ← paid extra usage, $43 left

 Codex v0.137.0 · ChatGPT Pro 200        ⟳ 2 · 3h  ⇅ rc

  ▗▛▀▀▀▜▖  ◎ 42  ◇ 16M ↘ 15M ↗ 1M ◌ 272M        $288.88
 ▐█ ▜▖  █▌ 5h  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰              ← not started: full bar, no countdown
  ▝▀▀▀▀▀▘  7d  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱▱▱▱▱▱▱ ↻  3d19h     ← running

 Pi v0.80.6 · OpenAI API
  █▜███▛█
 ▝▜▛▀▀▀▜▛▘ ◎ 19  ◇  8M ↘  7M ↗ 1M ◌ 142M        $420.42
  ▝▘   ▝▘  api ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰ ∞            ← API key with no budget
```

### Budget bars

A bar's filled part is the budget left, and the spent part is drawn one step quieter than the labels beside it so the budget left leads. Every bar starts and ends on the same columns, so the rows compare at a glance.

Where the context meter paints in pixels ([theming: display](../guide/theme.md#display)), each bar is one continuous slanted pixel bar in the cells of its `▰▱` text bar: the budget left solid, the spent part a solid strip three quarters of the bar's height in the quieter tone, and the cut between them at the reading's whole percent, where the strip meets the fill's slanted edge, so a few percent spent is visible on a full bar. A spent bar is the whole strip in a dimmed red, quieter than a red fill, an unknown reading the whole strip in the quieter tone, and a full or `∞` bar solid. The text bar keeps its red `▱` track at 0 left. A model's `╱` tick is a slanted line at its exact percent and a `╎` ceiling a dashed upright mark, each in its text tick's color and drawn even where the text bar would let one cell hide the other. A bar the pixel path cannot match keeps the text bar in the same cells: a theme that overrides a mana glyph, a terminal without truecolor or `NO_COLOR`, and a frame with no free image id.

### Provider logos

On the same pixel path, each block draws its provider's logo in the emblem column instead of the text emblem: a mark three rows tall, centred across the column and on the block's detail lines (the header when it holds the emblem column, the stats, and the budget rows). The size and the centring follow the part of the SVG that paints, not its canvas, so a transparent margin changes neither; a mark wider than the nine columns at three rows is drawn as wide as the column and shorter, its shape kept. With an even number of detail lines the mark sits half a row lower inside a four-row box. Beside one or two detail lines the box reaches a row above them and a row below. Where the block has no blank line there it gains one, so such a block can be up to two lines taller than its text frame; from three detail lines up the box stays within them. The logo is the shipped mark, or the SVG `[theme.providers.<kind>] logo` names ([theming: provider logos](../guide/theme.md#provider-logos)); a mark without colors of its own takes the brand color. Below, `▒` marks the logo's image cells, and each `▰` bar stands for the pixel bar painted in its cells:

```
──────────────────────────────────────────────────────
Claude v2.1.158 · Claude Max

▒▒▒▒▒▒▒▒▒ ◎ 12  ◇ 498k ↘ 434k ↗ 64k ◌ 68k        $3.50
▒▒▒▒▒▒▒▒▒ 5h  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰ ↻  <reset>
▒▒▒▒▒▒▒▒▒ 7d  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰ ↻  <reset>
```

Stacked blocks each draw their logo, tabs draw the active block's, and in pet mode the active block draws it beside the pet. A block keeps its text emblem off that path (no kitty graphics client, `pixel = "off"`, or a frame that holds no image slot, except the empty box described below), when its brand color does not resolve to truecolor (an indexed theme, `NO_COLOR`, or a brand with no truecolor value), when your theme overrides a mana glyph, and also when you set an `ascii_art` override and no `logo`, when the kind has no shipped logo (a plugin), when the pane is too narrow for the emblem column, while the logo is still loading, when your `logo` file cannot be used and there is no shipped one, and when every logo image id is taken. A sidebar drawn while it shows no image (a hidden tab's sidebar, or one the host has not yet seen on a client's screen) still lays out the rows a loaded logo takes and leaves its box empty, so the frame it shows matches the frame it draws once the logo appears.

A lapsed subscription keeps the historical stats but removes the plan label and replaces all bars with one bold alarm row. An API-billed login never shows this alarm. The header uses the account's valid display label or its name (here `work`), and the row names the product alone. The first-seen local timestamp is truncated with the row at narrow widths, never wrapped:

```
────────────────────────────────────────────────────────────────────────────────────────────────────
Claude · work v2.1.158                                                                          ⇅ rc
 ▐▛███▜▌
▝▜█████▛▘ ◎ 12  ◇ 498k ↘ 434k ↗ 64k ◌ 68k                                                      $3.50
  ▘▘ ▝▝   plan lapsed · no Claude access · since <first seen>
```

| you see | meaning |
|---------|---------|
| `plan lapsed · no Claude access · since …` and no bars | Claude Code subscription access was rejected, never an API-billed login running out of credit. The header has no plan label, and the timestamp is when RimZ first saw the rejection, in local time. A successful usage read clears the lapse; it does not age into an unknown track. |
| a partly filled bar and `↻ 1h47m` | The window is running. The fill slides from green through gold and amber to red as it empties. |
| a full bar and no countdown | The sliding window has not started: its clock starts at your first token. Fixed periods, including billing months, count down even with no usage. |
| an empty track, all red | The window is spent. |
| a short window painted spent while a longer one is spent | The longer window gates it: a spent `7d` makes `5h` unusable until the `7d` resets, so `5h` shows red with no countdown whatever its own reading. Only an account that also has named quotas draws this row; with time windows alone the spent `7d` shows by itself and `5h` has no row. |
| a faint empty track and no countdown | The reading is unknown: RimZ holds only a cached reading whose window has since reset, or the provider has not reported its windows yet. |
| a full bar and `∞` | No limit applies: an API-key or Claude Console login without a counting monthly cap or display ceiling, or extra usage with no limit or balance figure. Unlimited named quotas and lifted limits also draw this bar, but only when no enforced window remains. |
| an `ex` row | Paid extra usage on accounts with only time windows, shown while an included window is spent and extra usage is available: the longest spent window comes first, then `ex`. The figure is dollars left, never the budget size. With a limit the bar drains; without one a positive balance draws full. Reported unlimited extra usage draws full with `∞`, whether or not a display ceiling is set. There is no `ex` row when the provider reports nothing, extra usage is off, or no dollars are left. Without usable extra usage, a longer spent window shows alone (only `mo` when the month is spent), since it leaves every shorter window unusable. Dollar figures on `ex` and `api` floor: cents below $10 (dropping `.00`), grouped whole dollars below $100,000, whole thousands below $1 million, then millions with one decimal. |
| an `api` row | An API-key, Claude Console, or unmetered platform-grant login. A counting `/month` account cap drains against your history pool's spend since 00:00 UTC on the 1st, with the dollars left on the right; raises enlarge the bar's cap. Without a monthly cap, a display ceiling drains against 30-local-day spend; without either, the bar is full and reads `∞`. A daily cap does not replace that display ceiling. Stale month spend paints an unknown track until refreshed; a pool with no spend this month shows the full cap left. The `api` row reports local spend projections rather than the provider's wallet balance. |
| a `bal` or `bns` row | A display-only prepaid wallet balance below `api` for unmetered sign-ins whose provider reports wallet balances (DeepSeek platform grants). `bal` shows normal (topped-up) balance and `bns` shows granted (bonus) balance only when positive, each in its own currency (`¥` for `CNY`, `$` for `USD`, or `<CODE> ` for other codes, no FX conversion), in reported order. Positive amounts draw a full bar and zero or negative amounts draw an empty track; compact values floor to fit the 8-cell column (`<¥0.01` for tiny positive amounts, `-¥0.01` for tiny negative amounts). |
| `cr`, `bld`, `dep`, and other names | A quota the provider or a plugin names, such as Copilot's AI credits. Named quotas are independent: one spent quota does not mark another spent. A named quota with no reported length shows its reset in a quiet tone. |

The color of the `↻` glyph beside the countdown shows your pace. It is neutral when the current burn rate lasts to the reset, slides through gold and amber to red as spending outruns the window, and cools toward green when spending runs well under pace, once 40% of the window has passed. The stops are `[theme.display.budget_bar.burn_rate]` ([theming: display](../guide/theme.md#display)).

A model's own cap inside a window draws as a `╱` tick on that window's bar instead of a row. The fill and the tick use different scales: the fill is the window's budget left, and the tick's position is the share of the model's cap left, across the full width of the bar. Only exactly 0% reaches the left end and only exactly 100% reaches the right. The tick's color follows the model's share, and it has no label or countdown. In [the whole frame](#the-whole-frame), the `7d` bar has about 65% left while the tick near 42% says the model's weekly cap is closer to spent than the window. A spent or gated bar draws no tick; the model's reading returns with the parent's reset. An unknown reading or an unlimited row has no tick.

A longer allowance can cap a shorter bar before that bar empties. When the provider reports comparable amounts, `╎` marks the tightest longer allowance on the shorter bar's scale: a monthly remainder equal to a third of a week's allowance puts a tick at one third of `7d`. It appears only below what the bar shows left, uses that share's budget color, and has no countdown. Tiny remainders stay off the left edge; if a model tick shares its cell, the ceiling wins. Percentage-only providers keep their existing bars and model ticks.

Here the month's remaining allowance is one third of the week's limit, below the week's 80% remaining but above the short window's remaining allowance. Only `7d` gets the ceiling:

```
────────────────────────────────────────────────────────────
Qwen v1.0.0 · Alibaba Coding Plan

 ▐▀▀▀▀▀▌  ◎ 12  ◇ 498k ↘ 434k ↗ 64k ◌ 68k              $3.50
▐█ ▘ ▘ █▌ 5h  ▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱▱▱▱▱▱ ↻  1h00m
 ▝▀▀▀▀▀▘  7d  ▰▰▰▰▰▰▰▰▰▰▰▰╎▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱▱▱▱ ↻  1h00m
```

A block header counts banked Codex reset credits or Claude limit resets beside a glyph that says who redeems them, and is absent at zero. `⟳` means RimZ does: the account is Codex or Claude and its [auto-redeem](../guide/loops.md#auto-redeem) level is `gain` or `paced`. It is green when auto-redeem would spend a credit if the longest window ran dry and parked an agent right now (or no natural reset is known to wait for), and muted when the fleet would wait for the reset instead. When the reset is nearer than `harness.auto_redeem.min_gain` and the nearest credit outlives it by a day, it stays muted until then. `▬` means redeeming is yours ([`rimz accounts redeem`](../reference/cli/accounts.md#redeem)): an account at level `rescue`, where RimZ still rescues a credit in its last 30 minutes. It rests in the body tone. It turns green (redeem soon) when the longest window has under 10% left and a credit would be worth spending once it runs out. It turns green and bold, count included (redeem now), when a window is dry and the same rule auto-redeem follows says to spend, or when the credit a redemption would spend expires within a day on an account that has used a window it clears. A Claude account lights only when the cached claim facts show the provider would accept the redemption; a credit usable only at the limit waits for a dry window, and anything the cache does not know leaves the marker at rest. Pi and OpenCode accounts using Anthropic show the banked count at rest and never light: nothing links them to a Claude login. The nearest credit's expiry follows the count at any distance, floored to one unit (`· 23d`, `· 6d`, `· 14h`, `· 29m`). From a week out it is muted. Within a week it heats from green to red on `▬`, and deepens from the body tone to green on `⟳`. The marker holds still in every state but one: while redeeming now is worth it and an agent on that account is stopped on a limit, its glyph alone breathes from green to the body tone and back, bold held, about every three and a half seconds. `[theme.animations] redeem_breath = false` and a terminal without colour hold it still. The Nerd Font glyph set draws the two as `󰁪` and ``.

How budgets are read, cached, and refreshed is in [provider internals](../internals/agents/providers.md).

### Pets

With `[theme.pets] enabled = true`, the active block narrows and an animated companion with a caption sits at its right edge. It draws as pixels where the terminal supports kitty graphics (15 by 9 cells) and as cell art otherwise (18 by 9 cells). It is hidden under `NO_COLOR` and when the pane is too narrow. See [pets](../guide/pets.md).

### Narrow panes

The pipeline reserves the whole run total, then admits the first shape that fits: track, name, and stage time; track and name; name and stage time; or an ellipsized name. The team badge fits only beside a drawn track or an undeclared stage and drops first. Stage time can reappear after the dots drop; dropping a declared track never buys the team badge back. The name keeps two cells beside an admitted total, and neither duration nor track draws partially.

As the pane narrows, a block drops the input and output token split, then the version text. Below 34 columns the provider emblem, or its logo, goes and the bars run the full width. A pet narrows the block further.

### The fleet store

The last two rows of the dashboard total every provider and every project on this machine's accounts, for the last 7 (`W:`) and 30 (`M:`) local calendar days, including today.

```
  ── Total: ───────────────────────────────────────────
  W: ◎ 420  ◇ 202.9M ↘ 175.1M ↗ 27.8M ◌  5.2B $3,888.88
  M: ◎ 860  ◇ 420.0M ↘ 366.0M ↗ 54.0M ◌ 10.8B $8,666.66
```

Each row reads sessions, total tokens, input including cache creation, output, cache-read, and spend, to one decimal and aligned in columns. The figures come from the agents' transcripts, with Codex's dollars priced from its token counts, and read `$0.00` until something is recorded. They do not animate. On narrower panes the dollars move to a third row, `W: $...` on the left and `M: $...` on the right, and the token rows drop the input and output split when they must. How the totals are computed is [Token Insight](../guide/insight.md#how-the-numbers-are-calculated).

## Bottom chrome

The footer is always the pane's last line, and every sidebar message is a chip on it. Nothing renders below the footer. The cards give up space before the dashboard or the footer do, so neither scrolls away.

```
 zᶻ away                 ? for help
```

| mark | when |
|------|------|
| `⇄ 210ms`, `⇄ 210ms 15%` | an SSH room's round-trip time, with probe loss added above 10% |
| `⇄ …`, `⇄ stale` | the SSH reading is warming up or stale |
| `⧗ stall mem 34% · cpu 81%` | machine/container resources stalling on the room host; absent when none is tripped |
| `mem 6%↓` | a fading stall item, muted instead of bold amber |
| `⚠ drainer down 40s: coder · 2 settings skipped` | sidebar notices and warnings in one `⚠` group, chips joined by `·`; absent when none applies ([notices and alerts](#notices-and-alerts)) |
| `zᶻ idle`, then `zᶻ idle · 17m` | no human input for `[sidebar] afk_after_secs` (15 minutes by default), on both backends once an input timestamp is known; minutes are added after the first minute |
| `zᶻ away` | no terminal client is attached |
| `? for help`, `?` | help at the right edge, shortened or dropped when the line is crowded |

The SSH anchor takes the left edge, followed by the stall badge, the `⚠` notices group, and the presence badge, with two cells between groups. Help stays pinned right with at least a two-cell gap. The anchor's color runs from green through yellow and amber to red, bold at the worst, and stays neutral until the link has a first reading; stale readings are muted. On both backends, `afk_after_secs` also bounds retention of departed clients' sidebar views ([configuration](../guide/configuration.md#sidebar-rendering)).

Stall figures are Linux PSI's `some` averages: the percentage of time at least one task waited for memory, CPU, or I/O, not how much of the resource was used. An item shows when its ten-second or minute average reaches 10% for memory, 50% for CPU, or 25% for I/O. The figure is the current ten-second average, rounded to a whole percent. Below 80% of its threshold it fades with `↓`; it clears when both averages fall below the threshold. Active items come first, then fading ones, with memory, CPU, I/O in that order within each group. The lead and active figures are bold amber; fading items are muted (dim under `NO_COLOR`). Unavailable readings contribute no item.

As the pane narrows, the footer steps through thirteen shapes: full, presence drops, help shortens to `?`, a healthy or warming SSH figure becomes bare `⇄` (bad-link figures and `stale` never drop), every notice chip takes its short form, help drops, stall items after the first collapse to `+cpu` for one hidden item or `+N` for several, notice chips after the first drop from the right one at a time into `+N`, the stall overflow tag becomes numeric even for one item, the word `stall` drops while `⧗` stays, the notices group collapses to bare `⚠`, the stall badge collapses to bare `⧗`, and finally the line clips at the right edge. `?` returns whenever it fits beside a later shape. An active `sidebar degraded` alarm replaces the normal footer badges and chips until the room can be read again.

### Paste upload row

While a paste or file drop sent through [`rimz remote connect`](../guide/remote.md) uploads into the room, one row sits directly above the footer: the upload glyph, a bar filled to the share of bytes the host has received, and the key that cancels it.

```
 ↑ ▰▰▰▰▰▰▰▰▰▰▰▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱▱ (⌃V cancel)
                                   ? for help
```

A failed upload adds no row: it shows `⚠ upload failed` as a footer chip for eight seconds, with the full reason in `rimz doctor` ([troubleshooting](../guide/troubleshooting.md#a-paste-upload-failed)):

```
 ⚠ upload failed                   ? for help
```

The bar moves only when the host records more bytes, at most about four times a second, and never between paint ticks. It is the pixel bar where the provider dashboard draws pixel budget bars, and the `▰▱` text bar anywhere else. As the pane narrows, the `(⌃V cancel)` hint drops before the bar shrinks below four cells. The running row unfolds a footer folded into the dashboard, and an active `sidebar degraded` alarm hides it with the dashboard. A transfer whose host receiver stops reporting for ten seconds drops its row.

### Notices and alerts

Every notice sits in one `⚠` group on the footer line, between the stall badge and presence, with chips ordered by urgency and separated by a faint `·` seam. Warning and failure chips wear amber (`caution`), key refusals wear `muted` (dim under `NO_COLOR`), and skipped settings wear dim `muted`. The lead `⚠` wears bold amber whenever any warning or failure chip exists (including one collapsed into `+N`), and dim `muted` when only a refusal or skipped settings exist. Chips keep a footer folded into the dashboard folded, sharing the dashboard block's width beside a pet. Clicking a chip does nothing. Every fault chip's full reason and fix live in `rimz doctor`, and the help overlay carries `⚠ notices   rimz doctor` as its last line.

| chip | short form | tone | when | clears | guide |
|------|------------|------|------|--------|-------|
| `close failed`, `commands failed`, `new agent failed`, `repeat failed`, `reopen failed`, `focus failed` | same | amber | a spawned sidebar key (`dd`, `:`, `o`/`O`, `.`, reopen) exited nonzero (or `dd` wrote a refusal to stderr), or a focus jump failed | next key or `Esc` | [A sidebar key failed](../guide/troubleshooting.md#a-sidebar-key-failed) |
| `no card to close`, `no work pane here`, `no previous card`, `previous card left`, `slot N empty`, `nothing needs you`, `needs-you already on`, `no visible cards` | same | muted | a sidebar key or `rimz sidebar` card command refused on the active view | next key or `Esc` | none |
| `upload failed` | same | amber | a `rimz remote connect` paste or file drop failed | 8 seconds | [A paste upload failed](../guide/troubleshooting.md#a-paste-upload-failed) |
| `drainer down 40s: coder`, `drainer down 40s: 3 cards` | `drainer down 40s` | amber | an agent's hook drainer has been unreachable for 10 seconds or more | about 3 seconds after reconnect | [The "drainer down" notice](../guide/troubleshooting.md#the-drainer-down-notice) |
| `drain 3m behind`, `drain 3m stuck` | `drain 3m` (`stuck` keeps `stuck`) | amber | the oldest unapplied hook update is over 30 seconds old | oldest pending update under 30 seconds | [The "drain behind" notice](../guide/troubleshooting.md#the-drain-behind-notice) |
| `1 pane stale 8s`, `2 panes stale 8s` | `1 pane stale`, `2 panes stale` | amber | RimZ carried panes over from the last read after a partial multiplexer read | next good read or pane close | [Panes stale](../guide/troubleshooting.md#panes-stale) |
| `pane updates held` | `updates held` | amber | RimZ held back an update that would have emptied rows, dropped a pane frame, or demoted an agent card | next good read | [Pane updates held](../guide/troubleshooting.md#pane-updates-held) |
| `start held: low disk`, `start held: limit check`, `start held: capacity check` (`N starts held: …` for several) | `start held`, `N starts held` | amber | automated starts in this room wait on `[throttle] min-disk`, an unreadable limit check, or a `check_failed` record an older RimZ wrote | next fold after holds clear | [Starts held](../guide/troubleshooting.md#starts-held) |
| `1 setting skipped`, `2 settings skipped` | `1 skipped`, `2 skipped` | dim | the room opened with configuration warnings | `Esc` (per view) or clean start/attach | [Settings skipped](../guide/troubleshooting.md#settings-skipped) |
| `sidebar degraded 8s: <reason>` | `degraded 8s`, `degraded`, `⚠` | red, bold | consecutive snapshot reads failed; replaces the normal footer line | next good read or `Esc` | [The "sidebar degraded" alert](../guide/troubleshooting.md#the-sidebar-degraded-alert) |

Automated starts that wait on a fix emit one chip per cause: `low disk` or `limit check`, plus `capacity check` when a held step carries a `check_failed` record an older RimZ wrote (no start raises it, and the held step replaces it on its next admission retry). Only workflow steps in this room waiting on capacity count. Self-clearing holds add no chip; inspect them with `rimz loop show <name>`, `rimz loop list --json`, or `rimz workflow list`.

```
 ⚠ 4 starts held: capacity check · start held: low disk · 2 starts held: limit check               ? for help
```

At 46 columns the same chips drop `? for help` and shorten:

```
 ⚠ 4 starts held · start held · 2 starts held
```

A [workflow run](../guide/workflows.md) raises no attention notice. Failures take the routes their workflow sets, often to an agent, or end the run; an agent asks in its own pane.

When the room opened with configuration problems, `1 setting skipped` (or `N settings skipped`) appears in dim `muted`. `rimz doctor` lists each skipped setting, its warning, and its fix. Fixing the configuration clears the chip at the next start or attach; an empty or unreadable room record shows none. `Esc` dismisses the chip once no higher layer remains. The chip returns when a later start or attach records a different set of warnings, even one of the same size, and when the sidebar host is replaced (an upgrade reload, a crash, a new session); another client viewing the room keeps it until dismissed there. Dismissing it changes nothing on disk: `rimz doctor` still lists every skipped setting.

`drainer down` and `drain … behind` are independent chips and can appear together. If an agent's hook drainer stays unreachable for 10 seconds, `drainer down` names the card by its displayed label (falling back to `@name` or the provider display name, clipped to 12 cells) or counts `N cards` when several agents are affected:

```
 ⚠ drainer down 40s: coder                                           ? for help
```

```
 ⚠ drainer down 40s: 3 cards                                         ? for help
```

Short reconnects under 10 seconds raise no chip. After reconnect the chip stays for about 3 seconds and then clears with no leftover indicator. When the oldest unapplied hook update is over 30 seconds old, `drain … behind` shows its age, switching to `drain … stuck` once two readings at least 5 seconds apart apply zero frames, and clears as soon as the oldest pending update drops under 30 seconds:

```
 ⚠ drain 3m behind                                                   ? for help
```

Neither drainer chip hides the dashboard, blocks search, or responds to `Esc`, and `rimz doctor` retains the evidence after recovery. Likewise, `N panes stale` and `pane updates held` clear on the next good read and cannot be dismissed with `Esc`.

When two consecutive snapshot reads fail, the active `sidebar degraded` alarm replaces the normal footer badges and chips in bold red and hides the dashboard, fleet totals, and any running upload row. The cards keep showing the last good read, so they may be stale:

```
 ⚠ sidebar degraded 8s: snapshot failed: store not found             ? for help
```

While the alarm is active, `/` does nothing and any open search draft is discarded (a committed search line and the key row stay visible above the footer); `R` reloads the tab, `?` and movement keys keep working, and `Esc` dismisses the alarm once no search or key notice remains (the hidden skipped-settings chip waits for the next press). A key notice raised during the alarm appends after `·` while it fits. As the pane narrows, the alarm drops any key chip, shortens help to `?`, keeps `?` while clipping the reason with `…` down to 8 cells, dropping the reason (`⚠ sidebar degraded 8s`), and shortening to `⚠ degraded 8s`, then drops `?` before dropping the age (`⚠ degraded`) and finally collapsing to `⚠` (letting `?` return beside `⚠ degraded` and `⚠` when it fits). On recovery the alarm clears immediately, with no leftover indicator.

### The help overlay

`?` opens the overlay over the bottom right of the cards. Any key the sidebar reads closes it and is consumed, and so does focus leaving the sidebar. While typing a search, `?` enters a character instead. The overlay lists the keys you configured under `[keys.sidebar]`, so it differs from this frame after a rebind.

```
╭ help ─────────────────────────────────────╮
│ keys                                      │
│   /    search         ✕ Esc   clear       │
│ ↕ j/k  cards/entries  ↕ J/K   worktrees   │
│ ↕ gg/G ends           ↕ ^f/^b page        │
│ ⏎ 1-9  direct         ↕ ^d/^u half page   │
│ ␣ n/N  next/prev      ↕ H/M/L screen      │
│ ⏎ Tab  last card      ⏎ Enter focus/open  │
│ ✉ m    read/unread    ✉ U     read all    │
│ ↔ ←/→  account tabs   ⟳ R     reload      │
│   zi   inactive fold  ↕ </>   width       │
│   za   card fold        zR/zM all groups  │
│   dd   close            :     commands    │
│   o/O  new agent        .     repeat      │
│ ⏎ q    return         ↕ =     reset width │
│   ^l   redraw                             │
│                                           │
│ filter                                    │
│ ? f?   waiting        ! f!    attention   │
│ ⏸︎ fp   paused         ✓ fd    done        │
│ ⢿ fw   working        ○ fi    idle        │
│ ☾ fz   sleeping       ␣ fn    needs you   │
│ ● fu   unread         ≡ F     all         │
│                                           │
│ ▐ alt p sidebar                           │
│   alt g zoom                              │
│ ⚠ notices   rimz doctor                   │
╰──────────── any key to close ─────────────╯
```

## Keys and mouse

These keys work while the sidebar has focus. With native room style, `Alt+p` focuses the sidebar from another pane, and pressing it again returns to the work pane you were last in in the sidebar's tab, on both backends; when the room remembers none, or that pane has closed, it takes the first work pane in the tab. `Alt+g` zooms the focused work pane to fullscreen, from the sidebar zooms that same work pane, and never zooms the sidebar. Both are set by `[sidebar] focus_key` and `zoom_key` ([configuration](../guide/configuration.md#sidebar-rendering)). RimZ room style replaces those chords with a [room keymap](../guide/configuration.md#room-keymap): under the default `rimz` keymap `Alt+p` enters its prefix and `Alt+p z` zooms, and no bundled keymap binds sidebar focus. Use `rimz keys` to see your resolved keymap; the sidebar's help overlay shows the `[sidebar]` chords under either style, even where the room keymap leaves them unbound.

| key | action |
|-----|--------|
| `j` / `k`, `↓` / `↑` | walk cards, their open live-pane or reopenable entries (subagents, awaited agents, launched agents and teams, booked launches), and the `▸ +N done` line, without changing focus; skip other waits and dimmed inert entries; with no selection, select the first card |
| `J` / `K`, `}` / `{` | select the first row of the next or previous worktree |
| `g g` / `G` | select the first or last row |
| `Ctrl+f` / `Ctrl+b`, `PageDown` / `PageUp` | move a page; under tmux's default prefix `Ctrl+b` never arrives, so use `PageUp` |
| `Ctrl+d` / `Ctrl+u` | move half a page |
| `H` / `M` / `L` | select the first, middle, or last row on screen; when that row has left the room since the last paint, the nearest row on screen inward that is still listed, and nothing when none is |
| `Enter`, `l` | focus the selected card or live entry, reopen a closed reopenable subagent or launched solo (`rimz agents resume <session id>`), or list ten more finished entries from the `▸ +N done` line without moving focus, scrolling the end of the pile to the bottom edge, the new entries above it, when the wheel moved that line off screen |
| `1` to `9` | select and focus that room-wide card slot, even if a filter or fold hides it; an empty slot shows a notice |
| `Tab` | select and focus the card you focused before this one; a notice says when there is none or it left the room |
| `n` / `N` | with a committed text search, select and focus the next or previous matching card, wrapping; otherwise jump to the next or previous card that needs you: unread cards oldest first, then read `?` and `!` cards oldest first; a parent turned `waiting` by a subagent targets the live pane of the child its second line names, otherwise the parent's pane |
| `m` | mark the selected card read or unread, without jumping; with no selection, do nothing |
| `U` | mark every card read |
| `z a` | open or close the selected card's subagents and waits |
| `z R` / `z M` | unfold or fold every group |
| `z i` | toggle the inactive peek; opening reveals its chip and first receipt, closing returns to the chip; selection stays put |
| `←` / `→` | switch the dashboard tab to its neighbour along the rail, wrapping, hidden tabs included |
| `<` / `>` | make the sidebar one step narrower or wider in every tab of the room; the width holds through terminal resizes, reloads, and reattaches until the session ends ([width rules](../guide/sidebar.md#setting-the-width)) |
| `=` | return the sidebar to its configured width in every tab of the room, dropping a width set with `<` / `>` |
| `d d` | close the selected card, stopping its agent in the pane it is in now, as [`rimz sidebar close`](../reference/cli/sidebar.md#close-and-reopen) does |
| `:` | open the [command palette](../reference/cli/palette.md) in a popup starting on the selected card, or reveal and focus a live Zellij palette on Commands without changing its opener ([reopen rules](../reference/cli/palette.md#room-and-popup-targeting)) |
| `o` / `O` | open the palette's [`+` mode](../reference/cli/palette.md#new) in a popup to launch an agent starting on the selected card (`O` seeds `-w --from-trunk` in the query); over a live Zellij palette, reveal and focus it on New as left without seeding `-w --from-trunk` ([reopen rules](../reference/cli/palette.md#room-and-popup-targeting)) |
| `.` | run the room's [last palette launch](../reference/cli/palette.md#repeat-the-last-launch) again in a popup, or reveal and focus a live Zellij palette without repeating ([reopen rules](../reference/cli/palette.md#room-and-popup-targeting)) |
| `q` | focus the work pane you were last in in the sidebar's tab (else the first work pane there), the pane `rimz sidebar focus --toggle` returns to; a notice says when the tab has none |
| `Ctrl+l` | clear the pane and paint it again from scratch |
| `R` | reload this tab's sidebar |
| `?` | open the help overlay |
| `/` | start or edit a text search |
| `Esc` | peel one layer per press: a pending key sequence, then the search draft, then the committed text search, then a key notice chip, then an active `sidebar degraded` alarm, then the skipped-settings chip; while help is open, close help only |

`g`, `f`, `d` and `z` start a key sequence: a key row directly above the footer shows the key you pressed and each key that can follow it with its label (`f  ? asks  ! failures  u unread …`), and the next key finishes it. The same row carries the room's mode on its left while a client viewing this sidebar is in one: `PREFIX`, `PANE`, `TAB`, `RESIZE`, `SCROLL` or `MOVE`, each mode once, in that order. The marks follow the mode within about a second. When the row is too narrow the key hint is cut and the marks stay. When the footer is folded into the dashboard, the key row unfolds it below the dashboard; the footer stays the last line either way. With no sequence pending and every viewer in normal mode the row is absent. A key that continues nothing, `Esc` included, cancels the sequence and does nothing else. Opening help or starting a search also cancels it. A refusal from `1` to `9`, `Tab`, `f n`, `n` / `N`, `d d` or `q` shows as a muted chip in the footer's `⚠` group until the next key or `Esc`. When a `d d`, `:`, `o`, `O`, `.` or reopen command exits nonzero (or `d d` writes a refusal to stderr), an amber failure chip (`close failed`, `commands failed`, `new agent failed`, `repeat failed`, `reopen failed`) appears on the footer until the next key or `Esc`, and the error goes to `rimz doctor`.

| filter key | cards shown |
|------------|-------------|
| `f u` | unread |
| `f n` | waiting or failed cards, including child-lifted attention |
| `f ?` | waiting |
| `f !` | failed; the overlay labels it attention |
| `f p` | paused |
| `f d` | done |
| `f w` | working |
| `f z` | sleeping |
| `f i` | idle |
| `F` | all; clear both the body pick and the text search |

Pressing the active filter's key again clears just that pick; a text search stays active. Every key in both tables can be rebound under [`[keys.sidebar]`](../guide/configuration.md#sidebar-keys), and the help overlay, the key row, and the footer's help hint show the keys you bound.

### Text search

The search has its own pinned line between the cards and the dashboard. It replaces the dashboard's blank separator, so starting a search does not move the cards. Without a dashboard it takes one additional row above the fleet store or other bottom chrome. The committed query stays visible even during a health alert, explaining why the stale cards remain narrowed. The line does not respond to clicks.

Typing (band across the row, cursor after the query):

```
 / auth                        3/16
 ──────────────────────────────────
```

While typing, the whole line carries the selected-card background band, including its gutter and right edge; a reverse-video cursor follows `auth`. After `Enter`, `/ auth` becomes one filled chip and the band disappears. Without color, the reversed cursor distinguishes typing from the reversed committed chip. The leading search glyph is `/` in the Unicode set and a magnifying glass in the Nerd Font set.

Committed (chip around `/ auth`, count outside it):

```
 / auth                        3/16
 ──────────────────────────────────
```

The right-edge count is matching visible rows over all rows, processes included. A status pick narrows only the numerator; a matching group label counts every row it keeps. An empty draft has a cursor but no count. On narrow panes the count disappears before the query clips, and clipping preserves the cursor.

`/` starts typing, seeded with the committed query. Matching is case-insensitive substring over worktree/group names and qualifiers, branches, agent names and handles, teams, and PR numbers (`#123` or `123`). A matching group name, team, or PR keeps all its rows; otherwise only matching rows remain. Search composes with the status, unread, needs-you, or open-PR pick, hides empty groups, and lifts the fold cap. The cockpit counts still describe the whole fleet.

Every printable key pressed without `Ctrl` or `Alt` enters the draft, including `n`, `j`, `q`, `R`, `?`, `F`, and digits. `Backspace` removes one character; on an empty draft it ends typing and clears the text search. `↑` / `↓` and `Ctrl+p` / `Ctrl+n` move among matches; every other `Ctrl` or `Alt` chord does nothing, whether or not `[keys.sidebar]` binds it. Every edit selects the first match again. `Enter` commits the query and focuses the selected match, or ends typing without focus when the draft is empty. A zero-match query stays set and shows `no match` in the body.

`Esc` while typing discards the draft and keeps the committed query; the next `Esc` clears the committed text search, leaving any status, unread, needs-you, or open-PR pick intact. It also works during a health alert; while help is open it only closes help. Any click that focuses a pane while typing also drops the search, including a subagents and waits line. Other clicks commit the draft and then act normally; the wheel scrolls without ending typing. Focus leaving the sidebar, or the sidebar degrading, discards only the draft. The committed query follows you across tabs and survives a sidebar reload; the draft is local to the sidebar where you type and does not survive a reload. After `Enter`, clicks keep the query, ordinary movement stays inside the matches, and `n` / `N` walk the matching cards, wrapping, selecting and focusing each one; with no visible match they show a notice. Press `F` to clear both narrowings.

### Mouse

| mouse | action |
|-------|--------|
| click a card or process row, including either line of a not-tracked row | select the row immediately and focus its pane; an agent's pane only while that agent is still in it, else a `focus failed` chip on the footer, with the reason in `rimz doctor` |
| click a pipeline line | focus the visible stage owner, else the first actionable team member, else the group's first visible row |
| click a workflow strip | focus its named step's visible card, otherwise do nothing |
| click a make-up bucket or `⑃ N` | filter the cards |
| click `↑ N need you` / `↓ N need you` | reveal the lead card where it sits, or scroll to the top if the filter hides it |
| click `↑ <name>` / `↓ <name>` | reveal the focused card without changing selection |
| click a subagents and waits line | toggle its entries, select the card and focus its own live pane |
| click `▸ +N done` / `▸ +M more` | list ten more of the card's overflow, earlier-round, and finished booked entries, newest finish first, without moving focus, keeping the card's selection |
| click either line of a subagent entry | focus the child's live pane (selecting the parent card), reopen a paneless reopenable launched child with `rimz agents resume <session id>` (ignoring a second click while in flight), or fall through to the parent card when dimmed and inert |
| click an awaited agent's entry | focus that agent's live pane, selecting its card; when the sidebar does not show that card (a filter, a search, a folded group), select and focus the card that waits on it; without a pane, act as a click on any other wait entry |
| click any line of a booked launch entry | focus the launched agent's or team's live pane, selecting its card, else select the card and focus its own pane; never writes |
| click a launched agent or team entry | focus its live pane (selecting its card), reopen a closed reopenable solo with `rimz agents resume <session id>` in a new tab without rejoining its original run (ignoring a second click while in flight), or fall through to the parent card when dimmed and inert |
| click `+K more`, `− less` | expand or cap the group without moving focus; an unfold survives focus changes |
| click a member's name or status glyph on a folded inactive group's first receipt line | show its cards and focus that member's live pane, revealing its card |
| click a folded inactive group's header or any other receipt cell | show its cards and focus the first receipt member's live pane, revealing its card |
| click an expanded inactive group's header | fold cards you unfolded without moving focus; cards focus, a layout hold, or a filter reveals stay shown |
| click anywhere on the inactive chip, or press `z i` | show or hide a paged peek at inactive receipts without filtering; opening reveals the first receipt, closing returns to the chip and resets paging |
| click the inactive peek's `+K older` | reveal the next 10 inactive groups, keeping the viewport and selection |
| click a dashboard tab | switch provider |
| wheel | scroll the cards without moving the selection |
| drag the pane border | set the sidebar width for the room |

A click that focuses a pane where the card or entry shows an agent (the card's own pane, a subagent entry's, or the pane an awaited, launched or booked entry lands on) focuses it only while that agent is still there. When the agent has moved to another pane, no pane hosts it, or the multiplexer cannot be read, the click does not move focus, the selection returns, an amber `focus failed` chip appears on the footer until the next key or `Esc`, and the reason goes to `rimz doctor`.

For 400 ms after cards move without your input, a born card's reveal and its glide included, a click targets the card in the preceding frame, or does nothing if it has left. Scrolling, browsing, and other input paints clear that window.
