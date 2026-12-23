# Teams

A team launches several agents as one unit, each in a named role with its own context window, model, and instructions, cooperating over messages in a shared channel.

<p align="center">
  <img src="../rimz-team.png" alt="A RimZ room running forge teams: the coder messages the planner about a gap in the plan, and the planner takes the design call" width="100%">
  <br/><sub>The loop mid-conversation: <code>@coder</code> finds a gap in the plan and messages <code>@planner</code> with evidence; the planner (center pane) verifies and updates the plan.</sub>
</p>

You can already do this by hand: open three agent CLIs in three panes, tell each one what it is for, and carry the plan and the diff between them yourself. A team makes that arrangement something you declare once. The roles live in `teams/<name>.md`, one command launches the whole set, and each member gets a role handle, so you address `@planner` and `@coder` rather than panes, and so do they. For a one-off pairing, put [roles directly in the layout spec](./fleet.md#compose-a-layout) with `cell:role`; a set of roles you keep relaunching earns a named team.

```sh
rimz teams forge -w feat-rate-limits      # planner, coder, and reviewer on one feature
rimz message @planner "ship the plan"     # each member answers to its role handle
rimz teams show forge#feat-rate-limits    # where the run stands
```

## Why split the work

Every agent works inside one context window, and everything it does fills it: files read, tool output, discussion, dead ends. A filling window costs more per turn and reasons less sharply, so the window is the real budget a long task runs against. Inside that window attention is divided too: a model weighs everything it holds against everything else, so a design conversation still sitting in context competes with the file being edited.

Subagents are the first tool against that, and a good one. The parent sends an explorer to locate the relevant code and folds back a summary instead of the whole search, and [`rimz subagents`](./subagents.md) adds a durable handle, a result join, and lifecycle control to that child. The parent can [message the child for a follow-up, including after it stops](../reference/cli/subagents.md#follow-up-messages), but it stays one window handing out bounded assignments and collecting the answers.

A team splits the task itself across windows that stay open:

- Each member keeps its own context and its own attention, the way specialists on a human team do, and each member still runs its own subagents.
- Each member can run a different provider. Models differ in what they are good at, and they differ from each other, so putting each phase of the work on the model that handles it best beats running all of it on one.
- Members talk both ways, for as many rounds as the work needs. A downstream role can ask, push back, and escalate; the role that holds the design answers.

The split itself is yours to design: two roles or five, one provider or several, whatever shape the work divides into.

## Run the forge team

`forge` is the team RimZ is built with: three roles that carry one change through plan, code, and review, each role a profile with its own model, effort, and system prompt. Its roles run the `claude` and `codex` CLIs, so both must be on your `PATH`. Install the `crew` pack, review its definitions and grants, then validate the merged definitions:

```sh
rimz packs install crew
rimz agents validate
```

Pack definitions load below your own home files and do not overwrite them. A profile that names a [model tier](./configuration.md#model-tiers) runs on each provider's harness base: the provider pack's when you install one, your own `agents/<kind>.md` when you write one, and RimZ's built-in base otherwise. The [packs reference](../reference/cli/packs.md) covers the review, version selection, and updates. From a repository checkout you can copy the sample definitions into your home instead, which gives you files to edit in place:

```sh
mkdir -p ~/.rimz/teams ~/.rimz/agents
cp examples/teams/forge/forge.md ~/.rimz/teams/
cp examples/teams/forge/agents/*.md ~/.rimz/agents/
rimz agents validate
```

Launch the team with the task in the same command. `-w` puts every member in a fresh [worktree](./worktrees.md) on its own branch, which is where a team belongs: the three of them edit the same files all day. New team worktrees start from the remote default branch fetched at launch, unless you [choose a different base](./configuration.md#worktrees); a failed fetch warns and falls back rather than blocking the launch.

```console
$ rimz teams forge -w feat-rate-limits "add rate limiting to the ingest API"
launched forge in worktree #feat-rate-limits
  path      /home/you/code/ingest-worktrees/feat-rate-limits
  board     .rimz/team/blackboard.md
  prompt    → @planner  "add rate limiting to the ingest API"

  @planner (@stable-haven)   claude  Fable    <- leader
  @coder (@round-binder)     codex   Astra 6
  @reviewer (@quiet-otter)   claude  Opus
  signals   ci.failed → @coder
```

RimZ opens a tab holding the three panes in the team's layout, in the worktree at `path`. The prompt goes to the **leader**: the seat that receives the launch task, keeps the tool that asks you questions, and takes anything the other roles need you to decide. From anywhere you can address that seat as `@leader` in the cohort's channel (or `@leader#feat-rate-limits` from another channel) without naming the team's leader role. `board` is where the team will keep its progress, and the `signals` line names the events routed to a role rather than to you ([below](#send-events-to-the-responsible-role)). Members start asynchronously, so the receipt says what was launched, not that everyone is up yet.

The whole team shares one channel, `#feat-rate-limits`, named after the worktree; a team launched in place at the project root without `-w` gets a channel named after the team instead (`#forge`). That channel and a worktree cannot share a name, so RimZ refuses the in-place launch when a managed worktree already has the team's name, refuses a worktree named after a team running in place, and refuses a team named `root`, the root's own channel. Inside that channel each role answers to its bare handle, so `@planner` is unambiguous. Run two cohorts of forge at once and the channel tells them apart: `rimz message @planner#feat-rate-limits` reaches this one's planner.

Each role is on the model that suits its stage:

- **@planner** (Claude on Fable) is the seat that talks with you. It explores the code, settles the design choices with you, and writes the plan to `.rimz/team/plan-notes.md`, on the deep model that holds a large design in view.
- **@coder** (Codex on Astra) starts from that plan in a clean window, on a fast model that writes solid code once the details are pinned down. It checks the plan against the real code as it goes rather than trusting it.
- **@reviewer** (Claude on Opus) is a third fresh window. It reviews the full diff blind before opening the coder's report, so its findings form from the code rather than the coder's narrative.

None of the three is a relay for the others. The coder takes a choice the plan left open back to the planner, coder and reviewer argue findings with `file:line` evidence, and a dispute that turns out to be a design call goes to the planner. What reaches you is the decisions only you can make, and they come from the leader. Answer in its pane, or from anywhere:

```sh
rimz message @planner "use the token bucket from the gateway, not a new one"
```

Two siblings ship beside forge and work exactly the same way. `mill` leads with an architect on a refactor that has to remove surface, and `spot` pairs a coder and a reviewer on a fix with no design left to do; [the sample guide](../../examples/teams/README.md) walks all three pipelines and the prompts behind them.

## See and drive your teams

A team is one line of work, so the room treats it as one. The sidebar names the group with `· forge` and gives it a single derived state. Members stay together in layout order, even when one asks for you or fails ([the sidebar guide](./sidebar.md#teams-read-as-one)).

`rimz teams list` opens with who needs you, including a stage owner who is not live, then lists live cohorts in attention order with stage and activity ages. Definitions with no live cohort share a trailing line. A live copy is a cohort, and its address is `team#channel`. For a team launched with `-w NAME`, that channel is its worktree's name:

```sh
rimz teams list                         # every definition, and every cohort now live
rimz teams show forge#feat-rate-limits  # one cohort in detail
rimz teams show forge                   # the definition, then one row per live cohort
rimz teams show '#feat-rate-limits'     # every team live in that worktree
```

`show` on a cohort answers "where does this run stand" without opening three panes:

```console
$ rimz teams show forge#feat-rate-limits
forge#feat-rate-limits · working
  stage:    Implement (@coder) for 28m
  pipeline: Explore → Plan → [Implement] → Review → Submit → Reflect → Done
  pr:       none

  MEMBER     NAME           STATUS   AGE  ACTIVITY           CTX   COST
  @planner   @stable-haven  success  28m  -                  61%  $1.84
  @coder     @round-binder  running  48s  editing ingest.rs  42%  $0.95
  @reviewer  @quiet-otter   idle     31m  -                   8%  $0.12

  signals: ci.failed → @coder · never fired · team-forge-feat-rate-limits-coder-ci-failed

  worktree:  /home/you/code/ingest-worktrees/feat-rate-limits
  isolation: host · shared ~/.rimz/ws/ingest-3f2a/shared
  memory:    .rimz/team/blackboard.md   41 lines · 2m ago
             .rimz/team/plan-notes.md  120 lines · 18m ago

…
```

The header uses the sidebar's team verdict: one member waiting on you reads `blocked` however busy the others are. Otherwise a staged team's owner decides whether it is working, sleeping, or idle, and only a board at `Done` reads `done`. Without a usable stage owner, the members decide, working before sleeping, then idle; successful turns alone still read `idle`, not `done`. Each member's `AGE` matches the sidebar's own cache clock, pings included and child activity excluded; the header state's age is the youngest member age. `stage:` is the board's own `Stage:` line and the time since the flip that opened it, an advisory note the team writes rather than a state RimZ infers from idle or running panes; `pipeline:` puts that stage in the declared sequence, brackets and all. `memory:` lists the files the team keeps in the worktree, so you can read the board instead of every pane. `pr:` reports what the room last cached from GitHub, so `none` means nothing is cached, not that no pull request exists. The team's definition follows in the same report, cut from the block above; [the reference](../reference/cli/teams.md#inspect-one-team) reads every line, and `--json` gives the same report to a script.

The sidebar draws the same stage as a line under the worktree header, with the current stage, how long the run has been in it, and a click that takes you to the role that owns it ([the agent cards](./sidebar.md#the-agent-cards)). At `Done` its clock switches to the whole run's total and stops.

Four verbs drive a live cohort. Each uses your current channel, or the only live cohort; when several are live elsewhere it stops and lists their channels. Name one with `team#channel` or `-w NAME`. `focus`, `restart`, and `stop` also take a bare `'#channel'`, quoted for the shell, which picks the one team live there whatever its name:

```sh
rimz teams focus forge     # jump to the member that needs attention
rimz teams restart forge   # restart every member in its own pane, in declared order, resuming its session
rimz teams stop forge      # close every member, and their subagents
rimz teams wait forge      # block until the board reaches Done, then print its Result
```

When a team comes back, through `restart`, [`resume`](#come-back-to-a-team-or-take-it-down), or room recovery, RimZ sends one member one direct prompt, so the work picks up without you: the owner of the board's current stage is told to continue from the board, the leader is told to continue while no stage is open yet, and nobody is woken once the board reads `Done`. A loop task you subscribed to the stage signal still fires when the owner is woken. The leader's continue needs its conversation back, so a leader that starts fresh waits for you. Messages already queued for a member are still delivered. A member that comes back without its conversation starts with no prompt, even with a wait or subagent of its own outstanding: it learns of each when it fires or reports.

`wait` is the one for a script. It needs the cohort live when it starts, then polls the board and returns when the stage is exactly `Done`, printing the board's `## Result` section; it exits `1` if every member ends first, and `--timeout 4h` caps it at exit `124`. Run by an agent, it also stops with exit `75` when a message for that agent is queued, since the message lands only once the agent ends its turn. Idle members are not the finish line, and neither is a quiet room: only the board says the work is done. Progress and attention changes go to stderr, including with `--json`; when someone needs you, the wait tells you and keeps waiting.

An agent that launches a team gets no `TEAM_REPORT` by default and is neither held open nor kept cache-warm for it: run `rimz teams wait` (or `join` in MCP) when you need the result. Pass `--report` (or `report: true` on the `team` tool) when the launcher should hear back without waiting: each time the board flips to `Done`, RimZ sends that agent one `TEAM_REPORT` with the leader's final response and the absolute path of the team's board, as if the whole team were one agent ([team reports](../reference/cli/teams.md#team-reports)). If every member of a reporting team ends before `Done`, the launcher instead receives one failure report with the last stage and the leader's last response. Stopping or restarting the team yourself does not send that report. The members' own turns report nothing back.

`COST` is each role's whole spend in this worktree, across every session it resumed and every subagent it launched. When the pull request is ready, [`rimz agents attribution --md`](../reference/cli/agents.md#attribution) credits the roles that worked on the current branch, including members that exited before the PR opened, as a footnote you paste into the body.

## Hand off with one command

A staged team keeps its state in `.rimz/team/` rather than in any one window, so a member that crashed, restarted, or compacted can pick the run back up. `.rimz/team/blackboard.md` is the board: the `Stage:` line, the goal, the decisions, an append-only progress ledger, and the result. Beside it sit the stage files the pipeline names, `.rimz/team/plan-notes.md` and the rest. The directory is a symlink into this room's dated run archive under `~/.rimz/ws/<workspace-dir>/team-notes/<yyyymmdd>/<HHMMSS>Z-<team>-<lane>[-N]/`; `readlink .rimz/team` shows the run, whose `run.json` records the team, creation time, checkout, and any worktree provenance. Removing the checkout keeps the archive. The notes stay forever by default; [`gc.team_notes_retention`](./configuration.md#garbage-collection) can expire whole closed runs.

Launch and resume register `/.rimz/team` in Git's effective `info/exclude`. For a team launched with `--cwd` in a subdirectory, they also register `/<subdirectory>/.rimz/team`, relative to the Git worktree root, so its link stays out of Git status too. Put anything that must survive in `.rimz/team/`. Remove an exclude line to undo its Git exclusion; RimZ adds it again at the next launch or resume. If `.rimz/team` is a real file or directory, move it aside before relaunching. If `.rimz` itself is a symlink, seed it through `.worktreeinclude` rather than `.worktreelink`, or replace the link with a directory. A missing or dangling team link is repaired by relaunching or resuming, not by `flip` or `record`. Those commands refuse another team's run or a run without an owning team: stop the writing team, then resume it to recover its own run. Boards left at the checkout root by older versions are not migrated.

A hand edit can race a stage flip. Add goals, decisions, and results with `rimz teams record Decisions "<what changed and why>"`: it locks the board, appends a timestamped entry under your role (or `user`), and prints a one-line receipt such as `recorded Decisions @user`, or `recorded Decisions @coder (@round-binder)` for a member whose name differs from its role. Use `--file PATH` or `--stdin` for longer entries; amending an existing line remains a direct edit without a lock. See [recording an entry](../reference/cli/teams.md#record-an-entry-on-the-board) for the input forms.

Editing the board and separately messaging the next owner leaves two steps to forget. Once your stage's work is saved, hand it off with one command:

```sh
rimz teams flip Implement "plan ready in .rimz/team/plan-notes.md; three advisories carried in"
```

RimZ rewrites the board's `Stage:` line, appends the note to `## Progress` as a timestamped ledger entry, fires a `team.stage` signal for anything subscribed, and sends the new owner a prose `Type: STAGE` notice at its next turn boundary. The note says where the work stands; it is not a request to the receiver, and no separate message is needed. Run the command in the team's worktree, and add `--team NAME` if several teams live there. Stage names must match the definition exactly, so put qualifiers like "delta round" in the note.

Handing your own stage to another role requires a clean worktree: commit or discard everything `git status` lists first, or the flip is refused and names those paths. The board itself is exempt, as are the excluded memory files. A flip you make yourself, from outside the team, skips the check. To correct a mistaken flip, flip back to the intended stage; both entries stay in the ledger. `rimz teams flip Done "reflection recorded; run complete"` closes the board without waking anyone.

If everyone rests before `Done`, the sidebar raises the stage owner's `!` after `[agents.attention] stage_stalled_after_secs` (20 minutes by default), and [`harness.stall_nudge`](./configuration.md#stalled-team-nudge) (on by default) sends the last-active teammate one `TEAM_STALLED` notice with no pending wait or real message. It asks the teammate to check the board and stage file and continue, or message the leader when the user is needed; a nudged leader asks the user. Each stage visit gets one attempt, including when delivery misses; a flip back opens another visit, but a same-stage re-flip does not.

A role that hands off can compact its own context on the way out, so it comes back to its next stage light. Roles inherit [`[harness] flip_compact`](./configuration.md#hand-off-compaction), and without a machine setting default to `120k` when they own `Plan` and `180k` otherwise. A role's `flip-compact` overrides either default, including a machine `"off"`, or can itself be `"off"`. RimZ checks the outgoing member's occupied context against the threshold first and does nothing below it; at or above, the compaction command goes to that pane for its next turn boundary. The compaction runs first at that turn boundary, ahead of any messages already waiting for the member, unless at that turn end the member's context has dropped below the threshold or its prompt cache has gone cold, when compacting would not save anything. A move between two stages the same role owns never compacts, and neither does a flip to `Done`. A compaction that fails never fails the hand-off. The command carries a [brief written for team members](./configuration.md#smart-compaction), which lets the summary drop what the board and the stage files already hold.

Between stages, [idle compaction](./configuration.md#idle-compaction) can keep a resting member's context small before its prompt cache expires. A role's [`idle-compact`](../reference/definitions.md#idle-compaction) sets its token floor; leave it absent to inherit from the role's agent definition or the machine setting, or set it to `off` or a floor such as `50k`. This is independent of the hand-off threshold.

A role's [`smart-compact`](../reference/definitions.md#smart-compaction) sets one threshold for the [mid-turn reminder to compact](./loops.md#smart-compaction), and for compact-first messages to that member at rest. It accepts a token count such as `200k`, a percentage such as `70%`, or `off`. Omission inherits the member's profile chain, then `harness.smart_compact`; an explicit `off` stops inheritance. This is separate from both idle and hand-off compaction, and uses the same team brief.

## Define your own team

A team puts a repeatable division of work in one file, `teams/<name>.md`: YAML frontmatter declares the roster, and the Markdown body is the pipeline every member reads. The shipped `forge` definition is the one to copy from:

```markdown
---
name: forge
leader: planner
layout: planner,coder+reviewer
stages: ["Explore","Plan","Implement","Review","Submit","Reflect"]
consensus: [reflect]
roles:
  - profile: forge-planner
    role: planner
    owns: ["Explore","Plan","Reflect"]
    flip-compact: 180k
  - profile: forge-coder
    role: coder
    owns: ["Implement"]
    signals: [ci.failed]
  - profile: forge-reviewer
    role: reviewer
    owns: ["Review","Submit"]
---

# The pipeline

Explore → Plan → Implement → Review → Submit → Reflect, owners per the roster.
…
```

The roster names the seats. `profile:` selects a [profile](./fleet.md#profiles-shape-an-agent-for-one-job) from `agents/` and `role:` is the handle it answers to inside the team, defaulting to the profile name, so one profile can sit in several teams under different handles. `layout` places every role exactly once, with the same `,` `+` `/` grammar as any other [layout](./fleet.md#compose-a-layout). A role can also override the model, tools, and other profile fields for its seat.

The stages decide who is woken when. `leader` names the seat that receives the launch prompt and keeps the question tool (omitting `leader:` defaults to the first declared role in `layout:`, or the first declared role when `layout:` is absent); the other seats lose it, which is what keeps one voice pointed at you. `owns` assigns stages, and the rules are strict enough to catch a broken roster at launch: every declared stage needs exactly one owner, Implement and Review need different owners, and `Done` is implicit, never declared and never owned. [The definition reference](../reference/definitions.md#teams-and-seats) lists every key and rule, and [configuration](./configuration.md#teams) covers where the files live.

Put shared provider instructions in the harness base `agents/<kind>.md`, each role's craft in its own profile, and the workflow the seats share in the team's body. RimZ composes them in that order, slipping one layer of its own, a built-in consensus on how teammates cooperate, between each role's craft and the team's body, and right after the consensus a short Board writes section saying how a seat writes the board: through the `blackboard_flip` and `blackboard_record` tools, which RimZ serves to every role seat of a staged team wherever the launch serves its MCP server, else through `rimz teams flip` and `rimz teams record`. You can read that consensus in the copy RimZ writes to `~/.rimz/teams/consensus.md` ([read-only](../reference/definitions.md#the-built-in-consensus-copy); editing it changes nothing).

Reflection is opt-in. `consensus: [reflect]` adds the piece RimZ ships after the consensus: every seat runs `skill(rimz-reflect)` as it finishes a stage, and the owner of a last `Reflect` stage distills those notes. A team that lists `reflect` must declare that stage, and each seat with a nonempty authored skill list gains `rimz-reflect` (every seat also gains `rimz-message` for the built-in consensus; see [Teams and seats](../reference/definitions.md#teams-and-seats)). Leave the line out, and the `Reflect` stage with it, for a team that never reflects. Any other name in the list is a trait of yours, `~/.rimz/traits/<name>.md`, given to every seat in the order listed, so `consensus: [reflect, house-rules]` appends your house rules after the reflection text. To reword reflection for every team at once, copy `~/.rimz/teams/consensus/reflect.md` to `~/.rimz/traits/reflect.md` and edit it; your file then replaces the shipped text, and RimZ adds no skill or stage rule for it. [Consensus pieces](../reference/definitions.md#consensus-pieces) has the rules.

Run `rimz agents validate` before launching: a definition that fails to resolve refuses the launch rather than quietly substituting a profile. Launching then opens every member in the layout. The leader starts by recording the Goal, the request restated, which creates `.rimz/team/blackboard.md`, then flips to the first stage; a flip can also bootstrap a missing board. `rimz agents forge.reviewer -w feat-rate-limits` starts a single fresh seat for that role in the live team's worktree when no live member holds it (and `rimz agents forge.reviewer` in place launches or re-adds into the same channel), and a team launched by an agent is still a top-level peer cohort, not that agent's subagent.

### Send events to the responsible role

A CI script knows who pushed, not who owns the repair. Declare a signal on the role that should receive it, and a failed check reaches the coder without the reviewer relaying it:

```yaml
# Within the coder role mapping:
signals:
  - ci.failed
```

When the coder registers, RimZ arms a standing subscription pinned to that session and scoped to its worktree. A failing run then sends that member a `Type: SIGNAL` message naming the branch, the pull request when known, and the commit. A busy coder takes it at its next turn boundary rather than as an interrupt.

The subscription lives with the session, not with the definition. Resume, restart, and re-adding a role arm it again; stopping or losing the session removes it, and a signal that fires in between is never replayed. `rimz teams show forge#feat-rate-limits` separates what the definition declares from what is armed right now and whether it has fired, and `rimz loop remove <name>` takes one down by the task name shown there.

A `ci.*` or `pr.*` binding needs a scope, so launch that team with `-w NAME` or from a linked worktree. RimZ requires an explicit branch or path match on a fresh root-checkout launch, before it creates anything. To give one role the whole project, use `match: {branch: "*"}` for every checkout RimZ watches and every branch a task holds; `match: {team: "*"}` receives team signals across cohorts. [Configuration](./configuration.md#teams) owns the binding fields, and [Loops](./loops.md#signals) covers the signal families.

## Come back to a team, or take it down

A worktree holds one team at a time: launching a different team is refused while a member is live or its board has a stage other than `Done`, and the error names the team and its resume command. Once the board is `Done` and everyone has exited, another team may launch there. A named-worktree team's unfinished board also keeps its checkout from automatic exit cleanup, `worktree sweep`, and `gc`. While a stopped run holds the checkout, you can append its result from anywhere in the room with `rimz teams record forge#feat-rate-limits Result "work stopped"`. To abandon it, run `rimz teams flip forge#feat-rate-limits Done "abandoned"`; the receipt says `checkout released`, and the checkout stays on disk. Later automatic cleanup or `gc` may reclaim it once it is clean and landed. The launch hold rule also covers in-place checkouts; see the [launch reference](../reference/cli/teams.md#launch-a-team). A channel held at another checkout refuses a fresh launch too, even of the same team: resume its holder or launch on another channel to keep the cohorts separately addressable.

Run the same named-worktree launch command twice and RimZ reads the state before it creates anything. When every seat is live, a prompt goes to the leader and prints a message receipt, and without a prompt RimZ focuses the cohort while an agent caller or `--bg` preserves focus under the [launch focus rule](../reference/cli/agents.md#channel-worktree-and-placement). When some seats are missing, a whole-team launch starts the missing seats fresh in one new tab on the lane and leaves the live seats alone; any prompt goes to the live leader as a message, or becomes the first prompt of a fresh leader (to reopen closed conversations instead, use `rimz agents <team>.<role> --continue -w <worktree>`). Workflow steps and loop fires never fill seats. A single-role command (`rimz agents forge.reviewer -w feat-rate-limits`) follows the live rule while a member holds that role, and starts one fresh seat beside the rest of the team when that role is empty, printing a note on stderr and sending any prompt to the new seat. When a team member exits to a shell, its exit line prints both a resume command and the fresh-seat command when the session can resume, and the fresh-seat command alone when it cannot: for a RimZ-managed worktree running in its own channel, the resume command uses `--continue -w <worktree>` and the fresh-seat command carries `-w <worktree> --existing`; anywhere else, the resume command is `rimz agents resume @<name>` and the fresh-seat command omits `-w` and `--existing`. A closed cohort in a tree holding no work is entered with new sessions; one in a tree holding work refuses with exit 1 and prints the tree's facts along with the resume and `--existing` commands. `--existing` and `--continue` pick the path up front. [The reference](../reference/cli/agents.md#relaunch-into-a-named-worktree) has the full table.

With no matching cohort, an existing unoccupied tree that holds no work (no uncommitted files, and no commits that neither the trunk, nor its upstream, nor the pull request it was checked out from has) is entered at once, so a tree `rimz worktree new` just made, a pull request's at its head included, takes the team as it is. One that holds work refuses with those facts and the `rimz teams TEAM#NAME --existing` command, including your prompt. This also covers a different team's finished tree; `--existing` enters it without deleting anything.

```sh
rimz teams resume forge                  # reopen the team's newest closed cohort
rimz teams resume forge#feat-rate-limits # reopen the one on that channel
rimz teams forge -w feat-rate-limits --existing
```

`resume` keeps each member's conversation, identity, working directory, and channel. It rereads the current profile and replays the saved effort, fast mode, code mode, and harness pin over it. Pi and OpenCode restore the native session's model; other providers replay the saved launch model, and a member launched with no model resumes with none, even when its profile or role has since gained one (start the team fresh, or resume with `--model`, to take it). It refuses while a matching member is still live. To bring back just the closed members beside live ones with their resolvable roles and team prompts, use [`rimz agents resume '#<channel>'`](../reference/cli/agents.md#resume-a-lane-by-place). A `teams stop` waits for the members' processes to exit and sends SIGTERM to a still-running process only after closing that member's pane and confirming no pane hosts it, so once it prints `stopped forge#<lane> (N members)` the printed resume command can run immediately. When a member cannot be stopped, the receipt counts how many were, names that member and its reason (its pane still open, or its pid still running), and exits 1. A team stopped before its members opened conversations can still resume while its unfinished board holds the checkout: every member starts fresh there, keeping the board and channel.

Name the channel whenever the team has run in more than one place. Use the address from `teams list` or the stop receipt: it also works for a root-checkout team's `forge#forge` channel, named after the team, or a custom `--channel` name. Without an address, `resume` uses your current linked worktree, or the newest match in the room when you stand at the project root. A prompt can ride along: `rimz teams resume forge 'Continue from the board'` queues your message to the leader after reopening, and it replaces the one wake: no member is told to continue on its own, so your message is the only prompt the team gets. Model and effort overrides become the saved settings for later relaunches, except [OpenCode effort-only resumes](../internals/agents/adapter_opencode.md#model-selection) warn and keep the saved level; Pi and OpenCode preserve in-session model switches, while other providers need `--model` on resume to keep one. To move a closed team out of the sandbox without losing its conversations, add `--isolation host`; the replacement is recorded and holds for later relaunches.

`--existing` starts new sessions in the same checkout when you want the work but not the conversations. The branch and uncommitted changes stay. It keeps the linked run and its memory files only when that run belongs to the same team and its board is not at `Done`; the new members see which files exist. Otherwise it links a new, empty run without changing the old archive. `resume` keeps the linked run only when it belongs to this team, including at `Done`, so members can continue a follow-up by flipping out of `Done`. Otherwise it restores this team's newest archived run for the same checkout, or opens a new one if none exists. `--existing` never restores an unlinked archive.

Taking a team down is three steps, in this order. `rimz teams stop forge` closes every member and its subagents, drops the signal subscriptions they armed, and waits for their processes to exit. If the receipt names a member that was not stopped, deal with it before the next step. `rimz worktree remove feat-rate-limits` reclaims the checkout and its branch once the work has landed, leaving its archived memory files in room state ([worktrees](./worktrees.md#cleanup-once-work-lands)). Deleting `~/.rimz/teams/forge.md` retires the definition; profiles that other teams share can stay.

## See also

- [Agents](./fleet.md): launch agents by name and compose the layout a team fills.
- [Worktrees](./worktrees.md): isolate a team on its own branch for parallel work.
- [Messaging](./messaging.md): reach a role by handle: park, steer, schedule, and channels.
- [Examples → forge](../../examples/README.md#agent-teams): the shipped definitions: install, prerequisites, and try-before-install.
- [Configuration → profiles and teams](./configuration.md#agent-profiles-commands-and-teams): where reusable profiles and teams live.
- [Teams CLI reference](../reference/cli/teams.md): discover, inspect, install, launch, resume, and drive named teams.
- [Definitions reference](../reference/definitions.md#teams-and-seats): every roster key, stage rule, and signal-binding field.
