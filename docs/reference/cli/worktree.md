# Worktree CLI

`rimz worktree` creates, lists, enters, lands, removes, and inspects Git checkouts. `new`, `list`, `cd`, `path`, `merge`, `remove`, and `sweep` act only on RimZ-owned worktrees (ordinary `git worktree` checkouts, each on its own branch, that RimZ marks at creation), so a checkout you made with `git worktree add` is never listed, merged, swept, or removed. `status` takes a checkout `PATH` (default `.`) rather than a worktree `NAME` and inspects any Git checkout (main checkout, RimZ-owned worktree, or foreign checkout) from live Git reads and the room's PR cache. A worktree's name is also its [channel](../../guide/messaging.md#channels), and `rimz agents --worktree` launches agents into the same trees ([Channel, worktree, and placement](./agents.md#channel-worktree-and-placement)). Why and when to isolate work this way is the [worktrees guide](../../guide/worktrees.md); the marker, the landed proof, and the protection rules are in [the worktree internals](../../internals/harness/worktrees.md).

```sh
rimz worktree new [NAME] [--base <BASE>] [--branch <BRANCH>] [--json]
rimz worktree new [NAME] --from-pr <PR> [--branch <BRANCH>] [--allow-external] [--json]
rimz worktree list [--json]
rimz worktree cd <NAME>
rimz worktree path <NAME>
rimz worktree merge <NAME> [--yes]
rimz worktree remove <NAME> [--force]
rimz worktree sweep [--dry-run] [--json]
rimz worktree status [PATH] [--branch <BRANCH>] [--json] [--fresh]
```

Every verb except `status` must run inside a Git repository, and elsewhere refuses with `rimz worktree requires a git repository; cd into a repo checkout`. `status` resolves its own `PATH` (default `.`), works from outside a repository when given a checkout path, and refuses a path that is not a Git checkout with `PATH is not a git checkout`. `new`, `remove`, and `sweep` without `--dry-run` also need the repository's room, and without one refuse with ``no room at ROOT: run `rimz start` there, or pass --root <room>``; `status --fresh` also needs a room and without one refuses with ``no room at ROOT: `--fresh` needs a room; run from the checkout's room (or pass --root <path>), or drop `--fresh` ``. `list`, `cd`, `path`, `merge`, and plain `status` work without a room; without one, plain `status` still reports live checkout and forge identity with PR and CI unread and creates no store. When run from a room whose pinned project root contains the checkout's Git top level, `status` uses that pinned room instead of static repository resolution; `--root <PATH>` overrides both. The [global flags](../cli.md#global-flags) apply to every verb.

`list` has alias `ls`; `remove` has alias `rm`. Bare `rimz worktree` runs `list`.

A refusal exits 1 and a usage error exits 2 ([exit codes](../cli.md#exit-codes)). A declined or unanswered prompt prints `nothing changed.` on stderr and exits 0.

## Names and paths

A name is one or more segments of ASCII letters, digits, `_`, or `-`, separated by `/`. Give it without the channel's `#`: `feat-a` names the channel `#feat-a`, and `'#feat-a'` is refused as an invalid worktree name.

| You pass | Directory and channel | Branch |
| --- | --- | --- |
| `feat-a` | `feat-a` | `feat-a` |
| `feat/login` | `feat-login` | `feat/login` |
| `feat-a --branch spike/a` | `feat-a` | `spike/a` |
| nothing | a generated adjective-noun pair, such as `swift-harbor`, with a `-N` suffix when that directory exists | the same |
| nothing, with `--from-pr 42` | The existing tree that records PR 42 or holds its same-repository head branch, otherwise a new `pr-42` | [from the pull request](#check-out-a-pull-request) |

Trees live under the `[agents.worktree] dir` template, `../{repo}-worktrees` by default, where `{repo}` is the repository's directory name and a relative path resolves from the repository root ([configuration](../../guide/configuration.md#worktrees)). `cd`, `path`, `merge`, and `remove` take the same name and resolve it the same way, so `feat/login` and `feat-login` both reach the `feat-login` tree.

For those four verbs, a missing name reports ``no worktree `NAME` in DIR; did you mean `NEAR`? `rimz worktree list` shows the N that exist``. The suggestion appears only for a near match; an empty inventory says `none exist`. An unmarked checkout still refuses as ``worktree `NAME` is not a RimZ-managed worktree at PATH``.

Explicit `--channel` lanes and worktrees share one namespace in a repository room ([`--channel`](./agents.md#channel-worktree-and-placement)).

## Create a worktree

```console
$ rimz worktree new feat-a
created feat-a
  path   : ~/code/query-engine-worktrees/feat-a
  branch : feat-a, from main at bece28e
  seeded : 2 file(s) from .worktreeinclude
  linked : 1 dir(s) from .worktreelink
  next   : rimz agents <spec> -w feat-a    or    rimz worktree cd feat-a
```

`new` runs `git worktree add --no-track -b <branch> <path> <base>`, writes the ownership marker, and seeds the tree from the repository's `.worktreeinclude` and `.worktreelink` files ([seed the tree](../../guide/worktrees.md#seed-the-tree)). The new branch does not track its base. It then runs the optional `created` hook; success adds `  hook   : worktree.created ran` to the report, and failure removes the tree and fails the command ([hook lifecycle and errors](../../guide/worktrees.md#prepare-the-tree-with-a-hook)). It launches nothing into the tree. Any open messages still queued on the channel of that name are archived, and the `worktree.created` [signal](./events.md#reserved-families) fires.

The `branch` line gives the recorded base branch and the base commit's first seven characters, or only the commit when no base branch was recorded. `seeded` and `linked` print only when nonzero.

`new --json` prints one object instead of the report:

| Field | Value |
| --- | --- |
| `name` | The worktree name. |
| `path` | The normalized absolute checkout path. |
| `branch` | The branch created or reused. |
| `base_branch` | The branch or ref the tree was cut from, or `null` when there is none to name, such as a detached `HEAD`. |
| `base_ref` | The full commit the tree was cut from. |
| `reused` | `true` when a [pull request checkout](#check-out-a-pull-request) named an existing tree instead of creating one. |
| `external` | How the checkout of an [external pull request](#check-out-a-pull-request) was confirmed, as `{"confirmed_by", "agent"}`: `confirmed_by` is `prompt` or `flag`, and `agent` is the calling agent's name, else its kind, or `null` when no agent ran the command. `null` on every other tree. |

Warnings stay on stderr. Whether the tree's work has landed is later measured against `base_branch` ([choosing the comparison ref](../../internals/harness/worktrees.md#choosing-the-comparison-ref)).

Seed only paths Git already ignores. A seed Git neither tracks nor ignores lands as an untracked change in every tree it reaches, which is enough for `sweep` to keep that tree with `uncommitted changes` and for `remove` to refuse it. Linked directories need no `.gitignore` entry: `new` adds each one to the exclude file `git rev-parse --git-path info/exclude` names, which for a linked worktree is usually the main checkout's `.git/info/exclude`.

`--base` picks the commit the branch starts from. Without it, `new` uses the `[agents.worktree] base` setting; unset means `head` here.

| `--base` | Branch starts from |
| --- | --- |
| `head` | Your local `HEAD` in the main checkout. |
| `fresh` | The remote-tracking ref of the repository's default branch (`origin/HEAD`, then `main`, then `master`), as last fetched. [`Team launches`](./teams.md#launch-a-team) fetch it first; `new` does not. |
| any other value | That Git ref, such as `main` or `v2.1.0`. |

When the local base branch tracks an upstream and is behind it, creation succeeds with a stderr warning: `warning: base branch main is 4 commits behind origin/main as last fetched; fast-forward main first, or pass --base origin/main` (with the actual branch, upstream, and count; `1 commit` for one). The count uses local upstream refs as last fetched; creation does not fetch. PR checkouts, detached HEADs, bases without an upstream, and failed checks produce no warning.

| Refusal | When |
| --- | --- |
| ``cannot create a worktree: MESSAGE; correct PATH, then retry; `rimz config get` shows the strict error`` | The per-machine `config.toml` cannot be read. |
| ``invalid worktree name `NAME`; ...`` | The name breaks the [name rules](#names-and-paths). |
| `` `root` is the project checkout's lane; pick another worktree name `` | The name is `root`, the project root's own lane. |
| ``channel `NAME` is held by live agents; pick another name, or stop them with `rimz agents stop` `` | Live agents launched with `--channel NAME`, or a team running in place at the project root under that name, hold the name you passed. A worktree named after the project directory is an ordinary name. |
| ``agents.worktree.hooks.EVENT cannot be empty; set a command or remove the key`` | A `created` or `removed` hook is set to a blank command. `remove` and `sweep` refuse the same way. |
| ``worktree `NAME` already exists at PATH`` | The directory exists, marked or not. A launch with `-w NAME` reuses a marked tree instead. |
| `git command failed in ROOT: git rev-parse --verify ...` | `--base` names no commit. |
| ``worktree.created hook failed: REASON`` | The `created` hook exited nonzero or ran past 10 minutes. The message quotes the tail of the hook's stdout and stderr and ends with `tree removed; fix agents.worktree.hooks.created`, or with why the rollback failed. |
| `invalid value '' for '--base <BASE>': base ref cannot be empty` | `--base ''`. This is a usage error and exits 2. |

## Check out a pull request

```sh
rimz worktree new --from-pr 42
rimz worktree new review-42 --from-pr https://github.com/acme/query-engine/pull/42
```

`--from-pr` takes a pull request number or URL and creates a new tree for that pull request, or names the tree that already serves it. A URL must name the same host and repository as `origin`. Review-only and fork checkouts require a fresh tree and fetch the PR ref from `origin` (`refs/pull/<N>/head` on GitHub, Gitea, and Forgejo, `refs/merge-requests/<N>/head` on GitLab); a same-repository checkout fetches the head branch itself. `--from-pr` cannot be combined with `--base`.

What the branch tracks depends on whether RimZ can ask the forge who owns the head. It asks through `gh` when `origin` is on `github.com`, and through `gt` when the `origin` host name contains `gitea`, `forgejo`, or `codeberg`.

| Situation | Checkout | Branch | Pushes |
| --- | --- | --- | --- |
| `--branch` given, or a name containing `/` | Review-only | That branch, at the exact PR head | Not configured |
| `origin` is on another host (GitLab, GitHub Enterprise) or a local path, or its CLI is not installed | Review-only | The worktree name, at the exact PR head | Not configured; the report prints `review : review-only checkout (REASON); ...`, where `REASON` is `origin has no supported forge CLI` or `` `gh` is not installed `` (or `gt`) |
| The CLI reports a head branch in `origin` | Same repository | The PR's head branch | Upstream is `origin/<branch>` |
| The CLI reports a head branch in a fork | Fork | The head branch, or `<owner>/<branch>` when a local branch already has that name | To the fork; the report prints `pushes : <fork-url> refs/heads/<branch>` |

When a fork checkout's local branch name differs from the PR's head branch, the report adds a `push   :` line with the exact command to push back, such as `git push <fork-url> HEAD:<branch>`.

A review-only or fork checkout also checks where the PR head comes from. After fetching it, RimZ lists the branches of `origin` (`git ls-remote --heads origin`), and a head commit that is the tip of none of them makes the PR external. So does a listing that cannot be read, a timeout after 120 seconds included: the warning then reads ``PR #N is external: origin's branches could not be read (REASON), so its head COMMIT from OWNER/REPO was not checked and its code is not verified``. Before creating anything, RimZ then prints ``rimz: warning: PR #N is external: its head COMMIT from OWNER/REPO is on no branch of origin, so its code is not verified`` on stderr, with the commit's first seven characters, and `from OWNER/REPO` on a fork checkout only. At a terminal it asks `Check out PR #N anyway? [y/N]`, and only `y` or `yes` proceeds. `--allow-external` proceeds without asking and adds `  checking it out on --allow-external` under the warning; it needs `--from-pr`. Without a terminal and without the flag, the checkout refuses. A same-repository checkout takes the head branch from `origin` itself and is never external, and naming a tree that already records the PR checks nothing.

An external tree is an ordinary tree once created. Its marker records how the checkout was confirmed and, when an agent ran the command, that agent's name, else its kind. The report adds `  source : external, confirmed at the prompt` or `  source : external, allowed by --allow-external`, followed by ` from @NAME` when an agent ran it, and `list` marks the tree ` · external`.

Every pull request tree records the repository trunk (resolved from `origin/HEAD`, then `main`, then `master`, preferring a local branch over `origin/<branch>`) as its base branch, so `merge` and the landed check compare against the trunk.

A tree that already serves the pull request is named instead of a new one: first a marked tree whose marker records the PR number, found before the forge CLI is asked; then, for a same-repository head, the worktree holding the PR's head branch, including a tree created with `-w` and no recorded PR number, found before any fetch. Either match prints `reused NAME` with only the `path` and `branch` lines, the `source` line when the tree is external, and the `next` line (`reused: true` under `--json`) and stops: RimZ fetches nothing, moves no branch, writes no marker, does not seed the tree or rerun its created hook, and archives no channel messages. NAME and `--branch` do not get past the marker match. While no tree of that name exists, NAME is admitted first, so `root`, or a NAME whose lane live agents hold, is refused before either match. `--branch`, or a name containing `/`, takes the review-only checkout before the forge is asked for the head branch, so a tree holding that branch without a recorded PR number is not found and a new tree is created beside it. To bring that tree to the PR's newest commits, pull in it yourself.

With no tree holding the branch, a same-repository checkout fetches the head branch and creates a fresh tree on it. A local branch of that name moves forward to the PR head when its tip is the head or an ancestor of it; a local branch with commits the PR head lacks refuses before anything is created. The branch's upstream is set to `origin/<branch>`.

| Refusal | When |
| --- | --- |
| ``could not resolve the head branch of PR #N (REASON); install/log in to gh or gt, or pass --branch <name> for a review-only checkout`` | `gh` or `gt` is installed but fails or prints output RimZ cannot read, most often because it is not logged in. There is no automatic review-only fallback in this case. |
| ``local PR branch `BRANCH` conflicts with the remote head (DETAIL); resolve the local branch or pass --branch <name> for a review-only checkout`` | The branch is held by the main checkout or an unmanaged checkout, or the local branch has commits the PR head lacks (`it has commits the PR head lacks; rename or delete it, or check it out yourself`). For a fork, both the bare and the owner-prefixed name are taken. |
| ``worktree `NAME` was created from PR N, not requested PR M; it holds the PR's branch, so launch into it with `rimz agents <spec> -w NAME`, or remove it with `rimz worktree remove NAME` and rerun `rimz worktree new --from-pr M` `` | The tree holding the PR's head branch records another PR number. |
| ``PR URL targets `REPO` but origin is `ORIGIN` `` | The URL names another host or repository. |
| ``could not parse git output: could not fetch PR #N: git remote `origin` is not configured`` | The repository has no `origin` remote. |
| `PR must be a number or a GitHub, Gitea, Forgejo, or GitLab PR URL` | The value is neither a number nor a URL with a `pull`, `pulls`, or `merge_requests` segment. This is a usage error and exits 2. |
| ``PR #N was not checked out; pass --allow-external to check it out anyway`` | The PR is [external](#check-out-a-pull-request), stdin is not a terminal, and `--allow-external` was not given. The warning precedes it on stderr. |
| ``could not fetch PR #N from REMOTE: ...`` | The fetch failed or ran past 120 seconds. Git never prompts for credentials here. |

## List worktrees

```console
$ rimz worktree list
2 worktrees in ~/code/query-engine-worktrees · 1 removable (rimz worktree sweep) · 1 in use

WORKTREE  BRANCH  PR  STATE             HOLDERS
auth      auth    -   unlanded · dirty  @coder#auth
feat-a    feat-a  -   landed            -
```

`list` prints one row per RimZ-owned worktree of the repository, sorted by name. Bare `rimz worktree` does the same. After `N worktrees in DIR`, the summary counts `removable (rimz worktree sweep)` trees, `in use` trees (any holder), and trees `with unlanded work` (unlanded or unknown, and not in use); zero counts are omitted. With none, it prints `no worktrees in DIR`. A tree whose Git status cannot be read lists as `unknown`.

| Column | Value |
| --- | --- |
| `WORKTREE` | The name, which is also the channel. |
| `BRANCH` | The branch checked out now, or `-` on a detached `HEAD`. |
| `PR` | The pull request number the tree's marker records ([`--from-pr`](#check-out-a-pull-request)), or `-`. |
| `STATE` | `landed`, `unlanded`, or `unknown`, with ` · dirty` when `git status` shows any change, untracked files included, then ` · external` on a tree checked out from an [external pull request](#check-out-a-pull-request). |
| `HOLDERS` | Holders using the sweep's occupancy rules, so an agent RimZ cannot prove dead still counts: at most three handles then `+N`, `pane` when open panes hold the tree and no agent does, `loop task NAME` for each holding task, `team NAME` for each holding board, then `workflow run ID` for each unfinished run, or `-`. Ended agents are omitted. |

`--json` prints an array of objects in the same order, `[]` when there are none.

| Field | Value |
| --- | --- |
| `name` | The worktree name. |
| `path` | The absolute checkout path. |
| `branch` | The branch checked out now; `null` on a detached `HEAD`. |
| `base_ref` | The full commit the tree was cut from. |
| `base_branch` | The recorded base branch, or `null` when none was recorded (a detached `HEAD` base, or an older marker). |
| `from_pr` | The pull request number the tree's marker records, or `null` when it records none. |
| `dirty` | `true` when `git status --porcelain` prints any line. |
| `landed` | `true`, `false`, or `null` when unknown. |
| `reasons` | All keep reason ids in precedence order: `in_use`, `uncommitted_changes`, `unlanded`, `unknown`. Empty means removable. |
| `holders` | `agents` (full handles), `panes` (the count of protected panes with no agent), `loop_tasks` (deduplicated task names), `teams` (deduplicated team names), then `workflow_runs` (`{id}` objects, deduplicated by id). Arrays are `[]` when none. |
| `external` | The same object as [`new --json`](#create-a-worktree) prints, or `null`. |

## Open a shell in a worktree

```sh
rimz worktree cd auth
```

`cd` requires terminal stdin and replaces the `rimz` process with your user shell, started in the tree. It first prints `entered PATH in a new shell; exit returns to CWD` on stderr. A command cannot change its parent shell's directory, so exiting that shell returns you to the directory where you ran `cd`. Without a terminal it refuses with ``rimz worktree cd needs a terminal; the tree is at PATH (`rimz worktree path NAME` prints it)``.

## Print a worktree path

```sh
rimz worktree path auth
```

`path` prints the normalized absolute checkout path and nothing else. It needs no terminal and can feed scripts or your shell's `cd`.

## Land a worktree on its base

```console
$ rimz worktree merge auth --yes
landed auth on main
  branch : auth
  head   : 5f0c2a9e1d7b4c3f8a6e2d1b0c9f8e7d6a5b4c3d
  the worktree stays at ~/code/query-engine-worktrees/auth; `rimz worktree remove auth` reclaims it
```

`merge` lands on the recorded base branch while it still resolves and its own commits have not landed on the trunk, otherwise on the trunk. This supports `master` and stacked feature branches. A remote-tracking base such as `origin/main` maps to the local branch whose upstream is that ref, otherwise the trunk's local branch; with neither, landing refuses. The prompt and receipt name the local destination. `list` still measures against the remote-tracking base, so the tree remains `unlanded` until that local branch is pushed.

The target must be a branch checked out somewhere in this repository; a snapshot commit is not a landing target. RimZ rebases the tree's branch onto the target, then advances that branch in its own checkout with `git merge --ff-only`. It never creates a merge commit and has no `--force`. The tree stays in place afterwards; `sweep` or `remove` reclaims it.

Unfinished workflow runs do not block `merge`: it leaves their checkout in place, and a workflow step may land its own work.

Without `--yes`, terminal stdin prompts `land NAME on TARGET? [y/N]`; only `y` or `yes` proceeds. Declining prints `nothing changed.` on stderr and succeeds. Without a terminal it refuses with ``rimz worktree merge needs a terminal to confirm; pass --yes to land `NAME` on `TARGET` without asking``. `--yes` skips confirmation, not the preconditions.

Every precondition is checked before anything moves, in the order of the table. The first two are checked before the prompt, the rest after it. Each refusal begins ``cannot merge worktree `NAME`: ``.

| Refusal | When |
| --- | --- |
| `no branch landing target; land it yourself` | The comparison is not a branch (for example, a snapshot commit), no comparison ref is available, or a remote-tracking base has no local destination. |
| `TARGET must be checked out in a worktree` | No checkout holds the target branch. |
| `it is in use by HOLDERS` | A live agent or an open pane other than your own is in the tree. A stale record from a crashed agent in the same PID namespace does not count; a record from another PID namespace whose liveness RimZ cannot check still counts. Loop tasks, team boards, and workflow runs do not block a merge. |
| `the TARGET checkout has a Git operation in progress` | A rebase, merge, cherry-pick, or revert is under way there. The same refusal names `the worktree checkout`. |
| `the TARGET checkout has local changes; commit or stash them first` | The target checkout is dirty. |
| `its checkout has local changes; commit or stash them first` | The tree is dirty. |
| ``expected branch `BRANCH`, found `OTHER` `` | The tree has switched away from the branch it was created on. `OTHER` is `detached HEAD` on a detached checkout. |
| `rebase onto TARGET failed; no commits were landed on TARGET: ...` | The rebase failed (for example, on a conflict or a `pre-rebase` hook refusal). RimZ aborts any rebase in progress, so neither checkout is left mid-rebase. |
| `the worktree was rebased onto TARGET but now has local changes; TARGET was not updated` | The tree changed during the rebase. |
| `TARGET changed while the worktree was rebasing; rerun the command` | The target moved, changed branch, or became dirty during the rebase. |
| `fast-forwarding TARGET failed: ...` | Git could not advance the target branch. |

## Remove a worktree

```console
$ rimz worktree remove auth
error: worktree `auth` is in use by @coder#auth; use --force to remove it
$ rimz worktree remove feat-a
removed feat-a
```

`remove` runs `git worktree remove` on the tree, stops any shared language server for it, runs the optional [`removed` hook](../../guide/worktrees.md#prepare-the-tree-with-a-hook) (a failing hook does not stop the removal), deletes its branch, ends the store sessions bound to it, archives the channel's queued messages, and fires the `worktree.removed` [signal](./events.md#reserved-families). It refuses first, in this order:

| Refusal | When |
| --- | --- |
| ``worktree `NAME` is in use by HOLDERS; use --force to remove it`` | A live agent or an open pane other than your own holds the tree. `HOLDERS` lists handles, then `an open pane` or `N open panes` for panes with no agent, separated by commas. A stale record from a crashed agent in the same PID namespace does not count; a record from another PID namespace whose liveness RimZ cannot check still counts. Loop tasks and team boards do not block `remove`. |
| ``worktree `NAME` is in use by HOLDERS; cancel with `rimz workflow cancel ID`, or use --force to remove it and cancel its unfinished workflow runs`` | An unfinished workflow run is scoped inside the tree; `HOLDERS` includes `workflow run ID`. Several runs are joined with `and`. |
| ``worktree `NAME` has uncommitted changes (N files); commit or stash them, or pass --force to discard them`` | The tree is dirty. |
| ``worktree `NAME` has N commits not landed on TARGET; run `rimz worktree merge NAME`, or pass --force to delete them`` | The work is unlanded on its comparison ref (`1 commit` and `delete it` for one). |
| ``worktree `NAME` has work RimZ cannot prove landed; land it yourself, or pass --force to delete its branch`` | RimZ cannot prove whether the work landed, or it is unlanded with no commit count to report. |

Without `--force`, the branch is deleted when Git considers it merged or RimZ proves its work landed. Otherwise the branch stays and the report adds `  branch kept: its work is not proven landed on TARGET`.

`--force` skips these checks and removes the tree with `git worktree remove --force`, then deletes the branch with `git branch -D`. When its tip could be read, the receipt prints ``branch deleted: BRANCH was at OID; restore with `git branch BRANCH OID` `` with the full commit id. When the tree was in use, `--force` first prints ``warning: worktree `NAME` is in use by HOLDERS; removing it anyway`` on stderr, with the same `HOLDERS` list as the refusal.

After a successful forced removal, RimZ re-reads unfinished workflow runs across every room and cancels each one whose checkout, or the directory an open step works in under a `workflow` call's `cwd`, lies inside the removed tree, in its own room. Runs that finished during removal are skipped; newly arrived runs are included. The receipt adds `canceled workflow run ID · worktree removed` for each cancellation. No run is canceled if removal fails. If a cancellation fails, stderr prints ``failed to cancel workflow run ID: ERROR; run `rimz workflow cancel ID` to finish it``; other runs are still attempted, the tree stays removed, and the command exits 1 with `could not cancel every workflow run after removing the worktree`.

`remove` also exits 1 if ending the sessions or archiving the messages fails, even though the checkout is already gone. Forced-removal cancellations are attempted even when that retirement fails. A failure to append the message history only warns and leaves the exit code 0 ([write classes](../../internals/store.md#write-classes)).

## Sweep landed worktrees

```console
$ rimz worktree sweep --dry-run
sweep — would remove 1 · 18 MB · 2 kept

kept, in use (1)
  auth  @coder#auth

kept, unlanded work (1)
  spike

would remove (1) from ~/code/query-engine-worktrees
  feat-a

nothing was removed; run `rimz worktree sweep` to remove the 1
```

`sweep` removes every RimZ-owned worktree that is clean, proven landed, and has no pane, agent, armed loop-task holder, team board short of `Done`, or unfinished workflow run, deleting each branch the way `remove` does without `--force`, and then runs `git worktree prune`. It never forces. `--dry-run` prints the same report and removes nothing; in a repository with no RimZ store it prints `sweep — skipped · no RimZ store here` and creates none. A sweep with nothing to remove prints `sweep — nothing to remove · N kept`.

An enabled machine, instance, or granted project task holds its root, its run directory, and any named worktree until removed, disabled, or past its deadline; a paused task still holds them, while a held (ungranted) or disabled project task holds nothing. `--each-worktree` holds only its root. Holders print as `loop task NAME`; they also keep trees during unattended agent-exit cleanup. Explicit `remove` and `merge` ignore loop holders.

A board behind the checkout-root `.rimz/team` link holds the tree until its first `Stage:` line says `Done`. A board with no stage, or one that cannot be read for a reason other than not-found, also holds it. A missing board, a dangling link, a `.rimz` shared through `.worktreelink`, and a legacy root `blackboard.md` hold nothing. Boards in subdirectories are not checked. The holder prints as `team NAME`, or `team unknown` when the run's team cannot be read. It also protects unattended agent-exit cleanup and `gc`; explicit `remove` and `merge` ignore board holders. Release it with `rimz teams flip TEAM#LANE Done "finished"`.

Each removal runs the optional [`removed` hook](../../guide/worktrees.md#prepare-the-tree-with-a-hook) and fires `worktree.removed`, as `remove` does; `--dry-run` runs no hooks and fires nothing.

| `kept` reason | Meaning |
| --- | --- |
| `in use` | An open pane or an agent is in the tree, an armed loop task needs it, its team board is short of `Done` (including an unreadable board or one with no stage), or an active or parked workflow run has its scope inside it. Unlike `remove`, an agent RimZ cannot prove dead still counts. |
| `uncommitted changes` | The tree is dirty. |
| `unlanded work` | The work has not landed. |
| `unknown` | RimZ cannot prove whether the work landed. |

The report groups each kept tree under its first reason, with the groups in the order `in use`, `unlanded work`, `uncommitted changes`, `unknown`. An `in use` row names its holders: up to four handles then `+N`, `N open pane(s)`, `loop task NAME`, `team NAME`, and `workflow run ID`. A row then names each further reason as `also REASON`, with `also dirty` for uncommitted changes, all joined by ` · `. Outside `in use`, a group whose trees each have only that one reason prints just their names, wrapped to the terminal width. The removed names wrap the same way, and the directory prints once.

`--json` prints one object:

| Field | Value |
| --- | --- |
| `dry_run` | `true` for `--dry-run`. |
| `skipped` | `"no_store"` on a dry run in a repository with no RimZ store, with empty arrays; absent otherwise. |
| `removed` | Trees removed, or that would be: `name`, `branch`, `path`, `bytes`, `branch_deleted` (`true`, `false` when the branch was kept, `null` on a dry run), and `archive_error` (string or `null`). |
| `failed` | Trees whose removal failed: `path` and `error`. |
| `kept` | Trees kept: `name`, `path`, `reasons`, and `holders`, with the same ids and holder shape as `list --json`. |

Quitting an agent normally reclaims nothing: the pane prints how to resume or relaunch the agent, then drops to a shell in the tree. Closing the pane, or the end of a supervised `-p` run, checks the tree instead and can remove it ([cleanup](../../guide/worktrees.md#cleanup-once-work-lands)). Otherwise a tree goes away through `sweep`, through `remove`, or through the daily `gc` below, which runs this same sweep.

A tree that fails to remove prints `  failed: PATH — ERROR`, and a failed message archive prints `    message archive failed: ERROR` after the removed names. The sweep continues past both and then exits 1 with `worktree sweep completed with N problem(s)`. If the agent roster, machine loop file, workspace listing, any workspace's instance-task file, any room's workflow runs directory, or the owned-worktree listing cannot be read, `sweep` removes nothing and exits 1, naming the failed source. Listing is best-effort: unreadable task sources contribute no loop holders to `list`, a failed board enumeration contributes no team holders, and unreadable workflow records or directories are skipped while readable runs still hold (the listing itself still requires Git's worktree list).

[`rimz gc`](./maintenance.md#sweep-stale-state) runs the same sweep as one area of its report.

## Inspect checkout status

```sh
rimz worktree status
rimz worktree status ../query-engine-worktrees/feat-a --json
rimz worktree status ../query-engine-worktrees/feat-a --fresh --json
rimz worktree status --branch feat-a --json
rimz worktree status --branch feat-a --fresh --json
```

`status` reports a Git checkout's local state, forge identity, pull request, CI verdict, and cache freshness from live local Git reads joined with the room's cached `pr-state.json`. Without `--fresh`, it never runs `gh` or `gt` and writes nothing to disk (including the landed memo file). Unlike its siblings that take a RimZ worktree `NAME`, `status` takes a checkout directory `PATH` (default `.`) and inspects any Git checkout: the main checkout, a RimZ-owned worktree, or a checkout created with `git worktree add`.

With `--branch <BRANCH>`, `PATH` (default `.`) picks the repository and room with the same checkout and room refusals, and `status` reads branch `BRANCH` from the room cache's branch rows (`branches[repo][BRANCH]` for the checkout's live `origin` repository key, once `repos[repo]` records a successful probe) rather than inspecting the checkout's own branch. A blank `--branch` value is a usage error and exits 2. Without `--fresh`, `--branch` forks no forge CLI and writes nothing.

`--fresh` runs the room's whole-repo PR producer pass before printing the reading, demanding this checkout (and, with `--branch <BRANCH>`, adding `BRANCH` to branch demand under this checkout's path) alongside the room's standing demand and every cached checkout path in `pr-state.json` and forcing this checkout's repository key due even inside its TTL or failure backoff. It waits up to 10 seconds behind an in-flight `pr-state.lock` holder and reuses a peer pass started at or after command start whose cached reading matches this checkout's repository, branch, incarnation, and `HEAD` (and, with `--branch <BRANCH>`, carries a read non-placeholder branch row for `BRANCH`); otherwise it takes the lock and runs its own pass. Either way, status projects the cache produced or reused by that pass directly rather than re-reading `pr-state.json` from disk. A branch row created for an ad-hoc `--branch <BRANCH> --fresh` query outside the room's standing branch demand remains cached until a later producer pass reconciles and prunes undemanded branch rows. If the lock cannot open or does not free within the wait, the command exits 1 naming the lock and retry, without probing or writing. Without a room record, `--fresh` refuses with exit 1 and creates no store. When the checkout has no supported forge (no `origin` or an unsupported host) or a detached `HEAD` outside a rebase, `--fresh` skips the lock and forge CLI, writes nothing, prints the plain reading, and exits 0; `--branch <BRANCH> --fresh` from a detached checkout also skips the probe and prints the cached branch reading. When a probe runs or is reused, the command prints the reading and exits 0 even if the forge probe failed; the failure is reported in `freshness.last_failure`.

Human output prints one themed line separated by ` · `. A checkout read prints the checkout path, branch (or `detached`), and `dirty` when local changes exist; a `--branch` read starts with the branch name alone. Both then print either the read PR (`PR #N STATE` or `no PR`), CI (`CI STATE`, with `(stale)` when the CI commit differs from the compared local or `origin/<BRANCH>` commit, or `no CI`), and an optional `last probe failed (REASON)` note, or `unread (DETAIL)` naming why no reading covers the target.

`--json` prints one object:

| Field | Value |
| --- | --- |
| `checkout` | Present on a checkout read (replaced by `branch` under `--branch`). Live Git state: `path` (canonical Git top level), `branch` (current branch name, including the branch being rebased during a branch rebase, or `null` when detached outside a rebase), `head` (full local `HEAD` commit id, or `null` on an unborn branch), `default_branch` (the [repository trunk](../../internals/harness/worktrees.md#resolving-the-repository-trunk) branch name, or `null` when none resolves), `base` (the [comparison ref](../../internals/harness/worktrees.md#choosing-the-comparison-ref) for a RimZ-owned tree, or the repository trunk ref for a checkout with no marker, or `null` when nothing resolves), `ahead` (commits in `base..HEAD`, or `null` when `base` is `null` or `HEAD` is unborn), `behind` (commits in `HEAD..base`, or `null` when `base` is `null` or `HEAD` is unborn), `owned` (`true` when the checkout carries a RimZ ownership marker), and `dirty` (`true` when `git status --porcelain` prints any line). |
| `branch` | Present on a `--branch <BRANCH>` read in place of `checkout`: the requested branch name. |
| `forge` | Live forge identity derived from the `origin` remote: `kind` (`github` or `gitea`), `host`, `repo` (`owner/name`), and `cli` (`gh` or `gt`). `null` when `origin` is absent or on an unsupported host. Present on a detached `HEAD` and without a room. |
| `forge_missing` | Present only when `forge` is `null`: `no-origin` or `unsupported-host`. |
| `pr` | Cached pull request for the checkout or branch, or `null` when unread or when the probe found no PR: `number`, `url`, `state` (`open`, `closed`, `merged`), `base` (target branch or `null`), `head` (forge head commit id or `null`), `head_branch` (the forge's PR head branch name, or `null` when absent from the cache), `cross_repo` (`true` when the PR's head lives in another repository or a deleted fork, `false` when same-repository, or `null` when absent from the cache), `review` (`draft`, `changes_requested`, `required`, `approved`, `none`, or `null` when unread), `mergeable` (`mergeable`, `conflicting`, or `unknown` unless settled at the PR's current head), `behind_by` (integer or `null`), `auto_merge` (boolean or `null`), `queue` (`{"state": "queued", "at"}`, `{"state": "dequeued", "at", "reason"?, "commit"?}`, or `null`), and `stack` (`below` is a bottom-first array of `{"number", "url"?}` entries down toward the trunk; `above` is a nearest-first array of levels, each inner array holding the open PRs based on the previous level's head in ascending number order, with one entry per linear step and the fork's members as the last level). |
| `ci` | Cached CI verdict matching the sidebar and `rimz watch`, or `null` when unread or none exists: `state` (`pending`, `passing`, `failing`), `sha` (commit the verdict was read at, or `null` when absent from the cache), and `current` (`true` when `sha` equals `checkout.head` on a checkout read, or equals `refs/heads/<BRANCH>`, else `refs/remotes/origin/<BRANCH>`, on a `--branch` read; `false` when the commit differs, `sha` is `null`, or neither ref exists). A merged PR's merge-commit CI is excluded. |
| `freshness` | `state` (`read` or `unread`), `reason` (present only when `unread`: `no-forge`, `no-room`, `detached`, `not-probed`, or `branch-changed`), `read_at` (RFC 3339 UTC timestamp of the last successful probe covering this checkout or branch, or `null` when `unread`), `last_ok_at` (RFC 3339 UTC timestamp of the checkout's repository's last successful probe, or `null` when none is cached, no room exists, or no forge applies), and `last_failure` (`{"at", "reason"}` where `reason` is `cli-missing`, `auth`, or `error`, present while the latest repo probe attempt failed, else `null`; for `gt`, `auth` covers missing or rejected authentication on exit 4 as well as unmapped SSH remotes and usage errors on exit 2). |

When `freshness.state` is `unread`, `pr`, `ci`, and `freshness.read_at` are `null`. On a checkout read, a detached `HEAD` outside a branch rebase reports `detached` when the checkout has a supported forge and a room, a branch switch since the probe reports `branch-changed`, and `not-probed` reports that no successful probe covers the checkout or that a RimZ-owned worktree was recreated since the probe. On a `--branch` read, `not-probed` reports that the repository has no successful probe in `repos[repo]`, that the branch has no row in `branches[repo]`, or that the branch row is an unread placeholder from a failed first lookup.
