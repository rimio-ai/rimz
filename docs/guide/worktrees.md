# Worktrees

Agents working in parallel need isolation, and Git already ships the primitive: a worktree (`git worktree`) is a second checkout of your repository, in its own directory, on its own branch, sharing the same history. RimZ puts that primitive behind one flag. Add `-w` to any launch and the whole layout (agents, your editor, a shell) opens inside a fresh tree, seeded and ready to work.

```sh
rimz agents claude,codex -w feat-a    # a pair, isolated on their own branch
rimz teams forge -w feat-b            # a whole team, its own worktree
rimz worktree new --from-pr 42        # a tree checked out from a pull request
```

## Why a tree per task

Your repository normally has one working directory with one branch checked out, and every agent you start shares it. Two agents in one checkout overwrite each other's edits, trip each other's builds, and braid two tasks into one diff, with your own uncommitted work sitting in the blast radius.

A worktree gives each line of work its own directory and branch, backed by the same repository. Edits in one tree stay invisible to its siblings until you merge, and you keep as many trees side by side as you have tasks. Point one agent at a bug fix and another at a refactor and let both run. Agents that should collaborate, like a [team](./teams.md), share one tree; nothing touches your main checkout.

Because each tree is a real branch, the natural unit of work is one worktree to one pull request. Launch a team into a tree, let it carry the change from plan to reviewed diff, open a PR from the branch, and reclaim the tree once the PR merges.

## What RimZ adds to `git worktree`

`git worktree` hands you the tree and nothing else. Around it sits a lifecycle you run once per task, several times a day once agents do the work: create the tree, copy in the untracked files it needs (`.env`, local config), point your editor and a shell at the new directory, and tear tree and branch down once the work merges.

Claude Code solves part of this. `claude --worktree` opens the session in a fresh tree, minimal and genuinely useful, but Claude's alone. RimZ gives every agent it drives the same flag and runs the whole lifecycle behind it:

- **The whole layout lands in the tree.** `vim,codex+term` roots your editor, the agent, and a shell in one checkout, and a [team](./teams.md) isolates as a unit. Everyone in the tree works on the same files, so you edit what the agent edits and run its build in the shared shell.
- **The tree opens ready to run.** Two committed manifests seed every new tree with the local files and shared directories a fresh checkout does not carry ([seed the tree](#seed-the-tree)).
- **The tree is addressable.** Its name is also a [channel](./messaging.md#channels) name, so `@coder#feat-a` reaches the coder in that tree. The sidebar groups its agents and shells as one block, including shells in subfolders, once the checkout appears in the cached worktree list.
- **Cleanup proves the work landed.** RimZ reclaims a tree only once its content is verifiably on its base branch, and only a tree it created itself; worktrees from your own workflow keep running beside RimZ's, untouched ([cleanup](#cleanup-once-work-lands)).

The wrapper stays thin: every step is plain Git, a file operation, or your own shell command ([what `-w` does on your machine](#what--w-does-on-your-machine)).

## Open a worktree

`-w` (`--worktree`) puts the whole layout in a RimZ-owned worktree. Pass a name to create or check an existing tree, or a bare `-w` for a generated name like `brisk-harbor`. The layout grammar (`,` `+` `/`) is the same one [Agents](./fleet.md#compose-a-layout) covers; `-w` selects its checkout.

Before putting new agents on an old branch, check what it still holds. An existing tree with no agent occupying it and no work in it (no uncommitted files, and no commits that neither the trunk, nor its upstream, nor the pull request it was checked out from has) is entered with new sessions, so a tree `rimz worktree new` just made, or a pull request's tree at its head, whichever way it was checked out, takes `-w NAME` from a person or an agent alike. A tree holding work refuses with its age, last agent activity, uncommitted count, landed state, and the `--existing` command. `--existing` enters it as it is. Matching live or closed cohorts follow their own [relaunch table](../reference/cli/agents.md#relaunch-into-a-named-worktree). Loop fires skip this check; a team or multi-agent fire that finds its own closed cohort in the tree still meets the closed-cohort rule.

```sh
rimz agents claude,codex -w feat-a            # two agents in one isolated tree
rimz agents planner,coder+reviewer -w feat-b  # a whole layout, its own branch
rimz agents claude -w                         # bare -w: a generated name
rimz agents codex -w feat/login               # branch feat/login, tree feat-login
```

Give the name without the channel's `#`: `-w feat-a` creates the tree `feat-a` and names its channel `#feat-a`. A `#` on the name never helps. Unquoted, your shell eats `#feat-a` as a comment, so RimZ sees a bare `-w` and generates a name; quoted, `-w '#feat-a'` is rejected as an invalid worktree name. If a launch lands in a generated tree you did not ask for, look for a `#` on the name you typed.

A `/` in the name goes into the branch and becomes `-` everywhere else: `-w feat/login` puts branch `feat/login` in a tree called `feat-login`, on channel `#feat-login`.

`rimz worktree new <name>` creates an empty tree, launching nothing into it, for work of your own or a tree you will fill with agents later. [`rimz worktree`](../reference/cli/worktree.md) is the whole verb surface: `new`, `list` (`ls`), `cd`, `path`, `merge`, `remove` (`rm`), `sweep`, and `status`. Use `new --json` when a script needs the path and full base commit rather than a human receipt, and `status --json` when a script needs a checkout's live Git state, forge identity, cached PR, and CI verdict.

To work in the tree yourself, run `rimz worktree cd <name>`. It opens a new shell and prints where you entered and where exiting will return you. It requires a terminal; `rimz worktree path <name>` prints just the absolute path for scripts or your own shell's `cd`.

Already made the tree with `git worktree add`? If it is in the configured worktree directory and belongs to this repository, `rimz agents <spec> -w <name>` and `rimz teams <team> -w <name>` ask whether to enter it. Answer `y` to launch there; Enter or `n` prints `Launch aborted; nothing changed.` RimZ keeps your files and branch as they are, does not mark or seed the tree, and leaves cleanup to you. Confirmation needs a terminal; an unattended launch refuses instead of guessing.

### Start from a pull request

`rimz worktree new --from-pr <number|url>` fetches a pull request's head over your `origin` credentials and checks it out in its own worktree, named `pr-<N>` by default, or names the tree that already serves it; launch into the tree it names with `-w`. Reach for it to address review comments or chase a failing check: the agent works the PR's own branch, and on a forge RimZ can ask, its fixes push straight back to the PR.

When a tree already records the PR, or you started a same-repository PR's branch in a `-w` tree, `--from-pr` names that tree and stops without fetching or moving anything; launch into it with `-w NAME`. A local branch of the PR's name that no tree holds moves forward to the PR head, and one carrying commits the PR lacks refuses ([PR checkout rules](../reference/cli/worktree.md#check-out-a-pull-request)).

```sh
rimz worktree new --from-pr 42                # check out PR 42; prints the tree it names
rimz agents claude -w pr-42                   # review it there, in the tree it named
rimz worktree new review-42 --from-pr 42      # name the tree yourself
rimz agents resume pr-42                      # come back to that tree later
```

The fetch works on any host. RimZ knows each one's PR ref, `refs/pull/<N>/head` on GitHub, Gitea, and Forgejo and `refs/merge-requests/<N>/head` on GitLab, and a PR URL must name the same host and repository as your `origin`.

Whether the tree can push back is the part that varies, because it depends on an authenticated forge CLI that can say who owns the PR's head branch. RimZ asks `gh` when `origin` is on `github.com`, and `gt` when the `origin` hostname contains `gitea`, `forgejo`, or `codeberg`. The CLI reports whether the head branch lives in the origin repository or in a fork, and RimZ configures pushes to whichever it is, so your fixes go straight back to the PR.

Everywhere else you get a review-only checkout: the exact PR head on a local branch, with no push destination configured, and a `review :` line on the create report saying why. That covers GitLab, a self-hosted forge whose hostname carries none of those names, and a host whose CLI is simply not installed. A CLI that is installed but cannot answer, usually because you are not logged in, refuses the checkout instead of quietly downgrading it; log in, or pass `--branch <name>` to ask for review-only on purpose. The full table of checkout shapes and refusals is in [pull request checkouts](../reference/cli/worktree.md#check-out-a-pull-request).

A pull request can come from anyone, and once its code is in a tree, your agents build it and run its tests as you. So before a fork or review-only checkout creates anything, RimZ checks whether the PR's head commit is the tip of a branch on `origin`, which only someone who can push there could have put in place (`git ls-remote --heads origin`, read after the fetch). When it is not, or when the branches of `origin` cannot be read, `rimz worktree new --from-pr` warns that the PR is external and its code is not verified, and asks before it goes on. Answer `y` and you get an ordinary tree, which `rimz worktree list` marks `external`. A script or an agent without a terminal passes `--allow-external` to say yes, and the tree records that the flag said it and which agent ran the command. The prompt, the flag, and the record are in [pull request checkouts](../reference/cli/worktree.md#check-out-a-pull-request), and the threat this answers is in [security](./security.md#pull-requests-from-outside).

### Seed the tree

A tracked checkout alone rarely runs. `git worktree add` checks out tracked files at the base ref and nothing else, so the `.env` an agent needs and the fixture cache its tests read never follow it. Two committed, optional files at the repository root tell RimZ what else every new tree carries:

- **`.worktreeinclude`** lists globs for files to copy in: `.env`, local config, credentials the tests need. `*` stays inside a path component and `**` crosses directories, so `.env*` matches the root only and `**/*.key` recurses.
- **`.worktreelink`** lists directories to symlink-share rather than copy: heavy machine-local data whose contents are intentionally branch-independent, such as downloaded model or fixture caches. Sharing them keeps a new tree cheap instead of duplicating gigabytes. Leave build output directories out of it. A shared one is written by every tree at once, so branches overwrite each other's artifacts; share the compiler's work through a content-addressed cache instead, the way RimZ's own contributors use `sccache` and keep `target/` local ([contributor cache setup](../../CONTRIBUTING.md#fast-local-builds)). To put each tree's own `target/` on another disk, [prepare it with a hook](#prepare-the-tree-with-a-hook).

Both files take one entry per line and ignore blank lines and `#` comments. Because both are committed, every teammate's worktrees seed the same way, and every create reports what it brought in:

```console
$ rimz worktree new feat-a
created feat-a
  path   : ~/code/query-engine-worktrees/feat-a
  branch : feat-a, from main at c175274
  seeded : 2 file(s) from .worktreeinclude
  linked : 1 dir(s) from .worktreelink
  next   : rimz agents <spec> -w feat-a    or    rimz worktree cd feat-a
```

Cover every `.worktreeinclude` path in `.gitignore`. A copied file that Git can see makes the tree permanently dirty, and a dirty tree is one RimZ refuses to reclaim. Linked directories need no such care: RimZ writes each one into the new tree's `.git/info/exclude` as it links it.

Neither file runs a command. Sources are confined to the project root, absolute patterns and patterns reaching out with `..` are skipped, and a pattern that matches nothing prints a warning and is skipped while the launch continues. The exact copy, symlink, and safety rules are in [the worktree internals](../internals/harness/worktrees.md#seeding-worktreeinclude-and-worktreelink).

### Prepare the tree with a hook

Copying files and sharing directories covers static setup. If your build wrapper instead needs a separate artifact directory on another disk for each tree, it needs a command: create that directory and link `target/` to it before any build starts. A worktree hook runs your setup script once for each new tree, whether you create it directly, launch agents or a team into it, or check out a pull request.

Put the commands in your per-machine `~/.rimz/config.toml`:

```toml
[agents.worktree.hooks]
created = "~/bin/rimz-init-target"
removed = "~/bin/rimz-drop-target"
```

Both commands are optional; neither runs by default. The script paths above are yours to supply. For an artifact directory, have the setup script choose a destination unique to the repository and worktree, then create and link it. Ignore `target/` in Git so the hook does not leave every tree dirty. The removal script undoes that setup using the same destination.

If the machine's `config.toml` cannot be read or parsed, `rimz worktree new` and launches using `-w` refuse rather than silently skipping setup. Correct the reported file before retrying; `rimz config get` shows the strict config error. Listing and removing trees remain available with defaults and a warning.

The lifecycle runs in this order:

1. RimZ creates and marks the tree, then finishes the copies and links from the seed files.
2. It runs `created` as `sh -c <command>` with the new tree as its working directory, and waits before opening any launch panes. The command gets no stdin; stdout and stderr are captured, not streamed. A ten-minute timeout kills the hook's process group. A background process must detach stdout and stderr (for example, `command >/dev/null 2>&1 &`); otherwise the hook counts as running until those streams close, and reaching the timeout fails creation and rolls it back.
3. A successful hook lets creation continue. `rimz worktree new` adds `  hook   : worktree.created ran` to its report; launches print nothing extra. Successful hook output is discarded.
4. A nonzero exit, failure to start, or timeout fails creation and attempts to remove the tree and its branch; a local branch that existed before the tree, such as an adopted pull request branch, is kept. The error includes bounded tails of stdout and stderr and the config key to fix. If removal also fails, the error says `rollback failed: <error>` instead of `tree removed`; remove the leftover tree before retrying, since entering an existing tree with or without `--existing` does not rerun the hook. Interrupting RimZ with SIGINT or SIGTERM while `created` runs can also leave a marked tree; remove it before retrying for the same reason.
5. Whenever RimZ successfully removes a tree, it runs `removed` from the repository root, after the directory is gone and before deleting any branch. That includes rollback after a failed `created`, explicit removal, sweep, garbage collection, and automatic cleanup. It uses the same shell, capture, and timeout rules. Failure only logs a warning and removal continues; detached cleanup may have no visible output. A dry-run sweep fires nothing.

A successful setup command adds the hook line:

```console
$ rimz worktree new feat-a
created feat-a
  path   : ~/code/query-engine-worktrees/feat-a
  branch : feat-a, from main at 1946c74
  hook   : worktree.created ran
  next   : rimz agents <spec> -w feat-a    or    rimz worktree cd feat-a
```

A setup command that prints `init-out` to stdout, prints `init-err` to stderr, and exits with status 3 reports:

```console
$ rimz worktree new feat-b
error: worktree.created hook failed: exit status: 3
  stdout:
  init-out
  stderr:
  init-err
  tree removed; fix agents.worktree.hooks.created
```

The same names are also [loop signals](../reference/cli/events.md#reserved-families), separate from hook execution.

Both scripts receive these environment variables, overriding any inherited values with the tree being created or removed:

| Variable | Value |
| --- | --- |
| `RIMZ_HOOK_EVENT` | `worktree.created` or `worktree.removed`. |
| `RIMZ_WORKTREE_NAME` | The dashed tree and channel name, such as `feat-login`. |
| `RIMZ_WORKTREE_PATH` | The tree's path; for `removed`, the directory that just went away. |
| `RIMZ_WORKTREE_BRANCH` | The tree's branch, such as `feat/login`. |
| `RIMZ_WORKTREE_REPO_ROOT` | The repository root the tree was created from. |

Reusing or resuming an existing tree never runs `created`. Trees made before you configured the hook have not run it either: initialize them yourself or remove and recreate them. These commands are machine-local, not part of either seed file or project config ([worktree hook security](./security.md#worktree-hooks)).

## What `-w` does on your machine

`-w feat-a` runs five steps, each plain Git, a file operation, or your configured shell command:

1. **Add the tree.** `git worktree add --no-track -b feat-a ../<repo>-worktrees/feat-a <base>`. The new branch does not track its base. The directory template and the base ref are the two knobs below.
2. **Mark it.** Write `rimz-worktree.json` into the tree's Git admin directory, at `.git/worktrees/feat-a/rimz-worktree.json` under the main repository, recording the name, branch, and the base branch and commit that cleanup later measures against. That file is the whole of RimZ's claim on the tree: the checkout itself stays free of RimZ metadata, and every verb that can delete something reads the marker first and does nothing without it.
3. **Seed it.** Copy the `.worktreeinclude` matches, symlink the `.worktreelink` directories, and register each link in the tree's `.git/info/exclude`.
4. **Prepare it.** Run the optional [`created` hook](#prepare-the-tree-with-a-hook) and wait for success.
5. **Open the layout.** Every pane starts with its working directory in the tree, on a channel named after it.

Two per-machine keys under `[agents.worktree]` in `config.toml` tune the first step:

```sh
rimz config set agents.worktree.dir "../{repo}-worktrees"   # where sibling trees land
rimz config set agents.worktree.base fresh                  # branch from origin/HEAD, not local HEAD
```

Unset, `base` gives a team the remote default branch fetched at launch; non-team launches and `rimz worktree new` keep local `HEAD`, unless the launch passes `--from-trunk`, which takes the team default. Set it to `head`, `fresh`, or any Git ref to choose explicitly. Both keys read the main repository even when you launch from one of its linked worktrees, so `head` means the branch checked out in your main clone, not the one under your cursor, and `dir` puts the new tree beside that clone. `rimz worktree new --base <ref> --branch <name>` overrides the base and the branch name for one tree; the directory always comes from `dir`. Both fields are written up in [configuration → worktrees](./configuration.md#worktrees).

Team launches [fetch trunk before branching](../reference/cli/teams.md#launch-a-team), warning and falling back if the fetch fails. For an explicitly selected local base, the [stale-base warning](../reference/cli/worktree.md#create-a-worktree) tells you when to fast-forward that base or choose `fresh` (`--base origin/main` for a single `worktree new`).

If the repository you are standing in differs from the active room's, RimZ prints both paths and asks before creating anything, and warns that this room will not list, remove, or garbage-collect a tree made under the other root. A non-interactive caller states the choice with `--root <git-root>` instead of answering.

## Cleanup, once work lands

RimZ reclaims a tree only after proving its work landed, so a merged feature cleans itself up and unmerged work is never lost. "Landed" is measured against the base branch the marker recorded, falling back to the trunk once that base has itself merged away, and it recognizes merge, squash, and rebase alike.

What happens when the last agent in a tree exits depends on how it exits, and the three cases differ enough to be worth knowing:

- **The pane closes, or you kill it.** RimZ checks the tree. A clean one whose work has landed and has no remaining holders goes, branch and all, and says so on stderr: `rimz: removed clean worktree <path>`. A dirty or unproven one raises a `Choose (keep/remove/shell) [keep]:` prompt if you are there to answer it, and is kept if you are not. Another agent, pane, armed loop task, team board short of `Done`, or unfinished workflow run keeps the tree without a prompt.
- **An unattended run finishes.** Same check, same outcomes. This is the path a [scripted `-p` run](./scripting.md) or a [scheduled loop turn](./loops.md) takes, and it is why a fleet that works while you sleep does not leave trees behind.
- **You quit the agent normally.** Nothing is reclaimed. The pane prints how to resume or relaunch the agent, then drops to a shell inside the tree so you can commit, push, or look around. `rimz worktree sweep` reclaims the tree once its work lands.

`rimz worktree list` is the status read, and bare `rimz worktree` does the same. `PR` gives the pull request a `--from-pr` tree was checked out from. `STATE` says `landed`, `unlanded`, or `unknown`, appending ` · dirty` for uncommitted changes. The summary counts what is removable and what is occupied. Agent handles are the live holders that sweeping uses, not ended sessions; a pane with no agent reads `pane`, a booked loop task reads `loop task NAME`, a holding team board reads `team NAME`, and an unfinished workflow run reads `workflow run ID`.

```console
$ rimz worktree list
2 worktrees in ~/code/query-engine-worktrees · 1 removable (rimz worktree sweep) · 1 in use

WORKTREE  BRANCH  PR  STATE             HOLDERS
auth      auth    -   unlanded · dirty  @coder#auth
feat-a    feat-a  -   landed            -
```

When you are ready to land local work, `rimz worktree merge auth` names its destination and asks before moving anything. For a local base, the destination is the branch that `list` measures against, including `master` or a stacked feature branch, falling back to the trunk once the base is superseded. With no agent or pane left in the worktree and both checkouts clean, RimZ rebases the work onto that branch and advances it by fast-forward in whichever checkout holds it. A conflict aborts the rebase and leaves the destination unchanged rather than creating a merge commit. The destination must be checked out; a snapshot commit is not a branch you can land on. Scripts use `--yes`; without a terminal and without that flag, RimZ refuses.

For a remote-tracking base such as the `origin/main` recorded by `--base fresh`, RimZ lands on the local branch that tracks it, or the trunk's local branch if none tracks it. With neither, it refuses. The prompt and receipt name that local branch, for example `main`. `list` keeps measuring against `origin/main`, so the tree still reads `unlanded` after a local landing until you push the destination branch.

```console
$ rimz worktree merge auth --yes
landed auth on main
  branch : auth
  head   : f0c10e649367adc7a6a82bbbe07549e5ea1f805b
  the worktree stays at ~/code/query-engine-worktrees/auth; `rimz worktree remove auth` reclaims it
```

Merging leaves the tree in place. `rimz worktree sweep` is the routine that takes it away: it removes every marked tree that is clean, proven landed, and has no holders, reports what it reclaimed and why it kept the rest, and previews with `--dry-run`. `rimz gc` runs the same sweep alongside the other maintenance areas. A sweep never forces, so a tree you are still working in survives it.

A follow-up loop booked in a tree keeps it too, even after the last agent exits. Its holder reads `loop task NAME` in listing and sweep reports. Remove or disable the task to release the tree; a pause keeps it, and its deadline releases it. Fan-out tasks have a narrower hold, listed in the [sweep reference](../reference/cli/worktree.md#sweep-landed-worktrees). You can still explicitly `merge` or `remove` a loop-held tree. If task state cannot be read, sweeping removes no trees and says which source needs repair.

A team's board behind the checkout-root `.rimz/team` link also keeps it after everyone stops, until the board reaches `Done`. Listing, sweeping, and `gc` name `team NAME` under `in use`. A board without a stage or one that cannot be read stays protective; a missing board, a dangling link, or a `.rimz` shared through `.worktreelink` does not. Flip the team to `Done` to release it for automatic cleanup, or explicitly `merge` or `remove` the tree. Subdirectory boards and legacy root boards do not hold the checkout.

```console
$ rimz worktree sweep
sweep — removed 1 · 203 B · 1 kept

kept, uncommitted changes (1)
  feat-a

removed (1) from ~/code/query-engine-worktrees
  auth
```

`rimz worktree remove <name>` reclaims one tree on demand, and refuses twice before it does:

```console
$ rimz worktree remove auth
error: worktree `auth` is in use by @coder#auth; use --force to remove it

$ rimz worktree remove feat-a
removed feat-a
```

The first refusal is for an agent, an open pane, or an unfinished workflow run scoped inside the tree, naming what holds it. A workflow run keeps its tree until it ends, even with no agent there; cancel it with the refusal's `rimz workflow cancel <run-id>` command, or use `--force`. A stale record left by a crashed agent in the same PID namespace does not count, so a crash never leaves you unable to reclaim the tree (a record from another PID namespace whose liveness RimZ cannot check still counts). Once the tree has no holders, uncommitted changes refuse with the file count and a commit-or-stash fix. Unlanded work refuses with the commit count, comparison ref, and `rimz worktree merge NAME` hint; unknown landing asks you to land the work yourself. Sweeping shows every keep reason, grouped under the first; use `sweep --json` or `list --json` for reason ids and full holders.

Removal deletes the branch with the tree when Git considers it merged or RimZ proves its work landed. Otherwise the branch stays and the report adds `branch kept: its work is not proven landed on TARGET`, so the commits are still reachable by name. `--force` skips the refusals and deletes the branch regardless, printing its full tip and a `git branch BRANCH OID` restore command when the tip could be read; when the tree is held it warns first, then removes anyway. After removal it cancels every unfinished workflow run whose checkout lies inside the tree, or that has a step working there, in whichever room started it. Each cancellation gets a receipt naming `worktree removed`. If one fails, removal still stands; the command exits non-zero and prints `rimz workflow cancel <run-id>` to finish it.

`rimz worktree cd auth` opens your user shell rooted in that checkout, for the times you want to look before you decide. Exit the shell to return to the directory where you started.

How RimZ recognizes work that landed through a rebase, a cherry-pick, or a squash is in [the worktree internals](../internals/harness/worktrees.md#the-content-landed-ladder), and every refusal each verb can print is in [the worktree CLI reference](../reference/cli/worktree.md).

## See also

- [Agents](./fleet.md): launch agents by name and compose the layout that lands in the worktree.
- [Teams](./teams.md): a named team is the common unit to isolate on its own branch.
- [Messaging](./messaging.md): a worktree's name is its channel; reach agents there by handle.
- [Worktree CLI reference](../reference/cli/worktree.md): the complete `rimz worktree` and `rimz gc` surface.
- [Worktree internals](../internals/harness/worktrees.md): the ownership marker, file seeding, and the landed-content proof.
