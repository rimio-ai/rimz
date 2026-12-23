# Team boards, stages, and reports

> How a staged team's shared files work: the run archive behind `.rimz/team`, the board and its `Stage:` line, `rimz teams record` and `rimz teams flip` and their MCP tools, the one wake a team gets when it comes back, and the `TEAM_REPORT` a reporting agent-launched team owes its launcher. Launching a team is [fleet.md](./fleet.md). The `team.stage` signal and the `STAGE` message body are [loops.md § Team signals](./loops.md#team-signals). Users read the [teams guide](../../guide/teams.md) and [cli/teams.md](../../reference/cli/teams.md).

A team cooperates through files in its checkout. The members write the content. RimZ links the files to room state, reads the board's current stage, and owns three kinds of board write: registration of the link, a recorded Goal, Decisions, or Result entry, and the stage flip. Neither the board nor member status is lifecycle authority: a stage is advisory progress for the agents, the reports, and the displays, and a hand-edited `Stage:` line is read like any other.

A team is staged when it declares `stages` or any role `owns` a stage (`config::Team::staged`). An unstaged team gets no archive, no memory listing, and no board. Every Markdown team definition (home, pack, and granted repository) must declare a nonempty `stages:`, and its loader refuses one that does not (`crates/rimz/src/config/definitions/team.rs`), while `[agents.teams]` tables are retired from both machine and project `config.toml`, so only the built-in `peer` team (`crates/rimz/src/config/agents.rs::default_machine_teams`) can be unstaged. Every agent cell of a team layout carries `crates/rimz/src/agents/observation.rs::LaunchParams::team` (`crates/rimz/src/harness/plan.rs::launch_identity_requests`), a roleless cell such as the built-in `peer` team included, so a rule for the team's role seats also checks `role`.

On an ordinary launch, `crates/rimz/src/harness/plan.rs::resolve_launch_inner` lets a configured command win first; next, when repository definitions apply, it refuses any held (`new`, `changed`, or `unreadable`) repository team or profile named in the spec ahead of resolution (`crates/rimz/src/config/effective.rs::LaunchAgents::check_team_runnable` for team-only launches and `crates/rimz/src/config/effective.rs::LaunchAgents::block_untrusted_reference` for ordinary launches, never stepping aside to a home or pack copy), then lets a granted repository profile or team of that name (healthy or failed, with profiles `~`-qualified by `crates/rimz/src/config/agents.rs::qualify_profile_spec` and `crates/rimz/src/harness/spec.rs::qualify_cell` before `crates/rimz/src/config/effective.rs::LaunchAgents::block_failed_team_with_repo` runs) win, and otherwise refuses a failed machine team file ahead of every other reading.

## Modules

| Path under `crates/rimz/src/` | Owns |
|---|---|
| `harness/team_notes.rs` | `register`: the dated run directory, its `run.json`, and the checkout link, before a launch or resume |
| `harness/scratch.rs` | Read side: link resolution (`run_dir`, `run_team`), board paths, the memory scan, `board_stage`, `board_section`, `board_run`, and `holding_team` |
| `harness/board.rs` | Write side: `LockedBoard` (canonical worktree, board lock, owner check, read), stamping, section insertion, `Stage:` rewriting, atomic publication, and `record` |
| `harness/team_stage.rs` | `flip`, `flip_cohort` (the team lookup, trust check, and team report around `flip`), the two re-wake producers (`rewake_resumed`, the registration branch of `react_lifecycle`), the leader's stand-in (`ResumeWake`), owner delivery, flip compaction, and `stage_flips` |
| `harness/run/team.rs` | The team run: `create_team_run`, `reopen_team_run`, `settle_team_run`, and the `TEAM_REPORT` settlement a flip runs (`team_report_on_flip`, `report_team_run`) |
| `cli/agents_cmd/team_report.rs` | `settle_ended_teams`: the `TEAM_REPORT` settlement of a cohort that died before `Done` |
| `cli/teams/board_context.rs` | Worktree and caller resolution shared by `flip` and `record` |
| `cli/teams/list.rs`, `cli/teams/show.rs`, `cli/teams/wait.rs` | The board's CLI readers |
| `launcher/team_join.rs` | The team join `rimz teams wait` renders: the board poll and its settle rule |

## The run archive

A staged team's board and notes live in room state, under `team-notes/<yyyymmdd>/<run>/`, and the checkout reaches them through the symlink `.rimz/team`. Removing the checkout therefore keeps the notes, and retention and reset of the archive belong to the [store catalog](../store.md#what-is-on-disk). A `blackboard.md` at the checkout root is never read or moved into a run.

### Registration

`team_notes::register` runs before every launch that seats a staged team:

| Caller | Mode |
|---|---|
| A fresh team launch (`crates/rimz/src/launcher/mod.rs::settle_layout`) | `Fresh` |
| A cohort resume (`crates/rimz/src/launcher/mod.rs::launch_resume_layout`) | `Resume` |
| A restored team tab in lane restore or rebirth (`crates/rimz/src/harness/resume.rs::materialize_team_restore_tab`) | `Resume` |

It canonicalizes the checkout and takes the [board lock](#the-board-lock) before it inspects or replaces the link. An existing link counts only when it resolves to a dated run directory or a legacy flat run directory in this room's `team-notes/` and that directory's `run.json` names the same team. A missing, unreadable, or invalid manifest is never a match. Then the mode decides:

- `Fresh` reuses the linked run unless its board reads `Done`, and otherwise creates a new run. A missing board counts as open, and an unreadable one refuses (`Io`). It never searches unlinked archives.
- `Resume` reuses the linked run whatever its stage. Without one, it relinks the newest run by `created_at` whose manifest names this team and this canonical checkout, and creates a run only when none does.

A new run is named `<UTC %Y%m%d>/<%H%M%SZ>-<team>-<checkout basename>`. Each name component keeps its first 80 characters, maps every character outside `[A-Za-z0-9_-]` to `-`, trims `-`, and falls back to `run`. A collision appends `-2`, `-3`, and so on. `run.json` is written once: `version: 2`, `kind: "team"`, `team`, `created_at`, `checkout`, and, for a RimZ worktree, its marker's `name`, `branch`, `base_branch`, `from_pr`, and `repo_root`. A version 1 manifest without `kind` reads as a team. The link is then replaced atomically with the run's canonical absolute path. Replacing a link never changes the run it pointed at.

Before creating a new room session, birth migrates legacy flat `<%Y%m%dT%H%M%SZ>-<rest>` team runs to `<%Y%m%d>/<%H%M%SZ>-<rest>` under the workspace lock (`team_notes::migrate`, called from `room::birth`), taking the date and time from the old name and preserving the manifest and contents. It uses the same collision suffix as allocation. A migration error warns and birth continues, since every reader accepts both layouts. Only a checkout link that resolved to the moved run is repointed; other links and removed checkouts are untouched. Unparseable names, unreadable manifests, and non-team manifests remain in place, and rerunning migration changes nothing. Live room attachment never migrates: agents may still hold grants on the old canonical path. A crash between the move and link rewrite can leave a dangling link; `rimz teams resume` finds the moved run through its manifest and relinks it.

`register` refuses with a `RegisterErr`. `Lock` and `Worktree` pass the underlying error through, and every other variant names the path and the fix:

| Variant | Condition |
|---|---|
| `Occupied` | A real file or directory sits at `.rimz/team` |
| `SharedRimz` | The checkout's `.rimz` is itself a symlink: seed it through `.worktreeinclude` instead of `.worktreelink`, or make it a directory |
| `RimzHome` | The checkout's `.rimz` is the RimZ home (`disk::paths::holds_rimz_home`). A home nested below `.rimz` is allowed. |
| `Io`, `Atomic` | Canonicalizing the checkout, reading the `.rimz`, link, or board metadata, or creating the directory, the manifest, or the link failed |
| `Lock` | The board lock could not be taken |
| `Worktree` | The RimZ worktree marker a new run's manifest copies could not be read |

A refusal stops that launch or that restored tab.

### Git excludes

`scratch::memory_patterns` resolves `.rimz/team/*.md` for a staged team and nothing otherwise. Registration publishes `/.rimz/team`, and, when the checkout sits below its Git root, the glob-escaped root-relative path of the link. It hands them to the best-effort exclude publisher ([worktrees.md § Team scratch patterns](./worktrees.md#team-scratch-patterns)), so a failed exclude warns and never refuses. An unstaged team publishes nothing. `run.json` never appears as memory.

## The memory listing

`scratch::scan(root, patterns)` resolves the memory patterns against the checkout root for three consumers: the member launch reminder, the [prompt-submit Environment block](./fleet.md#environment-at-prompt-submit), and the `teams list` and `teams show` instance, so all three see the same files. It strips a leading `/` before rooting each glob, matches files only, and returns absolute paths sorted and deduplicated across patterns. Each file carries its line count (zero when unreadable) and its modification time when metadata allows. An invalid glob or a failed traversal sets `probe_failed` and leaves the rest of the scan intact.

The agent-facing form is one fence from `launch_context::files_listing`: `$ ls .rimz/team/*.md`, then the matching names alone, two spaces apart, or `(no such files)`. A file behind the link is named without its directory, since the command line already spells it. Line counts are omitted, and an unstaged team gets no fence. A failed probe adds the line `RimZ could not inspect every pattern.` A launch carries the fence in exactly one place, its reminder's Environment section or the prompt-submit block, and in the prompt-submit block it comes before the Git state ([fleet.md § Launch reminders](./fleet.md#launch-reminders)).

`teams show` scans again on every call and prints each file's line count and modification age. Its human output shows paths relative to the worktree, and its JSON keeps them absolute.

## The board

The board is `blackboard.md` in the run directory, reached as `<checkout>/.rimz/team/blackboard.md` (`board::BOARD_FILE`, `scratch::board_path`). Its parts:

| Part | Rule |
|---|---|
| `Stage:` line | The first line starting `Stage:`. Only a terminal ` (@owner)` suffix splits off, and only when the owner is nonempty and holds no whitespace or parenthesis. `Stage: Implement (delta) (@coder)` is stage `Implement (delta)` owned by `coder`. |
| Section | The trimmed text under a `## <heading>` line, up to the next ATX heading outside a fenced code block. A blank section reads as absent. |
| Progress ledger | `## Progress`, or an existing `## Progress log`. Each flip appends one line. |
| Goal, Decisions, Result | Written by `rimz teams record`, the `blackboard_record` tool, or the members directly. |

`scratch::board_stage` and `scratch::board_section` read through the link wherever it points and treat a missing or unreadable board as having no stage. Writers are stricter: `board::LockedBoard::open` requires the link to resolve inside this room's archive and the manifest to name an owner (and, when the caller names a team, that team). A board can therefore be readable but refuse writes.

### The board lock

`RuntimePaths::board_lock` is one lock file per canonical worktree, under the shared runtime root (`board-write/<sha256 of the path>.lock`), so it serializes writers across rooms. Registration, `record`, `flip`, both re-wake producers, the stall-nudge helper's recheck and enqueue (`crates/rimz/src/harness/stall_nudge/helper.rs::queue`), and GC's removal of a team run (keyed on the manifest's `checkout`) take it. `LockedBoard` holds it until it is dropped, so a flip keeps it through the signal append, owner delivery, and flip compaction, and releases it before the CLI settles the team report.

### Readers

| Reader | What it takes from the board |
|---|---|
| `teams list`, `teams show` (`cli/teams/list.rs`) | The stage and owner. The stage's age is the `at` of the newest `team.stage` flip in `stage_flips` for this instance whose destination is the board's stage. A flip rotated out of the active event log leaves the age unknown, and a hand edit back to a stage the cohort once flipped to shows that older flip's age. |
| `CohortState::for_cohort` (`cli/teams/list.rs`) | Only `done` reads the board: a Success headline maps to `done` only when the unit's board is at `Done` (below) |
| `rimz teams wait` (`launcher/team_join.rs`) | `Done` settles the wait, and the `Result` section is the JSON `result` (below) |
| The sidebar's pipeline line | `scratch::board_run` folds the ledger into run and stage times ([sidebar.md § Team units and pipelines](../sidebar/sidebar.md#team-units-and-pipelines)) |
| The launcher's owed wake and `Team` pending wait | The stage of each open team run's worktree. `Done` ends both ([Launcher debt and the team wait](#launcher-debt-and-the-team-wait)) |
| `scratch::holding_team` | Automatic worktree removal ([worktrees.md § Protection facts](./worktrees.md#protection-facts)) |
| `resume::inspect_team_hold` | A fresh launch's one-team-per-checkout rule ([fleet.md § One team per checkout](./fleet.md#one-team-per-checkout)) |
| `launch_context` | A member's launch identity: the pipeline with the live stage bracketed, or the board already at `Done` |
| `teams stop` (`crates/rimz/src/cli/teams/cohort.rs::stop`) | A board short of `Done` prints that the checkout stays held, with the resume and release commands |
| `idle_stop::decide` | A pending idle stop of a team seat holds (`Hold::Board`) until the seat's board reads `Done` ([loops.md § Idle stop](./loops.md#idle-stop)) |
| A loop condition's `team.stage` term (`crates/rimz/src/harness/when.rs::evaluate`) | The stage at the task's scope ([loops.md § Condition planning](./loops.md#condition-planning)) |
| The stall-nudge helper | The open visit's stage and start, through `scratch::parse_board_run` under the board lock |

`teams list` and `teams show` share one instance build. Beside the board stage it carries the pipeline (the team's declared `stages`, else the owned stages in role order, then the implicit `Done`), and each armed signal subscription's newest acting run-log record and newest heard signal ([loops.md § The display commands](./loops.md#the-display-commands)). Its PR and CI line comes from the published sidebar projection (the snapshot's `worktree_groups`) with no forge call of its own, so an absent PR line is not proof that no PR exists.

`CohortState::for_cohort` maps the published group's shared unit headline, matched by member row identity, to `blocked` (Waiting or Failed), `paused`, `working`, `sleeping`, `idle`, or `done`. A cohort with no published row uses `UnitStatus::from_members` without a pipeline. A Success headline without a `Done` board maps to `idle`, even though the cockpit and tab suffixes can show the turn verdict's ✓. Member `needs_you` details are diagnostic and never override the state.

`rimz teams wait` resolves each cohort once, then polls `board_stage` at its worktree every 500 ms. An exact `Done` settles it completed. Any other stage, or no board, reads the published snapshot for progress and liveness. When the cohort is gone from `address::team_cohorts`, the wait reads the board once more and settles completed on `Done` and failed (`cohort ended before Done`) otherwise, so a flip that races the members' exit is never reported as a failure. It never scans the event log or subscribes to `team.stage`: signals do not replay, and a blocking CLI cannot receive one.

### Ledger stamps

A ledger line is `- <stamp> @<by>: <from> -> <to> — <note>`, or `opened <to>` in place of the transition when the board had no stage. The stamp is RFC 3339 with its UTC offset, written in the machine's configured time zone (`board::stamp`). `scratch::board_run` also reads stamps written without an offset, in seconds or minute form, as times in the configured zone.

`board_run` starts the run at the first parseable entry and moves the start to each later flip out of `Done`. It records the end at the last flip into `Done`, and only while the board stage is `Done`. A `Done -> Done` re-flip moves neither. Malformed entries are skipped, and the note after ` — ` never supplies a transition.

## Recording an entry

`rimz teams record` and the `blackboard_record` tool call `board::record` for Goal, Decisions, or Result. Progress and Stage refuse with `FlipSection`, since only a flip writes them. The text comes from the argument, `--file`, or stdin.

`board::record` normalizes the text (carriage returns removed, trimmed), refuses blank input, and writes `- <stamp> @<by>: <text>`, indenting each nonblank continuation line two spaces so it cannot become a heading or a `Stage:` line. Under the board lock it reads, inserts the entry after the last nonblank line of the section, and publishes atomically inside the run directory. A missing section is created in Goal, Decisions, Progress, Result order. A missing or empty board gets all four under `# Blackboard`, without a `Stage:` line. It emits no store record, signal, delivery, or compaction, and prints only `recorded <Section> @<by>`.

## Flipping a stage

`rimz teams flip [TEAM#LANE] <stage> "<note>"` resolves its target through `board_context::resolve`, the same as `record`:

- An explicit `TEAM#LANE` selects its live cohort, falling back to the audit-store hold (`resume::inspect_cohort_hold`).
- Without one, the worktree is `RIMZ_WORKTREE_PATH`, or else the nearest directory between the cwd and the Git root whose team link resolves (`nearest_team_checkout`). Its live cohort is selected, falling back to `resume::inspect_team_hold`.
- Several live cohorts of one team in the worktree refuse with a `rimz teams stop` hint. Cohorts of different teams refuse and ask for `--team`.

`flip` needs a live or held cohort. `record` with an address resolves it the same way. `record` without an address needs neither, only a linked run with a named owner: an unscoped human entry accepts that owner, and a member writes as its own team. A member whose cohort works in another worktree is refused.

The caller is a member (`Flipper::Member`) when it belongs to the selected cohort, and the user (`Flipper::User`) otherwise. An agent from another cohort is refused. `flip` loads the team definition and checks its trust. `record` loads neither. A held cohort flips with no members, as the user. A flip to `Done` ends its board-stage hold (the receipt prints `checkout released`) without removing the checkout. Stop and the death backstop settle such a cohort's team run, so the report step usually finds nothing to send. A run the backstop has not yet reached still reports completed to a live launcher.

`team_stage::flip` then runs six steps:

1. **Resolve the owner.** The team's stage declarations must validate (`spec::validate_team_stages`, `Config`), and a role must own a stage (`NoOwners`). The destination must be a declared pipeline stage or `Done` (`UnknownStage`), and a stage other than `Done` must have an owning role (`UnownedStage`).
2. **Lock and read.** `LockedBoard::open` takes the board lock and resolves the link to this room's run. A missing link refuses with `BoardErr::Unlinked` and tells the user to relaunch or resume the team. A link to another team's run, or to a run whose manifest names no team, refuses with `BoardErr::WrongTeam`, naming the link, the owner, and the fix: `rimz teams stop <team>`, then `rimz teams resume <team>`. A missing board inside a matching run reads as empty. The current stage is the flip's `from`.
3. **Check a hand-off.** A hand-off is a member leaving a stage its role owns for one it does not own, `Done` included. Before any write it requires `git status --porcelain=v1 --untracked-files=all` over the checkout, with `:(exclude).rimz/team`, to be empty, and refuses with the dirty paths (`DirtyWorktree`). The link is exempt even when exclude registration failed, and ignored files never appear. A worktree outside Git has nothing to commit and passes. Any other `git` failure, dubious ownership included, refuses (`GitStatus`).
4. **Rewrite the board.** The first `Stage:` line becomes `Stage: <to> (@<owner>)`, or `Stage: Done`. Without one, the line goes after a leading `# ` heading or at the top. The ledger line goes at the end of the Progress section, which is created when absent. Newlines in the note become spaces. The board is published atomically.
5. **Open the stage.** The flip appends the `team.stage` signal and fires its subscriptions, then delivers a `STAGE` message to the owner at the `done` boundary ([loops.md § Team signals](./loops.md#team-signals)). `Done` stops the shared language servers of the locked checkout instead (`lsp::registry::stop_checkout`), and a self-owned stage or an owner with no live seat sends nothing. A failed signal append or owner dispatch returns `PartialFlip`, which names what completed and prints the flip command to re-run. A failed subscription fire or language-server stop only logs.
6. **Compact the flipper.** On a member's hand-off to a stage another role owns, the flipper's pane gets its compaction command when its context has reached the threshold. The threshold is the role's `flip-compact`, else `[harness] flip_compact`, else 120k tokens for a role that owns `Plan` and 180k otherwise (`config::Team::flip_compact`). `off` at either level disables it, and a user flip never compacts. The queued command ranks ahead of queued prompts and carries the threshold as its `over_hand_off_limit` premise, so it is withdrawn only when the row at typing is under the threshold or its cache is cold ([Message premises](./messaging.md#message-premises)). Each attempt over the threshold appends an `Assist::FlipCompact` record, whether it sent, queued, or was refused. It is best-effort enrichment and never fails the flip. A flip to `Done` never compacts, because no member works after it. [Idle compaction](./messaging.md#idle-compaction) is separate and reads no board.

RimZ serves the `blackboard_flip` and `blackboard_record` tools (`crates/rimz/src/mcp_tools/blackboard.rs`) to every role seat of a staged team and to no other launch (`crates/rimz/src/harness/launch_reminders.rs::LaunchReminders::board_seat`). They resolve neither an address nor a directory: the caller's recorded launch (`ancestry::resolve_launch_caller`) names its own live cohort, whose `TeamCohort::board_checkout` is the board, and a caller with no recorded launch or on no live team is refused with the shell command in the hint. The flip tool refuses, writing nothing, while another live cohort of the caller's team works in that checkout, through `team_stage::refuse_shared_board`, the rule `rimz teams flip` applies to the cohorts it selects; an addressed `TEAM#LANE` flip selects only that lane's cohort, so it is not refused beside one in another lane. The flip tool then runs `flip_cohort` as that member, and the record tool writes as the member's role and answers `recorded <Section> @<role>`.

After `flip` returns, or fails with `PartialFlip` once the board is written, `flip_cohort` settles the team report for the move the board made ([Team reports](#team-reports)): the re-run a `PartialFlip` prints flips from the stage it opened, so it cannot reopen the run itself. A report failure leaves the landed flip standing: the CLI prints it as a `report` line, and after a `PartialFlip` it is logged beside the flip's error.

## Resume re-wake

A team that comes back (any resume or restart of its members the exec wrapper runs, or rebirth) prompts at most one member: the owner of the board's current stage gets a re-wake, a resumed leader gets the resume continue while no stage is open, and nobody is woken at `Done`. A [`rimz teams resume` PROMPT](#a-team-resume-prompt-replaces-the-wake) replaces that wake. Messages already queued for a member are still delivered once its pane binds, so another member can take a turn on mail it was already owed. A member that comes back without its conversation opens with no launch prompt: a team restart's order is `unbriefed`, so `crates/rimz/src/launcher/relaunch.rs::build_relaunch` leaves out the `SWAP_BRIEFING` that `rimz agents restart` and a wake give a fresh session, and a fresh member of a team restart learns of a wait or subagent still outstanding only when it fires or reports.

A re-wake opens the board's current stage again for its owner: it appends `team.stage` with `from == to` and `by = "rimz"`, and delivers a `STAGE` notice telling the owner to continue from the board's last Progress line. It reads the board under the lock but never edits it, never checks the worktree, and never compacts. `stage_flips`, which `rimz transcript` renders, skips re-wakes.

`team_stage::with_rewake` holds the shared rule. It acts only for a root member whose role owns the board's current stage, and only when that stage is not `Done`. A team with no owned stages, a missing or foreign link, or a board without a `Stage:` line leaves no stage open (`Rewake::Closed`); `Done`, another role's stage, a member with no role, and a member a notice, a prompt, or its return's `teams resume` PROMPT already covers are skipped (`Rewake::Skipped`). Two producers call it:

| Producer | When | Notices that already cover the member |
|---|---|---|
| `team_stage::rewake_resumed`, from the exec wrapper | Every `Resume` action that runs through `rimz agents exec`: cohort resume, lane restore, the partial-live lane split, `agents restart`, `teams restart`, and rebirth. It runs after the wrapper stamps `rimz.agent-resumed`, which revives the ended card ([model.md](../agents/model.md)), and before the wrapper spawns the provider. A member that comes back fresh never reaches it: its wrapper runs a `Launch` action and has no card to attach (`exec_attach_target`), so registration is its only producer. The wrapper triggers queued-head delivery after the re-wake. It answers a `ResumeWake`: `Stage` when it queued a notice, which also stands in for the continue an `agents restart` request asked for (`continue_session`); `Leader` while no stage is open ([below](#the-leader-stands-in-while-no-stage-is-open)); otherwise `Nobody`, which a failed team load or board read also answers, logged, without failing the resume. | One still queued, or one delivered at or after the cutoff the wrapper takes just before the resume stamp, which precedes the provider, or one withdrawn at or after that cutoff because the member was prompted |
| The registration branch of `team_stage::react_lifecycle` | A root member registers: a resume, a fresh launch into an open stage, or `/clear`, since a registration does not say which it is | One still queued, or one delivered within one prompt delivery window before the registration, or one withdrawn in that window because the member was prompted |

Providers whose definition sets `registers_lazily` (built-ins and plugins that declare `registers-lazily`) emit no registration until their first turn, or never, so no registration ends their hold: a lazy provider's notice is held as provider start pending for one delivery window after the resume stamp, and the host sweep then types it, in the same paste as a prompt queued ahead of it. A non-lazy provider's notice is held as provider start pending until it registers or one delivery window passes. A fresh lazy launch into an open stage is re-woken only at its first registration.

A member prompted since the re-wake's cause is not re-woken, since that prompt already woke it (`RewakeCause::prompted`). For the wrapper, that is a card whose `last_prompt_at` is later than the copy the wrapper read before it spawned the provider; when that read failed, the wrapper re-wakes. For a registration, it is a prompt within one prompt delivery window before the registration and strictly later than the enqueue time of the newest Stage notice recorded for the member's card, in the live queue or the history. A prompt that predates that notice cannot stand in for it: the member took it before the stage was opened to it, so a registration that follows the notice timing out unconfirmed still re-wakes. With no Stage notice recorded for the card, the window alone decides. The notice a re-wake queues carries the card's prompt stamp as a premise (the wrapper's copy, or the stamp at the registration), so a later prompt that lands before the notice is typed withdraws it, and that withdrawn notice is what the table's last column counts.

The cutoffs are why both producers can run for one resume without a double notice. The wrapper re-wakes before it spawns the provider (`crates/rimz/src/cli/agents_cmd/exec.rs::launch_and_supervise`), so its notice is queued before that provider can register, and the registration's check finds it still queued, or delivered within its window. The wrapper's pre-spawn cutoff still separates attempts: a notice from an earlier attempt is older than the cutoff, so a member that dies again right after its notice is still re-woken, while one delivered or withdrawn from the cutoff on counts for this resume. The reactor's window covers Codex registering in the same turn the typed notice started. Both checks run under the board lock, so a wrapper and a registration racing for one member cannot both enqueue.

The check reads the live queue and the message history together under the workspace lock (`Store::list_messages_and_history`). An acknowledgement moves a record from one to the other under that lock, so an ack landing mid-check cannot hide it. The history append is best-effort: when it fails, a delivered notice is in neither list and the next producer re-wakes once more. When the hook replays a lifecycle receipt after a crash (`team_stage::replay_lifecycle`), the registration branch delivers the notice without appending or firing the signal again.

### The leader stands in while no stage is open

When `with_rewake` finds no stage open and the resumed member sits in the seat that leads its team, `team_stage::rewake_resumed` answers `ResumeWake::Leader`, and the wrapper records the resume continue (`resume.auto_continue_text`, a `System` message at the `Done` gate) through `crates/rimz/src/cli/agents_cmd/exec.rs::record_resume_continue`, on the provider's resume command line for a kind whose resume takes a prompt, unless the text opens a slash command or a model hold stands on the card ([messaging.md](./messaging.md#turn-opening-injection-sites)), and queued otherwise, however the old card stood and with no spend check. That seat is the one `crates/rimz/src/harness/spec.rs::prompt_leader` gives a team's launch prompt and so a `teams resume` PROMPT, and `crates/rimz/src/harness/team_stage.rs::leads_resumed_team` matches a member to it through `crates/rimz/src/config/effective.rs::TeamLeaderSeat` (shared with `@leader` in `crates/rimz/src/address.rs::resolve_leader`): in a team with roles, by the role its `leader` names; in a roleless layout team, by the member's `launch_ordinal` against the index of the cell its `leader` names in the layout as written (`crates/rimz/src/config/effective.rs::LoadedTeam::leader_seat`), because a member row records the kind `--harness` or `--tier` routed its cell to. A roleless member with no ordinal, or any member of a team whose layout no longer resolves, gets no continue, so at most one seat takes it. Every loaded team carries its `leader` (explicit, or defaulted at load through `crates/rimz/src/harness/spec.rs::default_team_leader`), the built-in `peer` included (`claude`). It follows every resume of the leader's seat the wrapper runs, a single `agents restart` of the leader included. No continue is queued when the card was prompted after the wrapper's pre-spawn read, or when a `teams resume` PROMPT (a record with a `team_return`) is already queued for the card; other mail queued for the card, due now or held for later, does not stop the continue: a queued continue waits beside that mail, and one on the command line goes ahead of it; a queued continue carries a `NotPromptedSince` premise, so a prompt that lands before it is typed withdraws it. `rimz agents restart --no-continue` sets `ExecRequest::no_continue` (omitted when false), which suppresses it, and a blank `auto_continue_text` sends none. Registration never stands a leader in, because it cannot tell a return from a first launch: a leader that comes back with no conversation, like one at its first launch, gets nothing. At `Done`, or while another role owns the open stage, the leader gets nothing either.

### A team resume PROMPT replaces the wake

`crates/rimz/src/launcher/mod.rs::queue_resume_prompt` queues the PROMPT to the leader before any pane opens, and on a team resume it lists every member the return brings back in `MessageRecord::team_return`: a resumed member by its launch id and epoch, a fresh one by the launch id and epoch its launch was given ([store.md](../store.md#what-is-in-it) owns the field). `RewakeCause::return_prompted` makes `with_rewake` skip a listed member at its listed launch and epoch while the PROMPT is `Queued`, `Claimed`, or `Sent`. Once it is `Delivered`, a re-wake is skipped while its cutoff (`RewakeCause::cutoff`) is at or before `delivered_at`: a wrapper resume that began before the delivery, or a registration within a prompt's delivery window after it. A withdrawn or failed PROMPT covers nobody. A leader answered `Leader` takes no continue either, because its continue yields to the queued PROMPT. A later return wakes as usual: a wrapper's cutoff falls after the old delivery, a registration past the delivery window does too (a `/clear` or a provider resumed by hand at the same launch and epoch), a fresh launch mints a new launch id, and a swap raises the epoch.

The rule slips in two cases, each a spare Stage notice beside the PROMPT. A listed member whose wrapper takes its cutoff only after the leader has taken the PROMPT gets one, and so does a fresh member that registers more than a delivery window after the PROMPT was delivered.

## Team reports

A reporting agent-launched team (launched with `--report` / `report: true`, or through a booked loop fire) reports its leader to the launcher once per `Done`, with one `TEAM_REPORT` from `@rimz` (`HarnessNotice::TeamReport`). A direct agent team launch without `--report` / `report: true` still opens a team run stamped `report_to: nobody` so `join` and `rimz teams wait` follow the board without reporting. The report rides that team run: a `RunRecord` whose `team` field holds the leader's `launch_id` and the `<team>#<channel>` instance. [scripting.md](./scripting.md#completion-folding-lifecycle-observations) owns the record and its lifecycle fold.

`run::create_peer_prompt` opens a team run for the seat that receives the launch prompt, the run's leader, when an agent launched it, the prompt is nonempty, and the leader's adapter has native root turn hooks. A user launch, a promptless launch, and a resume open none. While open, the run takes `fold_team_lifecycle`, which keeps the leader's newest final message at each turn end, follows the leader onto a new conversation row, and never settles the run. A molt keeps the leader's launch, so the run's hooks keep finding it by launch id (`open_team_run`), and the fold sets the run's kind to the replacement's when it rebinds the run to the replacement's session (`rebind_session`). Team seats open no per-turn peer runs, so launcher messages to them report nothing.

### Settlement

| Event | Run | Message (when `report_to` is `launcher`) |
|---|---|---|
| A flip into `Done` while the run is open, from any stage (`team_report_on_flip`) | Completed, with the report's message id when reporting | `TEAM_REPORT`, gate `Done`, to the launcher's current row |
| A flip out of `Done` | `reopen_team_run` opens a fresh run with the previous run's task, leader, reader, and report policy, but only when the cohort's newest run is terminal | None now. The next `Done` reports if `report_to` is `launcher`. |
| The cohort ends: no live members, or every member's recorded process dead (`fleet::ended_team_runs`) | Completed when the board reads `Done`, otherwise failed with `cohort ended before Done` | `TEAM_REPORT` as a success or a failure |
| `agents stop` or `teams stop` reaches the leader | Canceled, as the leader's newest run (`crates/rimz/src/launcher/stop.rs::stop_run`) | None |
| Rebirth of the leader, or a failed leader launch | Failed (`run::fail_peer_run`, which falls back to the open team run) | None |
| Restart of the leader | Its open peer turn alone fails (`run::fail_peer_turn`); the team run stays open for the board's `Done` | None |
| The launcher or the leader row is gone at settlement | Completed or failed by the board | None |

Each reporting stretch reports once: the report settles the run, so a later flip into `Done` finds none open. A flip into `Done` whose report failed before the settle leaves the run open, and re-running it from `Done` sends the report. The report is queued before the terminal write, so a crash between the two re-reports at the next `Done` rather than losing this one. `settle_team_run` is a compare-and-set: a reporter that loses it cancels its own message, so two flips, or a flip and the death backstop, never both report.

Cohort death is settled by `settle_ended_teams`, called from the sidebar's digest backstop and from the launcher's parked exec wrapper ([subagents.md § Backstops](./subagents.md#backstops)). Both need a live launcher. A hand-edited `Done` with a live cohort reports nothing at the edit, and settles completed at the next flip into `Done` or when the cohort later ends, whichever comes first. A resumed cohort has no run, so after death settlement its next `Done` reports nothing.

### No-report teams

An agent-launched team without `--report` / `report: true` (outside a loop fire) carries `report_to: nobody` on its team run and on its seats' `AgentState.report_to`. Settlement still selects it: `team_report_on_flip`, call timeouts, and the death backstop publish the leader's response and mark the run completed, timed out, or failed exactly as for a reporting run, but queue no message, store no `report_message_id`, and return `TeamReportOutcome::Detached`, so the flip receipt prints `none: the team was launched without --report; rimz teams wait <team>#<lane> blocks on Done`. `reopen_team_run` copies the policy from the newest run, so the stretch after a flip out of `Done` keeps `report_to: nobody`.

### Launcher debt and the team wait

Debt does not select a `nobody` run. `fleet::owed_team_runs` keeps only runs that report to the launcher, and it feeds the owed-wake team term (`harness/owed.rs`) and the `Team` pending wait (`harness/schedule/pending.rs`). `ended_team_runs` reads every open run, so a dead no-report cohort is still settled.

An owed team run whose board is not at `Done` projects a `Team` pending wait on its launcher: a resting launcher displays working until `Done` or cohort-death settlement. Its operational status stays sleeping for delivery and [prompt-cache keepalive](./messaging.md#prompt-cache-keepalive). Both the debt and the wait end when the board reads `Done`, even while the run is still open.

### The memory line

Each report ends with `Memory: <board path>`, a host path. A flip passes its receipt's board, the canonical file in the run directory, so the path survives checkout removal. The death backstop passes `scratch::durable_board_path`, which falls back to the checkout's link path when the link no longer resolves.
