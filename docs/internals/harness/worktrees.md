# RimZ-owned worktrees

> The life of a RimZ-owned Git worktree: the ownership marker, creation and seeding, the proof that a branch's work landed, every path that removes a tree, and read-only checkout status. The domain code is [`worktree.rs`](../../../crates/rimz/src/worktree.rs) and its eight private submodules. [fleet.md](./fleet.md) maps the harness around it. Users read [cli/worktree.md](../../reference/cli/worktree.md) for the commands and the [worktrees guide](../../guide/worktrees.md) for the workflow.

A managed worktree is one Git checkout of the repository, on its own branch, whose whole life RimZ runs. RimZ creates the tree for a line of work, seeds it with the untracked files an agent needs, and reclaims it once the work has landed. The tree's name is also a [channel](./messaging.md#channels), so `@coder#feat-a` addresses the agent working inside it.

The subsystem stands on its own. `rimz worktree new`, `list`, `cd`, `path`, `merge`, `remove`, `sweep`, `status`, and `rimz gc` work whether or not an agent ever launches into a tree, and an agent launch calls the same domain entry points when it does. What agents do inside a tree belongs to [fleet.md](./fleet.md).

## The one rule: RimZ touches only what it marked

Every managed operation starts by reading `rimz-worktree.json`. A checkout without that marker belongs to the user: `remove`, `merge`, `sweep`, `gc`, and wrapper cleanup all skip or refuse it, even when its path matches the configured directory template exactly. That one check is what lets RimZ delete directories and branches without endangering a checkout someone made by hand.

The marker lives in the worktree's Git admin directory (`.git/worktrees/<name>/rimz-worktree.json`), so the checkout carries no RimZ metadata and needs no `.gitignore` entry. `crates/rimz/src/worktree.rs::WorktreeMarker` holds these fields:

| Field | Meaning |
| --- | --- |
| `version` | Schema version, `MARKER_VERSION` (4). |
| `name` | Worktree directory and channel name, in its dashed spelling. |
| `branch` | The branch checked out in the tree. |
| `base_branch` | The branch the tree was cut from, when one can be named. First choice for the [comparison ref](#choosing-the-comparison-ref). |
| `base_ref` | The full commit id of the base at creation. Last-resort comparison ref. |
| `from_pr` | Pull-request number for a `--from-pr` tree. |
| `repo_root`, `worktree_path` | The repository the tree was created from, and where the tree lives. |
| `created_at` | Creation time. It bounds the lane's [attribution lifetime](../agents/attribution.md#selecting-records). |
| `loop_fire` | The loop fire whose launch's `-w` created the tree (`stamp_loop_fire`), or, on a tree an older RimZ cut for each fire of a task, that fire; omitted on every other tree. |
| `external` | How the checkout of an external pull request was confirmed: `confirmed_by` (`prompt` or `flag`) and `agent`, the calling agent's name or kind when an agent ran it. Omitted on every other tree, and on one made before RimZ recorded it. |
| `pr_head` | The full commit id of the PR head a `--from-pr` tree was checked out at, by every checkout strategy. The [entry check](#reusing-a-tree) reads a `HEAD` at or behind it as no work, since a fork or review-only tree has no upstream that resolves. Omitted on every other tree, and on one made before RimZ recorded it, where only the landed verdict and an upstream clear a clean tree. |

Creation writes the marker through `write_marker`, a temp file renamed into place. One later write exists: `stamp_loop_fire` records the loop fire a tree was cut under through the same writer and keeps every other field, `version` and `created_at` included. So `created_at` is the birth of the tree's current incarnation, and a tree removed and recreated under the same name gets a fresh one.

`base_branch`, `from_pr`, `loop_fire`, `external` and `pr_head` are `#[serde(default)]` options, so a marker that lacks them still deserializes and its tree still cleans up; the marker takes no `deny_unknown_fields`, so an older binary reads a marker that carries `loop_fire`, `external` or `pr_head`, and this one reads the `loop_task` an older RimZ wrote on a tree it cut for a fire. Tests in [`worktree/tests.rs`](../../../crates/rimz/src/worktree/tests.rs) pin that. A new marker field needs the same treatment.

### Two spellings of a tree's path

A tree's path has two spellings, and code that matches an agent or a cohort to a tree must know which one it holds. The marker's `worktree_path` is the configured directory joined verbatim. Discovery (`discover_owned`) keeps the path `git worktree list --porcelain` reports, which is the resolved path when the `[agents.worktree] dir` template passes through a symlink.

| Spelling | Carried by |
| --- | --- |
| Marker `worktree_path` | The launch cwd (`LaunchCheckout::cwd`), so every agent's recorded worktree path, launch records, cohort reconciliation, `rimz worktree remove` and `merge` (which build the path from the template) |
| Git's reported path | `worktree list`, `sweep`, `gc`, lane resume (`crates/rimz/src/cli/agents_cmd/resume.rs::local_worktrees`) |
| Canonical path | Wrapper cleanup: the exec wrapper canonicalizes the entered path before it calls `rimz worktree cleanup` |

Agent and cohort path matches stay lexical, after `normalize_path_lexical`. Removal protection also tries the candidate's canonical spelling when it exists, so a resolved pin holds a candidate spelled through a symlinked template. Pins themselves are not canonicalized: an agent's template-spelled record can still miss a Git-spelled sweep candidate. The Git identity check for an [unmarked checkout](#which-repository-a-launch-uses) also canonicalizes.

## Module map

| Path | Owns |
| --- | --- |
| [`worktree.rs`](../../../crates/rimz/src/worktree.rs) | The marker, creation, launch checkout resolution, dirty and landed status, the protection set and removal assessment, landing, sweep, discovery, and the `git` helpers. |
| [`worktree/landed_memo.rs`](../../../crates/rimz/src/worktree/landed_memo.rs) | Shared commit-pair proofs and their best-effort cache file. |
| [`worktree/pr.rs`](../../../crates/rimz/src/worktree/pr.rs) | `--from-pr`: strategy selection, head resolution through the forge CLI, fork push wiring, PR ref fetching, the branch holder, and the forward-only local branch. |
| [`worktree/include.rs`](../../../crates/rimz/src/worktree/include.rs) | `.worktreeinclude` copying and its containment rules. |
| [`worktree/link.rs`](../../../crates/rimz/src/worktree/link.rs) | `.worktreelink` directory symlinks. |
| [`worktree/hooks.rs`](../../../crates/rimz/src/worktree/hooks.rs) | Machine-local lifecycle command execution and bounded failure tails. |
| [`worktree/exclude.rs`](../../../crates/rimz/src/worktree/exclude.rs) | `info/exclude` registration for linked directories and team scratch patterns. |
| [`worktree/own_lane.rs`](../../../crates/rimz/src/worktree/own_lane.rs) | Deriving a checkout's own lane channel identity from the project root and checkout path. |
| [`worktree/status.rs`](../../../crates/rimz/src/worktree/status.rs) | Read-only checkout and `--branch` status combining live local Git reads (including trunk, comparison ref, and ahead/behind counts), ownership marker metadata, `RemoteRepo` forge identity, and the room's cached `pr-state.json`. |
| [`cli/worktree.rs`](../../../crates/rimz/src/cli/worktree.rs) | The `rimz worktree` commands and the hidden `cleanup` helper. |
| [`cli/worktree_protection.rs`](../../../crates/rimz/src/cli/worktree_protection.rs) | Gathering pane, agent, loop-task, team-board, and workflow-run facts for each removal caller. Explicit removal and merge delegate to the launcher builders below. |
| [`launcher/worktree_entry.rs`](../../../crates/rimz/src/launcher/worktree_entry.rs) | The named-worktree entry check, `EntryRefusal`, relaunch command formatting, and the room-spanning protection builders (`runtime_protections`, `occupancy_protections`, `explicit_removal_protections`). |
| [`harness/worktree_entry.rs`](../../../crates/rimz/src/harness/worktree_entry.rs) | The facts behind the entry check: occupancy, Git state, and last recorded activity. |
| [`launcher/checkout.rs`](../../../crates/rimz/src/launcher/checkout.rs) | Launch-checkout settlement: `resolve_launch_checkout` (unmarked-checkout entry, the `worktree.created` signal), and the `confirm_cross_repo_worktree` decision. |
| [`cli/launch_interaction.rs`](../../../crates/rimz/src/cli/launch_interaction.rs) | Terminal checkout decisions and notices. The cross-repository prompt it presents (`confirm_cross_repo_worktree_with`) remains in `cli/mod.rs`. |
| [`cli/gc.rs`](../../../crates/rimz/src/cli/gc.rs) | The worktree area of the aggregate `rimz gc` report. |
| [`cli/agents_cmd/exec.rs`](../../../crates/rimz/src/cli/agents_cmd/exec.rs) | The exec wrapper that enters a tree and triggers cleanup when the agent exits. |
| [`launcher/reconcile.rs`](../../../crates/rimz/src/launcher/reconcile.rs) | Cohort relaunch into a tree that already exists. |

The domain module runs Git through `crate::proc::git_command` with `LC_ALL=C` and returns typed `WorktreeErr` values. Prompts, confirmations, and reports live in the CLI layer. A `WorktreeErr` message reaches the user as written, so each refusal carries its fix in its own text (`use --force to remove it`, `pass --branch <name> for a review-only checkout`).

## Creating a worktree

A fresh tree from `create` or `create_from_pr` goes through six steps. Reuse of an existing marked tree returns before step 2 ([reuse](#reusing-a-tree)).

1. Resolve the name. `parse_requested_name` validates each `/`-separated segment (ASCII alphanumerics, `_`, `-`). A `/` names the branch directly while the directory and channel take the dashed spelling: `feat/login` gives branch `feat/login` in directory `feat-login`. `--branch` overrides the derived branch without changing the directory. An omitted name becomes an adjective-noun pair seeded from a UUIDv7 (`available_auto_name`). Each retry mixes the attempt number into the seed and appends it as a suffix, for up to 64 attempts, until the directory is unused. A PR tree's omitted name is `pr-<N>`.
2. Resolve the base ([choosing the base](#choosing-the-base)). A PR tree skips this policy and records the trunk ([from a pull request](#from-a-pull-request)).
3. Add the tree. `add_worktree` runs `git worktree add` in one of three shapes: `--no-track -b <branch> <path> <base>` for a new branch, `--track -b <branch> <path> origin/<branch>` for a same-repository PR head, and `add <path> <branch>` for an existing local branch.
4. Write the marker. Ownership begins here, so a failure at this step leaves an ordinary unmanaged Git worktree.
5. Seed the tree: `.worktreeinclude` copies, then `.worktreelink` symlinks, both best-effort ([seeding](#seeding-worktreeinclude-and-worktreelink)).
6. Run the `created` hook. `finish_worktree` waits for the configured command, and a failure rolls the tree back ([lifecycle hooks](#lifecycle-hooks)).

Both creation entry points, and both PR strategies that create a tree, converge on `add_worktree` and `finish_worktree`.

### Choosing the base

[`WorktreeConfig`](../../../crates/rimz/src/config/worktree.rs) carries the per-machine `dir` template and an optional `base`. The `dir` default is `../{repo}-worktrees`, where `{repo}` is the repository basename and a relative template resolves from the repository root. `rimz worktree new --base` overrides the configured `base`. When neither is set, the caller's `crates/rimz/src/worktree.rs::LaunchBase` picks the default:

| `LaunchBase` | Chosen by | Unset `base` means |
| --- | --- | --- |
| `Configured` | `rimz worktree new`, and agent or supervised launches that name no team and pass no `--from-trunk` | `head` |
| `Team` | Agent and supervised launches that name a team or pass `--from-trunk` | `fresh` |

Each base value resolves to a commit for `base_ref` and records a `base_branch`:

| Base | Cuts from | `base_branch` records |
| --- | --- | --- |
| `head` | Local `HEAD` | The current branch (none on a detached `HEAD`) |
| `fresh` | The remote-tracking ref of the [repository trunk](#resolving-the-repository-trunk)'s default branch (`refs/remotes/origin/<default>`) | `origin/<default>`, such as `origin/main` |
| Any other value | That literal ref | The local branch the ref names, otherwise the value as written |

Only a `Team` tree with a `fresh` base, set or defaulted, fetches before cutting (`fetch_team_trunk`). A `Configured` tree with `fresh` cuts from the local `refs/remotes/origin/<default>` as last fetched. The fetch runs these steps:

1. Read the cached `refs/remotes/origin/HEAD` target. When it is absent, discover the default branch with `git ls-remote --symref origin HEAD` (falling back to the [repository trunk](#resolving-the-repository-trunk)'s default branch on failure).
2. Fetch `+refs/heads/<default>:refs/remotes/origin/<default>` with `--no-tags --no-recurse-submodules`. The fully qualified refspec avoids collisions with local branch names, while markers and warnings keep the short `origin/<default>`.
3. When step 1 discovered the branch, point `refs/remotes/origin/HEAD` at it. Unlike `git remote set-head --auto`, this works before the remote-tracking ref exists.

Discovery and fetch each run through `git_network_output`: `proc::run_bounded_output` with `TRUNK_FETCH_TIMEOUT` (60 seconds) and `GIT_TERMINAL_PROMPT=0`. A failure returns a `crates/rimz/src/worktree.rs::TrunkFetchFailure` that the CLI prints as a warning, and the tree cuts from the last-fetched `origin/<default>` when it resolves, otherwise from local `HEAD`. A repository with no `origin` skips the fetch: a defaulted `fresh` falls back to `head`, while an explicit `fresh` keeps its missing-ref error.

Before adding a fresh non-PR tree, `create` computes an optional `crates/rimz/src/worktree.rs::StaleBase`: how far `base_branch` trails its upstream, from local refs and without fetching. A tree cut from the remote trunk skips the check, and a fallback to `HEAD` keeps it. The observation travels through `CreatedWorktree` and `LaunchCheckout`, never the marker, and `crates/rimz/src/cli/worktree.rs::new_worktree` and `crates/rimz/src/launcher/checkout.rs::resolve_launch_checkout` report it through the CLI on stderr after creation. The check is enrichment: any Git or parse failure leaves it silent.

### Reusing a tree

A launch that names an existing marked tree reuses it, subject to the CLI's [named-worktree entry and cohort checks](../../reference/cli/agents.md#relaunch-into-a-named-worktree), and `CreatedWorktree.reused` marks that. Plain `rimz worktree new` refuses an existing directory with `Exists`. `new --from-pr` names a tree that records the PR or holds its same-repository branch ([from a pull request](#from-a-pull-request)). A reused tree is never re-seeded, never runs the `created` hook, reports zero included and linked counts, and emits no `worktree.created` signal. `report_created` prints `reused NAME` with only the path and branch lines, the source line when the tree is external, and the next-step line.

`rimz worktree new` refuses a name that live agents hold as a named lane (`crates/rimz/src/harness/lanes.rs::admit_worktree_name`), and refuses `root`, the project checkout's lane (`worktree::admit_fresh_name`, which `worktree::resolve_fresh_worktree` also calls at creation), while no tree of that name exists. An existing tree skips both admissions and goes to creation, which names it under `--from-pr` when it records the PR or holds the PR's branch, and otherwise refuses it as existing. A launch applies the same admission when the tree does not exist yet (`admit_launch_worktree_name` in `harness/lanes.rs`), as do `rimz workflow run -w` and a shell loop fire's `worktree`, and the palette's New-mode draft and where picker run `worktree::admit_fresh_name`, so a `root` request is refused before any launch work. After a fresh creation, `new` archives any messages left in that channel with the reason `channel recreated`.

`crates/rimz/src/launcher/worktree_entry.rs::check` is the entry check. It reads the marker and returns for a missing, unmarked, or occupied tree, then delegates to `crates/rimz/src/launcher/worktree_entry.rs::enter_marked` (which `reconcile_cohort_launch`'s `Closed` arm also calls). `enter_marked` prints the fresh-launch notice for `--existing`, and only after that inspects Git, so an occupied tree or an `--existing` launch pays no Git status. A tree that holds no work by `crates/rimz/src/launcher/worktree_entry.rs::holds_work` (no uncommitted files, and a `HEAD` landed on the comparison branch, or contained in its branch's upstream or in the marker's `pr_head`, through `crates/rimz/src/worktree.rs::head_is_published`; a landed verdict Git cannot settle counts as not landed) prints the same notice and is entered. Only a tree with work refuses, via `crates/rimz/src/launcher/worktree_entry.rs::refuse`, with its facts and `--existing` command (and resume command for a closed cohort). `check` runs after cross-repository consent and before checkout resolution, from `crates/rimz/src/launcher/mod.rs::settle_layout` and `crates/rimz/src/launcher/supervised.rs::prepare`. Single agents enter it directly, and cohorts enter only from `Absent`. Loop fires (including a team fire whose cohort reads `Absent`, while a team or multi-agent fire into its own closed cohort still meets `enter_marked`), harness-owned runs, explicit resumes, and generated names skip `check`.

The facts behind the check come from the harness. `crates/rimz/src/harness/worktree_entry.rs::occupied` applies `harness::takeover::read` to cached alive snapshot rows. `crates/rimz/src/harness/worktree_entry.rs::read` takes a marked tree and owns the landed memo load and save, Git inspection, and the newest Audit activity at or under the tree, ended agents included. Both lexical and physical checkout paths match.

### Which repository a launch uses

A launch creates its tree under the repository the command starts in. `resolve_launch_checkout` takes its repository from `ResolvedWorkspace::launch_repo_root`: the main-repository root of the starting directory, or the room root when the start is outside Git. It returns the cwd every pane in the layout gets and the worktree name that becomes the channel. It fails with `LaunchWorktreeRequiresRepo` when neither path is a Git repository.

The `rimz worktree` commands choose their repository differently. `crates/rimz/src/cli/worktree.rs::run` resolves the workspace through `WorkspaceResolver::resolve` from the current directory or `--root`, and that resolver ignores the pane's room pin. Run from inside another repository, `rimz worktree list`, `merge`, `remove`, and `sweep` act on that repository. `rimz worktree status` resolves its own `PATH` argument (default `.`) to its canonical Git top level before that check, and chooses the caller's pinned room (`WorkspaceResolver::resolve_participant`) when the top level lies under that room's project root, else static repository resolution (`--root` overrides both). `rimz gc` resolves through `resolve_participant`, so it acts on the room's pinned project root.

A launch asks before it creates a tree under a repository other than the room's. `crates/rimz/src/launcher/checkout.rs::confirm_cross_repo_worktree` asks through the launch interaction, and the CLI prints both roots and warns that the room will not list, remove, or garbage-collect that tree. A terminal gets a default-no confirmation, and non-terminal stdin refuses via `crates/rimz/src/launcher/mod.rs::UnattendedRefusal::CrossRepo` (exit 3 in the CLI; 2 on `-p` and `--stay false`) with a `--root <current-git-root>` hint. Declining resolves to `crates/rimz/src/launcher/mod.rs::LaunchOutcome::Declined`, which CLI launch front doors return as `crates/rimz/src/launcher/mod.rs::LaunchOutcome::DECLINED_EXIT_CODE` (`4`) with `Launch aborted; nothing changed.` and no extra error line. Cohort relaunch reconciliation resolves its tree path from the same launch root.

A launch that names an existing checkout without a marker can still enter it, without adopting it. The domain returns `Unmarked`, and `crates/rimz/src/launcher/checkout.rs::resolve_launch_checkout` passes the name to `crates/rimz/src/worktree.rs::resolve_unmanaged_launch_checkout`. That accepts only a linked worktree of the launch repository: the same Git common directory, the checkout's own top level, and not the main checkout. The user then confirms entry at a terminal (default no; declining exits `4`), and non-terminal stdin refuses via `crates/rimz/src/launcher/mod.rs::UnattendedRefusal::UnmanagedCheckout` (exit 3 in the CLI; 2 on `-p` and `--stay false`). An accepted checkout gets its cwd and channel with no marker and no seeding, so removal and cleanup never touch it.

`crates/rimz/src/launcher/answer_channel.rs` carries the same two confirmations, structured `crates/rimz/src/launcher/worktree_entry.rs::EntryRefusal` work-in-progress refusals, typed launch receipts (`crates/rimz/src/launcher/answer_channel.rs::LaunchReceipt`), and the split barrier (`ChildMessage::Placing`, [Placement](./fleet.md#placement)) over an inherited `AF_UNIX` `SOCK_STREAM` socketpair named by `RIMZ_LAUNCH_ANSWERS` for palette launches. `crates/rimz/src/cli/mod.rs::dispatch` adopts the descriptor via `crates/rimz/src/cli/launch_interaction.rs::install_answer_channel` before any subcommand spawns a child, re-arming `FD_CLOEXEC` and closing the original raw descriptor via `crates/rimz/src/child_process.rs::adopt_inherited_fd_if` (which verifies the descriptor is open before allocating its helper pair and never aliases it). `crates/rimz/src/launcher/answer_channel.rs::AnswerChannel::adopt_from_env` ignores the channel whenever `crates/rimz/src/harness/ancestry.rs::CallerIdentity::from_env` sees an agent, `crates/rimz/src/sandbox/view.rs::is_forwarded` is true, a hook frame is active (`crates/rimz/src/utils/env.rs::current_frame`, since a frame's environment names another process's descriptors), or the descriptor is not a connected non-listening Unix stream socket (`getpeername` succeeds) above stdio (`> 2`); `crates/rimz/src/child_process.rs::command` removes `RIMZ_LAUNCH_ANSWERS` from every child it builds and `crates/rimz/src/sandbox/relay.rs::build_host_env` strips it. Over the channel, `CrossRepo` carries both roots without `--root` advice (sharing the prompt text with the CLI through `crates/rimz/src/launcher/checkout.rs::cross_repo_prompt`), any EOF, host drop, or unparseable reply declines (exit `4`) or, after `Placing`, fails the placement, and `crates/rimz/src/cli/launch_interaction.rs::LaunchInteraction::send_refusal_if_any` writes `LaunchRefusal::WorkInProgress` before the CLI exits on a work-in-progress refusal.

### From a pull request

`--from-pr <number|url>` creates a marked tree for a pull request, or names the tree that already serves it. `crates/rimz/src/worktree/pr.rs::create_from_pr` validates a URL's host and repository against `origin` before any network call. It then scans `discover_owned` for a marker recording the requested PR and returns that tree as reused, whatever NAME or `--branch` asked for, before the forge CLI or a fetch; an owned tree whose marker cannot be read fails the scan as it fails `discover_owned`, never as a match. Otherwise review-only exits come before the forge head lookup, which selects same-repository or fork handling.

Head resolution picks one of four strategies:

| Condition | Strategy | Branch | Pushes |
| --- | --- | --- | --- |
| `--branch` given, or the name was branch-style | Review-only | The requested branch, at the exact PR head commit | Not configured |
| `origin` has no supported forge CLI, or `gh`/`gt` is not installed | Review-only | Derived from the worktree name | Not configured, and the reason is reported |
| The forge CLI reports a same-repository head | Same-repository | The PR head branch | Upstream is `origin/<branch>`, the PR's own branch |
| The forge CLI reports a fork head | Fork | The head branch, or `<owner>/<branch>` when that name is taken | `branch.<b>.remote` is the fork URL, `branch.<b>.merge` the head ref |

The forge module owns the head query: `crates/rimz/src/forge.rs::ForgeCli::pr_head_args` builds the `gh pr view` or `gt api` call (passing `-R <origin URL> --no-input` from `crates/rimz/src/forge.rs::RemoteRepo::origin_url`, which strips HTTP(S) userinfo and any SSH password and writes `git+ssh` and `ssh+git` as `ssh`; see [gt-reference.md](../../externals/forge/gt-reference.md)), and `crates/rimz/src/forge.rs::ForgeCli::decode_pr_head` parses it. The same-repository decision uses the CLI's cross-repository verdict when it has one, and otherwise compares the head repository with the `origin` slug, case-insensitively.

Review-only and fork checkouts fetch the forge's PR ref (`Forge::pr_refspec`) into a per-process temporary ref, `refs/rimz/pr/<N>-<pid>-<nonce>`, resolve its object id, and delete the ref through a `Drop` guard. Shared `FETCH_HEAD` never decides the checkout, so concurrent PR checkouts cannot cross-contaminate. A same-repository checkout fetches `refs/heads/<branch>` into `origin/<branch>` instead. Every network call is bounded: `PR_HEAD_COMMAND_TIMEOUT` (10 seconds) for the forge CLI query and `PR_FETCH_TIMEOUT` (120 seconds) for a fetch, which runs with `GIT_TERMINAL_PROMPT=0` so a credential prompt fails instead of hanging a launch.

After that fetch and before `add_pr_worktree`, `crates/rimz/src/worktree/pr.rs::origin_branch_tips` reads `git ls-remote --heads origin`, and `crates/rimz/src/worktree/pr.rs::external_record` compares each branch tip with the fetched head. A match leaves the marker's `external` empty. A listing that cannot be read, a timeout included, counts as no match, and `ExternalPrHead::branches_unread` carries the reason into the warning. No match returns `WorktreeErr::PrExternal` unless the caller passed an `ExternalCheckout`, which the marker then records; nothing exists yet, so the refusal leaves no tree, branch, or temporary ref. The test is an exact tip match read after the fetch, so a branch that moved between the two reads, a `refs/pull` head the forge has not yet updated, and a merged PR whose branch was deleted all read as external: the error is on the side that warns. A match proves the commit is on a branch of `origin`, not who wrote it. A same-repository checkout fetches the head branch from `origin` itself and skips the check. `rimz worktree new` handles `PrExternal`: it prints the warning, takes `--allow-external` or a yes at the terminal, and repeats the domain call with the consent, so an external checkout fetches twice.

On the fork strategy, `crates/rimz/src/worktree/pr.rs::fork_checkout` calls `add_pr_worktree` before it writes the branch's remote and merge configuration. The `created` hook therefore runs before that push configuration exists.

#### The same-repository branch holder

Once the forge CLI names a same-repository head branch, `crates/rimz/src/worktree/pr.rs::same_repo_checkout` finds the checkout holding it through Git's worktree list, including trees outside the configured directory, before any fetch. The main checkout and an unmarked holder refuse with `PrBranchConflict`, and a marker recording another PR refuses with `PrWorktreeMismatch`. Any other holder is named as reused: no fetch, no ref moved, no marker write, whatever name the caller asked for. The holder's tip is the user's to move, since its tree can carry work the PR head lacks.

With no holder, the fresh destination is validated (`Exists` for an occupied directory) before the fetch, and `crates/rimz/src/worktree/pr.rs::prepare_local_pr_branch` readies the branch. An absent branch is created tracking `origin/<branch>` by `git worktree add`. A local tip equal to the PR head, or an ancestor of it, is adopted, the latter moved forward with a compare-and-swap `update-ref`, and its upstream set to `origin/<branch>`. The holder lookup runs again after the fetch, right before `prepare_local_pr_branch`, so a tree that took the branch during the fetch stops the checkout as a holder found before it would; the re-read narrows that window but does not close it, since `update-ref` does not refuse a checked-out branch. A tip with commits the head lacks refuses with `PrBranchConflict` before the local branch moves or anything is created; the fetch has already updated `origin/<branch>`. Fork and review-only strategies always need a fresh tree.

#### The PR tree's base

A freshly created PR tree records the [repository trunk](#resolving-the-repository-trunk) as `base_branch` (`crates/rimz/src/worktree/pr.rs::pr_marker_provenance`, through `resolve_trunk`), so the ordinary landed proof reclaims it once the pull request's content reaches the trunk, whether the PR merged, squashed, or rebased.

### Seeding: `.worktreeinclude` and `.worktreelink`

`git worktree add` checks out tracked files and nothing else, so the `.env` and local config an agent needs never follow it. Two optional files at the repository root fill that gap. Both are read from the main checkout at creation:

- `.worktreeinclude` lists glob patterns, one per line. Each match is copied into the new tree at the same repo-relative path. `*` stays within a path component, `**` crosses directories, a leading `*` matches dotfiles, and a matched directory copies recursively.
- `.worktreelink` lists relative directory paths, one per line. Each is symlinked into the new tree with an absolute link target and registered in the tree's effective `info/exclude` as an anchored `/<path>` pattern. It is for heavy machine-local data whose contents do not depend on the branch, such as model or fixture caches.

Both files skip blank lines and `#` comments, and both confine every source to the project root. Absolute entries and entries containing `..` are skipped with a warning. An include match under `.git`, or one that is the new tree or lies inside it (a `dir` template under the repository root), is skipped silently. An include match that is itself a symlink is skipped, and every copied file is re-checked against the canonicalized root, because `glob`'s `**` descends through symlinked directories and a committed symlink could otherwise pull host files into a tree an agent reads. A link source must canonicalize to a real directory inside the root, and an existing destination is never replaced.

Seeding is best-effort. A missing file is a silent no-op. A pattern that matches nothing, a failed copy, or an unlinkable directory warns through `tracing` and is skipped, and the tree and its agents still launch. Neither file can run a command, which is why both stay outside project trust ([trust.md](./trust.md)).

Git usually resolves a linked worktree's effective `info/exclude` to the repository's shared `.git/info/exclude`. A linked directory's pattern therefore also hides that path in the main checkout and in sibling worktrees.

### Team scratch patterns

A staged team registers Git exclude patterns for its scratch link before its panes start. Fresh launch, explicit cohort resume, and place-first team restore all register through the same harness entry, `crates/rimz/src/harness/team_notes.rs::register`. An unstaged team registers nothing. A staged team adds `/.rimz/team`, with no trailing slash because it names a symlink. When its canonical launch directory is below the Git checkout root, it also adds `/<path from the root>/.rimz/team`, escaping the gitignore metacharacters `\`, `*`, `?`, `[`, and `]` in that prefix.

`worktree::exclude_team_scratch` appends only missing lines, publishes the effective `info/exclude` atomically, and warns without blocking on a Git or filesystem failure. The patterns hide matching untracked names in the main checkout and every sibling worktree. RimZ never removes a line it registered.

Excluded files do not show in `git status --porcelain`, so a landed tree holding only those entries is clean. Removal deletes checkout-local extras and the archive link, but copies or deletes no archive content: the board and stage notes already live in room state. What the team keeps there and how registration chooses a run are owned by [teams.md](./teams.md).

### Lifecycle hooks

[`WorktreeHooks`](../../../crates/rimz/src/config/worktree.rs) carries two optional commands from machine config, `created` and `removed`. Project config neither overrides them nor turns them into trust items, and the seed files never execute anything. Validation refuses a blank command both at config load and at each lifecycle entry point, since launch config loading is lenient. The [guide](../../guide/worktrees.md#prepare-the-tree-with-a-hook) owns the command and environment contract.

`hooks::run_hook` has exactly two fire sites:

| Event | Fire site | When | Runs in |
| --- | --- | --- | --- |
| `created` | `finish_worktree` | After the marker, includes, and links | The new tree |
| `removed` | `remove_checkout` | After a successful `git worktree remove`, before branch deletion | The repository root |

`run_hook` returns at once when no command is configured, without spawning. Otherwise it runs `sh -c` with null stdin through `proc::run_bounded_output`: captured stdout and stderr, a separate process group, and a ten-minute deadline (`hooks::TIMEOUT`) that includes draining output after the direct child exits. A timeout kills the group. The runner sets the five contract environment variables from the marker and leaves the rest inherited. A failure tail keeps the last 4096 bytes and 20 lines of each stream, and successful output is discarded.

A failed `created` hook rolls the tree back with a forced removal. A tree that created its branch goes through `remove_marked_worktree(force = true)`, which also deletes the branch. A tree that checked out an existing local branch goes through `remove_checkout` alone, which keeps the branch. Either way the rollback fires `removed` to undo partial setup, and the call returns `WorktreeErr::CreatedHook`. That error carries the hook failure and the rollback outcome (`tree removed`, or `rollback failed: <error>`), followed by the config key to fix.

So a fresh tree with a configured `created` hook stays marked only when the hook succeeded, with two exceptions. A failed rollback can leave a marked tree, such as a locked one, and `crates/rimz/src/worktree/tests.rs::failed_created_hook_reports_rollback_failure` pins that case. SIGINT or SIGTERM interrupting RimZ during the hook leaves a marked tree with no rollback. The marker stores no hook state, and a later named launch can reuse such a tree with or without `--existing` without rerunning the hook, so remove it before retrying. A tree that existed before a hook was configured is never initialized retroactively.

A failed `removed` hook only emits `tracing::warn!` and does not change the removal result. Detached wrapper cleanup has null stdio and garbage collection can run unattended, so this teardown is best-effort and nobody may see the warning.

The hook events share their names with two [loop signals](../../reference/cli/events.md#reserved-families), which fire from other places:

- `worktree.created` comes from `crates/rimz/src/worktree.rs::emit_worktree_created`, called by `new_worktree` and `crates/rimz/src/launcher/checkout.rs::resolve_launch_checkout` after a fresh creation, so after a successful hook. A launch skips the signal, with a debug log, when the store does not open.
- `worktree.removed` comes from `crates/rimz/src/worktree.rs::retire_removal`, so every caller that retires a removed tree emits it ([branch deletion and retirement](#branch-deletion-and-retirement)). A hook rollback calls no retirement and emits no signal.

### Who triggers creation

| Caller | Entry | Notes |
| --- | --- | --- |
| `rimz worktree new` | `crates/rimz/src/cli/worktree.rs::new_worktree` calls `create` or `create_from_pr` | No launch. The PR path can name an existing tree instead of creating one. |
| Agent layouts and teams | `crates/rimz/src/launcher/mod.rs::settle_layout`, through the launcher's `checkout::resolve_launch_checkout` to the domain resolver | A tree that already exists is entered as it is, once the [entry check](#reusing-a-tree) admits the launch. Nothing on this path removes one. |
| Supervised `-p` runs, scheduled loop launches included | `crates/rimz/src/launcher/supervised.rs::prepare_supervised`, through the same resolver | See below. |

A `created` hook failure on a supervised run comes before the launch batch and the run record, so no pane or launch row exists. The loop caller routes that error through `crates/rimz/src/cli/loop_cmd/run.rs::record_task_error` to `TaskFire::finish_error`, which records `LoopRunResult::Errored` with the error text.

## Status: dirty and landed

`status(path, marker, memo)` answers the two questions every removal decision needs.

A tree is dirty when `git status --porcelain` prints anything, untracked files included. `WorktreeStatus::changed_files` counts those lines, and `dirty()` tests whether the count is nonzero. `ahead` is the ancestry commit count when available, and `target` records the selected comparison ref.

A tree is landed when the branch's content already exists on the ref it should return to. Landing is proven, never assumed: `content_landed` answers `Landed`, `Unlanded`, or `Unknown`, and anything short of `Landed` keeps the tree. `worktree list` shows the verdict in its `STATE` column (`landed`, `unlanded`, `unknown`) and as `landed: true | false | null` in JSON.

### Resolving the repository trunk

Every RimZ surface that names a repository trunk resolves it through one rule (`crates/rimz/src/worktree.rs::resolve_trunk_with`): candidate branch names are the branch `refs/remotes/origin/HEAD` points at (under `refs/remotes/origin/`), then `main`, then `master`, without repeats. For each name, `refs/heads/<name>` wins (short form `<name>`), else `refs/remotes/origin/<name>` (short form `origin/<name>`), else the next candidate; an `origin/HEAD` target falls through only when neither `refs/heads/<name>` nor `refs/remotes/origin/<name>` resolves. Lookups require exact refs and never use Git revision DWIM, so a same-named tag cannot resolve as trunk. The result (`crates/rimz/src/worktree.rs::ResolvedTrunk`) carries the default branch name (`default_branch`) and the exact full refname (`full_ref`), deriving the short display form (`short_ref`) from `full_ref`, and returns none when no candidate resolves. Git operations that take the trunk as a revision use `full_ref` (or the already-resolved trunk OID in sidebar diff stats), while printed and persisted surfaces keep the short form. Reads are local only with no network calls.

Worktree operations read through `crates/rimz/src/worktree.rs::resolve_trunk`. The sidebar's ref readers (`crates/rimz/src/sidebar/refresh/git_refs.rs`) apply the same `resolve_trunk_with` over loose refs and `packed-refs` in process with no `git` fork on the files backend, and over `git for-each-ref` plus `git symbolic-ref` (when `refs/remotes/origin/HEAD` is absent from `git for-each-ref`) on a reftable backend (`crates/rimz/src/sidebar/refresh/git_refs.rs::resolve_reftable_trunk`), falling back to `crates/rimz/src/worktree.rs::resolve_trunk_bounded` under `crates/rimz/src/sidebar/refresh/mod.rs::GIT_COMMAND_TIMEOUT` only when `git_refs::resolve` declines in diff-stats refresh. A loose ref file that holds anything but an object id (a symbolic-ref branch, a torn write) reads as unresolved and never falls through to its `packed-refs` entry, which git leaves stale under it. A fallback probe that times out is an error, apart from "no trunk": diff-stats refresh then keeps the entry's prior facts ([What the sidebar asks](#what-the-sidebar-asks)).

### Choosing the comparison ref

`crates/rimz/src/worktree.rs::checkout_comparison_ref` owns the comparison-ref rule for both marked and unmarked checkouts, and `comparison_ref` delegates to it for marked trees. For a marked tree it takes the first that applies:

1. The marker's `base_branch`, while it resolves and has not been superseded.
2. The [repository trunk](#resolving-the-repository-trunk) (`resolve_trunk`).
3. The marker's `base_ref`, when it still resolves to that exact commit.

For a checkout with no marker, `checkout_comparison_ref` returns the repository trunk ref when one resolves, or none.

A base branch is superseded once it is not an ancestor of the trunk and is itself content-landed on the trunk. This serves stacked work: a feature cut from another feature branch is measured against that branch while it is a live destination, and against the trunk once that branch has merged. A base branch that is an ancestor of the trunk stays the comparison.

No usable comparison ref means `Unknown`.

### The content-landed ladder

`crates/rimz/src/worktree.rs::content_landed` tries cheap proofs before expensive ones, accepting an optional precomputed ahead count (skipping rung 1) and an optional per-command timeout. CLI callers pass no timeout, while the sidebar passes `crates/rimz/src/sidebar/refresh/mod.rs::GIT_COMMAND_TIMEOUT`. Any timed-out Git call in the ladder (including rung 2 tree lookup and rung 3 merge-tree) returns `Unknown` immediately and never falls through. Non-timeout failures keep their normal mapping: a failed `rev-list` or `log` call returns `Unknown`, so a broken repository keeps its trees, and a rung 3 that cannot run, including a failed scratch-directory setup, proves nothing and falls through to rung 4.

| Rung | Check | Verdict |
| --- | --- | --- |
| 1 | `rev-list --count <comparison>..<head>` is zero | Landed: nothing was committed past the comparison. |
| 2 | Both refs have the same tree object | Landed: identical content, whatever the history. |
| 3 | `merge-tree --write-tree <comparison> <head>`, using a throwaway object directory that adds nothing to the repository's object store, produces the comparison's own tree | Landed: the branch adds nothing, even when patch context drifted. |
| 4 | `log --right-only --cherry-pick --no-merges <comparison>...<head>` lists commits | Landed if the head's tree appears in `log <head>..<comparison>`, otherwise Unlanded. |
| 5 | Rung 4 lists nothing and the head side has no merge commits | Landed. |
| 6 | Rung 4 lists nothing and every head-side merge commit's tree appears in the comparison's last `LANDED_BASE_SCAN_CAP` (500) commits | Landed: a merge-back landing. Otherwise Unlanded. |

Rung 4 carries the squash case. Patch residue alone does not mean unlanded: a squash landing followed by more trunk commits leaves residue while the work is in. Finding the branch tip's exact tree in the comparison's exclusive history proves the destination once held the branch's complete final state. That scan is uncapped, because a landing can be arbitrarily far back. This rung is pinned by `crates/rimz/tests/integration/worktree.rs::gc_sweeps_rewritten_worktree_whose_tip_tree_landed` and `crates/rimz/tests/integration/worktree.rs::worktree_sweep_removes_squash_landed_worktree_after_same_line_trunk_edit`.

Together the rungs cover rebased, cherry-picked, squash-landed, and merge-back shapes without trusting ancestry alone or any sidebar state.

### The landed memo

`crates/rimz/src/worktree/landed_memo.rs::LandedMemo::proof` resolves the comparison and head refs to commit oids together and delegates to the same lookup and store path as `crates/rimz/src/worktree/landed_memo.rs::LandedMemo::proof_oids`, which accepts already-resolved commit oids, a known ahead count, and an optional timeout. Both entries share one cache file, so proofs computed by CLI worktree commands and sidebar diff-stats passes serve each other. Shallow boundaries and replace refs can change a proof without changing either oid, so `LandedMemo::load` and `LandedMemo::load_bounded` disable cache reads and writes when the repository is shallow, has any `refs/replace/` ref, or fails or times out an eligibility probe. Proofs are still computed then. `Unknown` is never cached. `LandedMemo::save_if_dirty` persists only when a proof was added since load. The same memo serves the base-branch supersession proof, the branch-deletion proof, and the sidebar landed check.

The cache is `<git common dir>/rimz-landed-memo.json`, outside the checkout and shared by the repository's linked trees: `{ "version": 1, "entries": { "COMPARISON_OID:HEAD_OID": { "landed": true, "ahead": 0, "seen_at_ms": 0 } } }`. A missing, unreadable, or unsupported-version file reads as empty. `seen_at_ms` records when the proof was computed: hits do not refresh it, and entries older than 30 days are ignored and recomputed. `save` merges with the file on disk, keeping the newer entry per key, drops expired entries, and publishes through the atomic cache writer. The memo is an acceleration, never a durable record.

### Inspecting every tree

`inspect` pairs Git status with the protection set's holders in a `WorktreeState`. `inspect_owned` loads and saves one memo and runs `inspect` over the discovered trees through `utils::parallel::bounded_map` with eight workers, returning them in input order. A tree whose inspection fails gets an unknown status, so it is kept. Listing and sweeping share this projection.

The loop scheduler enumerates trees for each-worktree tasks through `discover_owned_cached` (called from `harness/schedule/fire.rs` and `harness/schedule/probe.rs`). It caches the `git worktree list` rows per repository for 60 seconds, invalidated when the common directory's `worktrees/` entry changes, and revalidates every marker by stat on each call.

### What the sidebar asks

The sidebar's git-stats refresh (`sidebar/refresh/git_stats.rs`) uses the same proof with different inputs, so its worktree header can disagree with `worktree list`.

- Its landed marker is measured against the [repository trunk](#resolving-the-repository-trunk), never the marker's `base_branch`. Zero commits ahead is landed. A clean tree with commits ahead uses `LandedMemo::proof_oids` with the resolved trunk and HEAD oids, the already-known ahead count, and `GIT_COMMAND_TIMEOUT`; non-oid fallback trunk refs bypass the memo and call bounded `content_landed` directly. Each pass loads at most one `LandedMemo` per repository common directory lazily when a checkout reaches the landed check, shares it across parallel workers, and calls `save_if_dirty` once at the end of a publishing pass. A timed-out or failed landed probe publishes no verdict and omits `commit_key` so the next commit-due pass re-probes. A branch counts as trunk only when it matches the resolved default branch (`crates/rimz/src/sidebar/refresh/git_stats.rs::is_trunk_branch`; [sidebar.md → Worktree groups](../sidebar/sidebar.md#worktree-groups)).
- Its `did_work` marker answers whether the tree has done any work of its own. HEAD equal to the marker's `base_ref` is no work. Otherwise `crates/rimz/src/worktree.rs::trunk_first_parent_commits` collects the trunk's first-parent chain under `GIT_COMMAND_TIMEOUT` (scan capped at `LANDED_BASE_SCAN_CAP`). A tree that only tracked the trunk sits there, and a tree carrying its own commits does not. For oid-resolved trunks, `crates/rimz/src/sidebar/refresh/git_stats.rs::GitRefreshState` retains one first-parent set per repository common directory and trunk oid across checkouts in a pass and across passes while the trunk oid holds; non-oid fallback trunks take an uncached bounded scan. A failed or timed-out scan is not stored and publishes no `did_work` verdict.

The sidebar reads markers through `read_marker_from_checkout_metadata`, which follows the checkout's `.git` file directly on every call and forks no Git process. A process-wide memo shares successful parses across threads, revalidated by the marker's full file stamp (device, inode, size and mtime) on every call. It retains at most 1,024 entries, evicting the oldest first. A changed or evicted marker is read again, while missing files and errors are never cached. This relies on every marker writer using `write_marker`'s temp-then-rename, never an in-place rewrite. The read-modify-write source, `read_marker_for_worktree`, stays uncached.

## Landing on the comparison branch

`rimz worktree merge` lands a tree's branch on its comparison branch in two calls: `landing_plan` picks the destination, and `land` moves it.

`crates/rimz/src/worktree.rs::landing_plan` resolves the marked tree and starts from `comparison_ref`. A local branch is the target as it is. A remote-tracking comparison maps to the local branch whose upstream is that ref (`git for-each-ref --format='%(refname:short) %(upstream:short)' refs/heads`), otherwise to the trunk's local branch. With neither, it refuses with `NoLandingTarget`. `LandingPlan::target` names the local branch in prompts, receipts, and errors. Status comparison stays remote-tracking, so `list` still reads `unlanded` until the local destination is pushed.

The target branch must be checked out somewhere in `git worktree list --porcelain`, or the plan refuses with `TargetNotCheckedOut`. The CLI confirms the named destination before landing, or accepts `--yes`. Non-terminal stdin without `--yes` refuses.

`crates/rimz/src/worktree.rs::land` checks, in order: no pane or live agent inside the source tree (explicit-removal [protection facts](#protection-facts), refusing with `MergeInUse`), the target still checked out at the planned checkout, no rebase, merge, cherry-pick, or revert in progress in either checkout, both checkouts clean, and the marked branch still checked out in the tree. Then it runs these steps:

1. Rebase the tree onto the target with `rebase.updateRefs=false`. On failure, run `rebase --abort` (best-effort, its own error discarded) and return `RebaseFailed`.
2. Recheck that the tree is clean, and that the target checkout has not moved, switched branch, or become dirty (`TargetChanged`).
3. Advance the target with `merge --ff-only` to the rebased head.

`land` never creates a merge commit and never forces. The tree stays marked afterwards, and `sweep` or `gc` reclaims it once the proof passes.

## Removing a worktree

### Protection facts

Git state alone cannot make removal safe: a tree can be clean and landed while someone still has a shell open in it, a loop task needs it later, a team board is short of `Done`, or a workflow run has not finished. `ProtectionSet` holds normalized occupied or pinned paths. A candidate checkout is protected when any of those paths equals it or lies inside it.

The CLI gathers pane cwds from the mux and agent rows from the store, and `protection_set_from_runtime` folds them. Task, team, and workflow pins enter through `ProtectionSet::insert_loop_task`, `ProtectionSet::insert_team`, and `ProtectionSet::insert_workflow_run`:

- A pane contributes its cwd, unless it is sidebar chrome (which inherits its view's cwd without working in that tree) or the caller's own pane.
- A live agent contributes its recorded worktree path and its process cwd.
- An agent of unknown liveness contributes its recorded path, under `Occupancy::Unproven` only.
- A dead agent, or any agent bound to the caller's own pane, contributes nothing.
- An armed machine, instance, or granted project loop task contributes its root, its run directory, and its named `worktree` path when set. `crates/rimz/src/harness/schedule/catalog.rs::worktree_pins` is the shared rule: live and paused non-held tasks pin until their deadline (equality is expired), while held and disabled tasks do not. Fan-out tasks pin only their root. Invalid actions or triggers do not release pins.
- A team board short of `Done` contributes its checkout root. `crates/rimz/src/harness/scratch.rs::holding_team` reads the board once through the root's `.rimz/team` link, following foreign links too. The first `Stage:` line decides. No stage, or a read error other than not-found, holds the tree. `Done`, a missing board, and a dangling link hold nothing. The label comes from the linked `run.json`, falling back to `unknown`. A board anywhere else in the checkout is not read.
- A `.rimz` that is itself a symlink (shared through `.worktreelink`) holds nothing, since the board behind it belongs to the checkout it shares. `crates/rimz/src/harness/team_notes.rs::register` enforces the same rule when it refuses to register a team there.
- An unended workflow run contributes its recorded checkout and the directory each of its open steps holds (`crates/rimz/src/store/workflow_run.rs::Record::protected_paths`: the checkout first, then each open step's base, since a step under a `workflow` call's `cwd` works outside the checkout), read from every recorded room by `crates/rimz/src/store/workflow_run.rs::unended`. An ended run contributes nothing. A strict read fails on a room whose runs directory cannot be listed or that holds a run record this RimZ cannot read, and a best-effort read skips either. A run in the project checkout whose open steps hold no other directory lies outside every linked worktree, so containment alone excludes it.

`crates/rimz/src/harness/schedule/catalog.rs::load_worktree_pins` reads machine `loop.toml` and every workspace's instance file strictly, plus project tasks from every root returned by `crates/rimz/src/trust.rs::granted_roots_with_roots` (skipping unreadable project task files with a debug log), and applies `TaskCatalog::from_layers` within each root. A missing instance file is empty. Any unreadable machine or instance listing or source fails the whole protection read, since a room's tasks can pin another room's tree. Arming is read leniently: a missing overlay defaults machine and instance tasks to live and project tasks to disabled.

`crates/rimz/src/store/workflow_run.rs::unended` reads the unended runs of every recorded room under the RimZ home, since a run can be started from another room. A strict read fails the whole gather on a room whose `owned/workflow-runs/` directory cannot be listed, naming it; a best-effort read skips that room. Both skip a record this RimZ cannot read, with a warning, so it protects nothing. The homes an older RimZ's table-format runs left are not read.

Paths are normalized lexically (`.` and `..` folded) before comparison, so `/repo/../repo-worktrees/demo` matches `/repo-worktrees/demo`. Every pin is also compared with the candidate's canonical spelling when it exists, and a missing candidate matches lexically only ([two spellings](#two-spellings-of-a-trees-path)).

Callers differ in occupancy, the own-pane exemption, and which facts they require. `cli/worktree_protection.rs` fixes them per caller. Explicit removal and merge build theirs through `crates/rimz/src/launcher/worktree_entry.rs::explicit_removal_protections` and `crates/rimz/src/launcher/worktree_entry.rs::occupancy_protections`, which resolve the room of each root once per workspace id:

| Caller | Occupancy | Own pane exempt | Loop tasks | Team boards | Workflow runs | Missing facts |
| --- | --- | --- | --- | --- | --- | --- |
| `worktree remove` (`for_explicit_removal`) | `ProvenLive` | Yes | Ignored | Ignored | Best-effort, every room | An unreadable roster, mux, or run source protects nothing. Readable runs still hold. |
| `worktree merge` (`for_merge`) | `ProvenLive` | Yes | Ignored | Ignored | Not gathered | Roster and mux best-effort. Merge leaves the checkout in place and can run inside its own workflow. |
| Wrapper cleanup, `worktree cleanup PATH`, supervised retry (`for_wrapper_cleanup`) | `Unproven` | Yes | Required | Read at PATH | Required, every room | Roster and mux best-effort. A task-source or run-source failure keeps the tree. No tree enumeration. |
| `worktree list` (`for_listing`) | `Unproven` | No | Best-effort | Read at every owned tree | Best-effort, every room | An unreadable source contributes no holders of its kind. Readable runs still hold. |
| `worktree sweep`, `rimz gc` (`for_automatic_gc`) | `Unproven` | No | Required | Read at every owned tree | Required, every room | A roster, task-source, run-source, or owned-tree listing failure fails the gather. `gc` skips its worktree area, and `worktree sweep` exits 1 under its protection-facts context. |

Listing and automatic sweeping enumerate owned checkouts with `worktree::discover_owned` to gather their board pins, and the domain inspection then enumerates again. A board read failure protects only that tree. The worktree domain takes pins only and never reads boards or run records. Explicit removal and merge leave boards to the user's decision.

Unattended reclamation uses `Unproven`, so an agent RimZ cannot prove dead still holds its tree. For runtime occupancy, a person naming one tree has already decided, so `ProvenLive` lets only a running process or an open pane hold it, and a stale session record left by a crash never blocks the command that would retire it. Workflow pins hold independently of runtime occupancy.

### The assessment

`WorktreeState::keep_reasons` returns every `KeepReason` in fixed precedence: `InUse`, `Dirty`, then `Unlanded` or `Unknown`. Empty means removable. Every removal caller uses this classifier with its own facts.

`ProtectionSet::holders` names agent handles (using the full roster as peers), counts protected panes with no agent, and lists deduplicated loop-task names, team names, and workflow runs. All pins are `InUse`, rendered as `loop task NAME`, `team NAME`, then `workflow run ID`. JSON carries `workflow_runs` after `teams`, an array of `{id}` objects, `[]` when none. Runs deduplicate by id. One holder reached through several paths counts once.

| Verdict | `worktree remove` | Wrapper cleanup | `sweep` and `gc` |
| --- | --- | --- | --- |
| Removable | Remove the tree and delete the branch | Remove, note it on stderr | Remove, count the bytes |
| `Dirty` | Refuse. `--force` removes | Prompt `keep / remove / shell` at a terminal, keep otherwise | Keep: "uncommitted changes" |
| `Unlanded` | Refuse with commit count, target, and merge hint. `--force` removes | Same as `Dirty` | Keep: "unlanded work" |
| `Unknown` | Refuse with the unproven-work fix. `--force` removes | Same as `Dirty` | Keep: "unknown" |
| `InUse` | Refuse, naming the holder. `--force` warns and removes | Skip silently | Keep: "in use" |

The domain owns every refusal. `worktree::remove` returns `WorktreeErr::InUse`, `Dirty`, `Unlanded`, or `Unproven` for the first reason, and `--force` skips the refusal. An unlanded tree with no ahead count or target refuses as `Unproven`. The CLI renders holders from the same protection set. `sweep` groups kept trees by their first reason and shows the others, and `gc` lists every reason and holder. Both serialize the domain sweep records, with a `reasons` array per tree.

Sweep reads one protection snapshot before it removes any candidate. A task booked, a board reopened, or a workflow run started during the pass can still lose its tree, the same window an arriving agent has. Wrapper cleanup reads boards and runs after its 300 ms roster grace.

Cohort relaunch reconciliation never removes worktrees; a closed cohort enters directly when the tree holds no work and refuses otherwise with resume and `--existing` commands ([fleet.md § Cohort relaunch reconciliation](./fleet.md#cohort-relaunch-reconciliation)).

### Branch deletion and retirement

`remove_marked_worktree` is the one removal sequence, run from the repository root:

1. Read the comparison ref, for the receipt's target.
2. `remove_checkout`: move the process out of the checkout when its cwd is inside it, run `git worktree remove` (with `--force` when forced), tell the language-server registry the checkout is gone (`lsp::registry::stop_checkout`, debug-logged on failure), and fire the [`removed` hook](#lifecycle-hooks).
3. Read the branch tip into `RemovalOutcome::branch_tip`.
4. Delete the branch.

Branch deletion first tries `git branch -d`, and a success is final. A branch already gone counts as deleted. When Git refuses with "not merged", `delete_branch` runs the memo-aware landed proof against the marker's comparison ref. It escalates to `-D` when the proof passes, and otherwise returns `BranchDeletion::KeptUnmerged` so the CLI can say the branch survived. A forced removal skips the proof and deletes with `-D` directly, and `worktree remove --force` prints the saved tip with a restore command. Three paths force: `worktree remove --force`, the `remove` answer to the wrapper's dirty prompt, and a `created` hook rollback.

`worktree remove --force` captures the candidate's canonical spelling before removal, then re-reads the unended runs of every recorded room best-effort after successful removal (`crates/rimz/src/store/workflow_run.rs::unended`, the read the removal's protection makes). A run whose checkout, or a directory one of its open steps holds (`Record::protected_paths`), is the tree or inside it, by the lexical candidate or that saved canonical spelling (the tree is gone), is canceled in process, in its own room, through `crates/rimz/src/launcher/workflow_start.rs::cancel`, the cancel `rimz workflow cancel` runs, agent teardown included, and prints `canceled workflow run <id> · worktree removed`. A run ended meanwhile is skipped, and a late arrival is included. The parent prints the removed receipt before cancellation receipts. A failed cancel names the run, error, and manual cancel command, does not prevent the remaining cancellations, and fails the command without undoing removal. Cancellations still run if session retirement or message archival fails. A failed removal cancels nothing.

After the domain call, the caller runs `retire_removal`, which has three effects. It ends the store sessions bound to that path or branch, archives the worktree channel's messages, and emits the `worktree.removed` signal. Archival runs even when session retirement fails, and both results return in a `#[must_use]` `RemovalRetirement`: the Git removal is already irreversible, and one failure must not hide the other. Callers handle the results differently:

| Caller | On a retirement error |
| --- | --- |
| `worktree remove` | Fail the command |
| Wrapper cleanup | Debug-log both, and debug-log a store that does not open |
| `sweep`, `gc` | Warn on session retirement, report an archival failure per tree |

Attribution resolves lane lifetimes from the checkout at read time (`worktree::lane_lifetimes`). Once the directory is gone, `crates/rimz/src/agents/attribution.rs::LaneLifetimes::admits` drops the tree's sessions from the seat fold behind all six consumers ([attribution.md § Lifetime admission](../agents/attribution.md#lifetime-admission)). The records themselves are untouched.

## Who triggers removal

Four callers reach the removal sequence, besides the `created` hook rollback in `finish_worktree`:

| Caller | Entry | What it does |
| --- | --- | --- |
| `rimz worktree remove <name>` | `crates/rimz/src/cli/worktree.rs::remove_worktree` | Builds the path from the configured directory, assesses it with explicit-removal facts, and removes it through `worktree::remove`. |
| `rimz worktree sweep`, `rimz gc` | `crates/rimz/src/worktree.rs::sweep_owned` | The one sweep implementation (below). |
| The exec wrapper | `cli/agents_cmd/exec.rs` | Reclaims a tree an agent was launched into with `--worktree-path` (below). |
| Supervised retry cleanup | `cli/supervised/run.rs` | Defers wrapper cleanup while retries remain, then calls `crates/rimz/src/cli/worktree.rs::cleanup_worktree` after the run settles. That helper loads machine config and reaches `remove_marked_worktree` through `remove_for_cleanup`, so retry teardown runs the same hooks as wrapper cleanup. |

`sweep_owned` discovers every marked tree in the repository from `git worktree list --porcelain`, assesses each, removes the removable ones, retires their sessions and messages, and runs `git worktree prune` when it removed anything. A per-tree failure is recorded and the sweep continues. `--dry-run` reports the same accounting, bytes included, without acting. `sweep` flows removed names in one block, and `gc` prints each tree with every reason and its holders or branch fate. `gc` skips its worktree area with a reason when the directory is not a repository, no store exists, the agent roster cannot be read, a loop-task source cannot be read (`loop_tasks_unavailable`), any room's workflow runs directory cannot be listed or holds a run record that cannot be read (`workflow_runs_unavailable`), or listing fails. Task and workflow skip text names the unreadable path.

### The exec wrapper

Before launching, `enter_worktree` refuses to start the agent if the marker has vanished since the launch decision, instead of silently running it in the project root. After the agent exits, the shape of the exit decides what happens. [fleet.md § Reclaiming a pane](./fleet.md#reclaiming-a-pane) owns the deliberate-close probe and the end trace.

| Exit shape | Wrapper behavior |
| --- | --- |
| Non-abrupt exit, not a supervised run | Print the relaunch hint and exec a shell in the tree. No cleanup runs, and `sweep` or `gc` reclaims the tree later. |
| Non-abrupt exit of a supervised `-p` run | Run cleanup in the foreground. The dirty prompt is allowed. |
| Signal (SIGHUP, SIGTERM) or tab or pane close, while the mux session still accepts closes | Spawn cleanup detached with `--non-interactive`, null stdio, and its own process group, so it outlives the closing pane. |
| Abrupt exit with the mux session gone, wedged, or resurrected, or with the agent parked for recovery | Skip cleanup. Recovery comes from the sidebar producer's live roster. |

Cleanup runs `rimz worktree cleanup <path>` through `reload::current_reexec_target`: the binary on disk at the wrapper's executable path, which is the replacement when an install swapped the binary while the agent ran. When no re-exec target resolves, or a foreground spawn fails, cleanup runs in-process instead. A failed detached spawn is reported on stderr.

`crates/rimz/src/cli/worktree.rs::cleanup_worktree` runs these steps:

1. Read the marker. No marker is a silent no-op.
2. In non-interactive mode, wait `CLEANUP_SIGNAL_ROSTER_GRACE` (300 ms) so the store roster settles.
3. Resolve the room: `--root`, else the verified room pin in the environment, else the marker's `repo_root`.
4. Gather `for_wrapper_cleanup` protection facts. A loop-task or workflow-run source failure keeps the tree silently.
5. Inspect the tree and act on its first keep reason, as the [assessment](#the-assessment) table gives.

Runtime occupancy, session retirement, and message archival use the room from step 3. Task and workflow pins are read across every room. Git removal always runs against the marker's `repo_root`.

## Invariants worth preserving

- Read the marker before acting. An unmarked checkout is the user's.
- Keep RimZ metadata out of the working tree. The marker belongs in the Git admin directory.
- Prove a landing. Ancestry counts, branch names, and sidebar state are hints, and every uncertain answer keeps the tree.
- Keep refusals in the domain. A command may name the holder, and it may not decide removal safety itself.
- Keep seeding best-effort and non-executing. A launch never fails because a glob missed, and neither seed file may gain the power to run a command without entering the trust hash.
- Hooks are machine config only. A fresh tree with a configured `created` hook stays marked only when the hook succeeded, except after a failed rollback or an interrupted hook ([lifecycle hooks](#lifecycle-hooks)), and reuse never reruns the hook.
- Add marker fields as `#[serde(default)]` options, so an older tree still cleans up after an upgrade.
- Keep the sidebar's marker read on `read_marker_from_checkout_metadata`, off `git rev-parse`.
