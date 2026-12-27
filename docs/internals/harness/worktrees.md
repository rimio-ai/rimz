# RimZ-owned worktrees

> Design rules and cross-module contracts for RimZ-owned Git worktrees ([`worktree.rs`](../../../crates/rimz/src/worktree.rs) and its eight private submodules). [fleet.md](./fleet.md) maps the harness around them, [cli/worktree.md](../../reference/cli/worktree.md) owns the command surface and refusals, and the [worktrees guide](../../guide/worktrees.md) owns the user workflow.

Unintercepted `crates/rimz/src/worktree.rs::WorktreeErr` messages reach users directly, so self-contained refusals carry their remedy in their own text while prompts, confirmations, missing-name suggestions, and holder rendering stay in the CLI layer.

## The one rule: RimZ touches only what it marked

Managed operations on an existing tree start by reading `rimz-worktree.json` (`crates/rimz/src/worktree.rs::WorktreeMarker`), which lives in the worktree's Git admin directory (`.git/worktrees/<git-dir>/rimz-worktree.json`) so the marker stays out of the checkout and needs no `.gitignore` entry. A checkout without that marker belongs to the user: `remove`, `merge`, `sweep`, `gc`, and wrapper cleanup all skip or refuse it, even when its path matches the configured directory template exactly. That one check is what lets RimZ delete directories and branches without endangering a checkout someone made by hand.

Creation writes the marker through `crates/rimz/src/worktree.rs::write_marker`, a temp file renamed into place. One later write exists: `crates/rimz/src/worktree.rs::stamp_loop_fire` records the loop fire a tree was cut under through the same atomic writer and keeps every other field, `version` and `created_at` included. `created_at` therefore marks the birth of the tree's current incarnation for lane [attribution](../agents/attribution.md#lifetime-admission), and a tree removed and recreated under the same name gets a fresh one.

`base_branch`, `from_pr`, `loop_fire`, `external`, and `pr_head` are `#[serde(default)]` options and `WorktreeMarker` takes no `deny_unknown_fields`, so older markers with dropped fields (such as legacy `loop_task`) still deserialize and clean up, and an older binary still reads markers carrying newer fields. A new marker field must follow the same rule.

### Two spellings of a tree's path

A tree's path has two spellings (lexically normalized template and symlink-resolved), and code matching against a tree must know which one it holds. `WorktreeMarker::worktree_path` lexically normalizes the joined `[agents.worktree] dir` template via `crates/rimz/src/worktree.rs::worktree_parent` (carried by managed `LaunchCheckout::cwd`, launch records, cohort reconciliation, and template-based `remove` and `merge`), whereas `crates/rimz/src/worktree.rs::discover_owned` keeps the symlink-resolved path `git worktree list --porcelain` reports and `crates/rimz/src/cli/agents_cmd/exec.rs::cleanup_target_path` canonicalizes the entered path before calling `rimz worktree cleanup`.

Cohort relaunch path matches stay lexical after `crates/rimz/src/utils/path.rs::normalize_path_lexical`. `crates/rimz/src/worktree.rs::ProtectionSet::holders` also compares every pin against the candidate's canonical spelling when canonicalization succeeds, so a resolved pin holds a candidate spelled through a symlinked template. Pins themselves are not canonicalized: an agent's template-spelled record can still miss a Git-spelled sweep candidate. `crates/rimz/src/worktree.rs::verify_linked_worktree` canonicalizes both sides when checking an unmarked checkout.

## Creating a worktree

Ownership begins only when `crates/rimz/src/worktree.rs::write_marker` succeeds inside `crates/rimz/src/worktree.rs::add_worktree` after `git worktree add`, so a failure at that step leaves an ordinary unmanaged Git worktree.

When `crates/rimz/src/worktree.rs::fetch_team_trunk` fetches the remote default branch (for `LaunchBase::Team` with `WorktreeBase::Fresh`, set or defaulted), it fetches the fully qualified refspec `+refs/heads/<default>:refs/remotes/origin/<default>` so local branch names cannot collide with `origin/<default>` (while markers and warnings keep the short `origin/<default>`). When `refs/remotes/origin/HEAD` is absent, it discovers the default branch with `git ls-remote --symref origin HEAD`, fetches it, and points `refs/remotes/origin/HEAD` locally with `git symbolic-ref` instead of `git remote set-head --auto`, avoiding a second network round-trip.

`crates/rimz/src/worktree.rs::StaleBase` travels through `CreatedWorktree` and `LaunchCheckout` rather than the marker because staleness against local upstream refs is a fresh non-PR creation-time enrichment only: a `LaunchBase::Team` cut from the remote trunk skips the check, a remote-trunk fallback to local `HEAD` keeps it, and any Git or parse failure leaves it silent.

### Reusing a tree

While no path exists at the requested name, fresh-name admission refuses `root` (the project checkout's lane, `crates/rimz/src/worktree.rs::admit_fresh_name`) and names live agents hold as a named lane elsewhere (`crates/rimz/src/harness/lanes.rs::admit_worktree_name`). An existing path at the requested name skips both creation and launch admissions so creation can reuse a managed tree on a launch or matching `--from-pr` (and otherwise refuse it). A reused tree is never re-seeded, never runs the `created` hook, and emits no `worktree.created` signal.

[fleet.md § Cohort relaunch reconciliation](./fleet.md#cohort-relaunch-reconciliation) and [cli/agents.md § Relaunch into a named worktree](../../reference/cli/agents.md#relaunch-into-a-named-worktree) own `crates/rimz/src/launcher/worktree_entry.rs::check`, `crates/rimz/src/launcher/worktree_entry.rs::enter_marked`, and the entry table (occupied trees return in `check` and `--existing` returns before `crates/rimz/src/harness/worktree_entry.rs::read`, so neither pays a Git status). `crates/rimz/src/worktree.rs::head_is_published` checks `WorktreeMarker::pr_head` beside `@{upstream}` because a fork or review-only PR tree has no upstream that resolves; a clean tree with an older marker lacking `pr_head` clears the entry check only when landed or when `@{upstream}` contains `HEAD`.

### Which repository a launch uses

Repository selection intentionally differs by command family: `-w` launches resolve from `ResolvedWorkspace::launch_repo_root` (`crates/rimz/src/worktree.rs::resolve_launch_checkout`: the starting directory's main repository, or the room root when outside Git); `crates/rimz/src/cli/worktree.rs::run` (except `status` and `cleanup`) resolves from `.` or `--root` through `WorkspaceResolver::resolve`, ignoring the pane's room pin so those subcommands act on whichever repository the user stands in; `crates/rimz/src/cli/worktree.rs::status_worktree` chooses the caller's pinned room (`WorkspaceResolver::resolve_participant`) when the target checkout's Git top level lies under that room's project root, else static repository resolution (`--root` overrides both); and `crates/rimz/src/cli/gc.rs::run` (outside `--tmp-floor`) resolves through `resolve_participant` (honoring `--root`) so garbage collection acts on the room's pinned project root.

`crates/rimz/src/worktree.rs::resolve_unmanaged_launch_checkout` returns a checkout RimZ does not own without asking anyone, so a caller must have the user confirm before launching into it.

Palette launches carry cross-repository and unmanaged-checkout confirmations, structured `crates/rimz/src/launcher/worktree_entry.rs::EntryRefusal` payloads, `crates/rimz/src/launcher/answer_channel.rs::LaunchReceipt`, and the split barrier (`ChildMessage::Placing`, [Placement](./fleet.md#placement)) over an inherited `AF_UNIX` `SOCK_STREAM` socketpair in `RIMZ_LAUNCH_ANSWERS`. `crates/rimz/src/cli/mod.rs::dispatch` must adopt the descriptor through `crates/rimz/src/cli/launch_interaction.rs::install_answer_channel` before any subcommand spawns a child, re-arming `FD_CLOEXEC` and, when accepted, closing the raw descriptor via `crates/rimz/src/child_process.rs::adopt_inherited_fd_if` (which verifies the descriptor is open before allocating its helper pair so it never aliases it); `crates/rimz/src/child_process.rs::command` removes `RIMZ_LAUNCH_ANSWERS` from every child it builds and `crates/rimz/src/sandbox/relay.rs::build_host_env` strips it. `crates/rimz/src/launcher/answer_channel.rs::AnswerChannel::adopt_from_env` ignores the channel when a hook frame is active (`crates/rimz/src/utils/env.rs::current_frame`, because a frame's environment names another process's descriptors), when `crates/rimz/src/harness/ancestry.rs::CallerIdentity::from_env` sees an agent, when `crates/rimz/src/sandbox/view.rs::is_forwarded` is true, or when the descriptor is not a connected non-listening Unix stream socket above stdio (`> 2`). Over the channel, `LaunchAsk::CrossRepo` omits `--root` advice while sharing prompt text through `crates/rimz/src/launcher/checkout.rs::cross_repo_prompt`, and any EOF, host drop, or unparseable reply declines (exit `4`) or, after `Placing`, fails the placement.

### From a pull request

The checkout strategies, branch rules, and refusals live in [cli/worktree.md § Check out a pull request](../../reference/cli/worktree.md#check-out-a-pull-request); forge CLI invocation and URL normalization live in `crates/rimz/src/forge.rs::ForgeCli::pr_head_args`, `crates/rimz/src/forge.rs::RemoteRepo::origin_url`, and [gt-reference.md](../../externals/forge/gt-reference.md).

`crates/rimz/src/worktree/pr.rs::create_from_pr` scans `discover_owned` for a marker recording the requested PR before asking the forge CLI or fetching (an owned tree whose marker cannot be read fails the scan as it fails `discover_owned`, never as a match), and defers checking `crates/rimz/src/worktree.rs::resolve_fresh_worktree`'s `Result` into `crates/rimz/src/worktree/pr.rs::same_repo_checkout` so an existing branch holder still wins over a taken destination name.

`crates/rimz/src/worktree/pr.rs::fetch_pr_head` fetches review-only and fork PR refs into a per-process temporary ref (`refs/rimz/pr/<N>-<pid>-<nonce>`) removed by a `Drop` guard instead of reading shared `FETCH_HEAD`, so concurrent PR checkouts cannot cross-contaminate.

For review-only and fork checkouts, `crates/rimz/src/worktree/pr.rs::origin_branch_tips` reads `git ls-remote --heads origin` after the fetch and `crates/rimz/src/worktree/pr.rs::external_record` requires an exact tip match. A listing failure, a branch that moved between the two reads, a lagging forge PR ref, and a merged PR whose branch was deleted all read as external so the error fails on the side that warns; a match proves the commit sits on a branch of `origin`, not who wrote it. A same-repository checkout fetches `origin`'s own branch and skips the check. `crates/rimz/src/cli/worktree.rs::new_worktree` handles `WorktreeErr::PrExternal` by confirming and repeating `create_from_pr`, so an external checkout fetches twice.

`crates/rimz/src/worktree/pr.rs::fork_checkout` calls `crates/rimz/src/worktree/pr.rs::add_pr_worktree` before writing `branch.<b>.remote` and `branch.<b>.merge`, so the `created` hook runs before fork push configuration exists.

In `crates/rimz/src/worktree/pr.rs::same_repo_checkout`, a managed tree already holding the PR's branch (and recording no other PR) is returned as reused without fetching or moving its branch, because the holder's tip is the user's to move and can carry work the PR head lacks. With no holder, `same_repo_checkout` re-checks `crates/rimz/src/worktree/pr.rs::branch_worktree` after the fetch and right before `crates/rimz/src/worktree/pr.rs::prepare_local_pr_branch`; this narrows the concurrent-checkout window without closing it, because `git update-ref` does not refuse a checked-out branch.

`crates/rimz/src/worktree/pr.rs::pr_marker_provenance` records the [repository trunk](#resolving-the-repository-trunk) as `base_branch` so the ordinary landed proof reclaims a PR tree whether the PR merged, squashed, or rebased.

### Seeding: `.worktreeinclude` and `.worktreelink`

Both optional files are read from the main checkout at creation, ignoring blank lines and `#` comments, with a missing file a silent no-op:

- `.worktreeinclude` (`crates/rimz/src/worktree/include.rs::copy_includes`) copies each matched path to the same repo-relative path (`*` stays within one path component, `**` crosses directories, a leading `*` matches dotfiles, matching is case-sensitive, and a matched directory copies recursively). Matches at or under `.git`, or that are, contain, or lie inside the new worktree, skip silently. Any matched or nested symlink is skipped, and every copied file is re-checked against the canonicalized repository root (`within_root`), because `glob`'s `**` descends through symlinked directories and `.worktreeinclude` is outside project trust.
- `.worktreelink` (`crates/rimz/src/worktree/link.rs::link_dirs`) symlinks each relative directory path (trailing `/` trimmed; empty entries skip silently) with an absolute link target under the canonical repository root and, once linked, registers an anchored `/<path>` line via `crates/rimz/src/worktree/exclude.rs::ensure_excluded`. A source must canonicalize to a directory inside the repository root, and an existing destination is never replaced. Because Git usually resolves a linked worktree's effective `info/exclude` to the repository's shared `.git/info/exclude`, a linked directory's pattern also hides that path in the main checkout and in sibling worktrees.

Seeding is best-effort: absolute entries, entries with a `..` component, invalid globs, patterns matching nothing, failed copies, and invalid or failing `.worktreelink` entries log `tracing::warn!` and continue so creation and launches still proceed. Neither file can run a command, which is why both stay outside project trust ([trust.md](./trust.md)).

### Team scratch patterns

`crates/rimz/src/harness/team_notes.rs::register` hands a staged team's scratch excludes to `crates/rimz/src/worktree/exclude.rs::exclude_team_scratch` before panes start ([teams.md § Git excludes](./teams.md#git-excludes)): `/.rimz/team` carries no trailing slash because it names a symlink, and a canonical launch directory below the Git checkout root also adds a root-relative pattern with gitignore metacharacters (`\`, `*`, `?`, `[`, `]`) escaped. Like linked-directory excludes, `exclude_team_scratch` writes to the effective `info/exclude`, so the patterns hide matching untracked names in the main checkout and sibling worktrees. RimZ never removes lines it registered. Excluded files stay invisible to `git status --porcelain`, so a landed tree holding only those entries stays clean and removal deletes checkout-local extras and the link without touching the team's board or notes in room state ([teams.md](./teams.md)).

### Lifecycle hooks

The command, environment, and timeout contract lives in [worktrees guide § Prepare the tree with a hook](../../guide/worktrees.md#prepare-the-tree-with-a-hook).

`crates/rimz/src/config/worktree.rs::WorktreeHooks` lives only in machine config (never project config or project trust). `crates/rimz/src/config/worktree.rs::WorktreeHooks::validate` refuses a blank command at strict config load and again before a tree is created, swept or removed, because commands load machine config leniently.

`crates/rimz/src/worktree/hooks.rs::run_hook` has only two fire sites: `crates/rimz/src/worktree.rs::add_worktree` (`created`, in the new tree after seeding) and `crates/rimz/src/worktree.rs::remove_checkout` (`removed`, in the repository root after `git worktree remove` and before branch deletion). A fresh tree with a configured `created` hook stays marked only when the hook succeeded, with two exceptions: a failed rollback (such as a locked tree, pinned by `crates/rimz/src/worktree/tests.rs::failed_created_hook_reports_rollback_failure`) or RimZ being killed during the hook leaves a marked tree with no hook state on the marker. A failed `removed` hook only emits `tracing::warn!` and never changes the removal result, because detached wrapper cleanup has null stdio and garbage collection can run unattended.

The hook events share their names with the `worktree.created` and `worktree.removed` [loop signals](../../reference/cli/events.md#reserved-families), which fire from separate boundaries: `crates/rimz/src/worktree.rs::emit_worktree_created` runs after fresh creation (a launch or shell loop task skips it with a debug log when no store opens), and `crates/rimz/src/worktree.rs::retire_removal` emits `worktree.removed`, so `created` hook rollback and `crates/rimz/src/launcher/checkout.rs::discard_created_tree` emit no `worktree.removed` signal. On a supervised or loop launch, a `created` hook failure happens before the launch batch and run record exist, so no pane or launch row is written, and loop tasks route the error through `crates/rimz/src/cli/loop_cmd/run.rs::record_task_error` to `TaskFire::finish_error`.

## Status: dirty and landed

`crates/rimz/src/worktree.rs::status` proves landing rather than assuming it: `content_landed` returns `Landed`, `Unlanded`, or `Unknown`, and anything short of `Landed` keeps the tree.

### Resolving the repository trunk

`crates/rimz/src/worktree.rs::resolve_trunk_with` is the local-only trunk rule: candidate branch names are the branch `refs/remotes/origin/HEAD` points at (under `refs/remotes/origin/`), then `main`, then `master`, without repeats; for each name, `refs/heads/<name>` wins over `refs/remotes/origin/<name>`, and an `origin/HEAD` target falls through only when neither resolves. Lookups require exact refs and never use Git revision DWIM, so a same-named tag cannot resolve as trunk. Printed and persisted surfaces keep `ResolvedTrunk::short_ref`.

The sidebar's ref readers (`crates/rimz/src/sidebar/refresh/git_refs.rs`) apply the same `resolve_trunk_with` in process over loose refs and `packed-refs` on the files backend (avoiding a `git` fork) and over `git for-each-ref` plus `git symbolic-ref` (when `refs/remotes/origin/HEAD` is absent from `git for-each-ref`) on a reftable backend (`crates/rimz/src/sidebar/refresh/git_refs.rs::resolve_reftable_trunk`), falling back to `crates/rimz/src/worktree.rs::resolve_trunk_bounded` under `crates/rimz/src/sidebar/refresh/mod.rs::GIT_COMMAND_TIMEOUT` only when `git_refs::resolve` declines in diff-stats refresh. A loose ref file holding anything other than an object id (a symbolic-ref branch or a torn write) reads as unresolved and never falls through to `packed-refs`, because Git leaves stale packed entries under it. A timed-out fallback probe is an error distinct from "no trunk", so diff-stats refresh keeps the entry's prior facts ([What the sidebar asks](#what-the-sidebar-asks)).

### Choosing the comparison ref

`crates/rimz/src/worktree.rs::checkout_comparison_ref` owns the comparison-ref rule for marked and unmarked checkouts. For a marked tree, it selects the marker's `base_branch` when it does not name the resolved trunk (which falls through to the trunk's `full_ref`), resolves through `resolve_comparison_git_ref` (qualifying unqualified names under `refs/heads/` then `refs/remotes/` before falling back to the bare name so a same-named tag cannot shadow a branch while an explicit tag base still resolves, keeping `display` as `base_branch`), and is not superseded; else `resolve_trunk`; else `base_ref` when it still resolves to that exact commit. For an unmarked checkout, it returns the resolved trunk or none.

`crates/rimz/src/worktree.rs::base_branch_superseded` marks a base branch superseded once it is not an ancestor of the trunk and is itself content-landed on the trunk. This serves stacked work: a feature cut from another feature branch is measured against that branch while it is a live destination, and against the trunk once it has landed without becoming an ancestor; a base branch that is an ancestor of the trunk stays the comparison. No usable comparison ref means `LandedVerdict::Unknown`.

### The content-landed ladder

`crates/rimz/src/worktree.rs::content_landed` runs an ordered proof ladder so rebased, cherry-picked, squash-landed, and merge-back shapes prove landed without trusting ancestry alone or sidebar state. CLI callers pass no timeout, while the sidebar passes `crates/rimz/src/sidebar/refresh/mod.rs::GIT_COMMAND_TIMEOUT`. Any timed-out Git call in the ladder returns `LandedVerdict::Unknown` immediately and never falls through. Non-timeout failures keep their normal mapping: a tree lookup or `merge-tree` failure (including scratch-directory setup) proves nothing and falls through, while a later `git log` failure, or an unreadable branch-tip tree while unmatched non-merge commits remain, returns `Unknown` so a broken repository keeps its trees.

`crates/rimz/src/worktree.rs::merge_tree_in_bounded` runs `merge-tree --write-tree` against a throwaway `GIT_OBJECT_DIRECTORY` that points at the real store through `info/alternates` rather than `GIT_ALTERNATE_OBJECT_DIRECTORIES`, avoiding unreferenced object accumulation in the repository and avoiding `:` path splitting.

When `--cherry-pick` leaves non-merge residue, the `git log <head>..<comparison>` tip-tree scan carries the squash case: patch residue alone does not mean unlanded after later trunk edits, so finding the branch tip's exact tree in the comparison's exclusive history proves the destination once held the branch's complete final state. That scan is intentionally uncapped because a landing can sit arbitrarily far back, pinned by `crates/rimz/tests/integration/worktree.rs::gc_sweeps_rewritten_worktree_whose_tip_tree_landed`.

`crates/rimz/src/worktree/landed_memo.rs::LandedMemo` shares `<git common dir>/rimz-landed-memo.json` between CLI worktree commands (`LandedMemo::proof`, which computes ahead counts and serves landed status, base-branch supersession, and branch deletion) and sidebar diff-stats passes (`LandedMemo::proof_oids`, which accepts resolved OIDs and a known ahead count). Shallow boundaries and replace refs can change a proof without changing either commit OID, so `LandedMemo::load_with_timeout` disables cache reads and writes whenever the repository is shallow, has any `refs/replace/` ref, or fails or times out an eligibility probe. `LandedVerdict::Unknown` is never cached, and the memo is an acceleration only, never a durable record.

### What the sidebar asks

The sidebar's git-stats refresh (`crates/rimz/src/sidebar/refresh/git_stats.rs::refresh_commit_facts`) uses the same landed proof with different inputs, so its worktree header can disagree with `worktree list` ([sidebar.md § Worktree groups](../sidebar/sidebar.md#worktree-groups)):

- Its landed verdict measures against the [repository trunk](#resolving-the-repository-trunk), never the marker's `base_branch`, and counts zero commits ahead as landed even when dirty. A clean tree with commits ahead uses `LandedMemo::proof_oids`, while non-OID fallback trunk refs bypass the memo and call bounded `content_landed` directly; a timed-out or failed probe publishes no verdict and omits `commit_key` so the next commit-due pass re-probes.
- Its `did_work` marker applies only to trees carrying a marker: `HEAD` equal to `marker.base_ref` is no work; otherwise `crates/rimz/src/worktree.rs::trunk_first_parent_commits` collects the trunk's first-parent chain under `GIT_COMMAND_TIMEOUT` (capped at `LANDED_BASE_SCAN_CAP`, cached per `(common_dir, trunk_sha)` on `GitRefreshState` while the trunk OID holds, or uncached for a non-OID fallback trunk) so a tree that only tracked trunk stays false. When no trunk resolves, a marked tree whose `HEAD` differs from `base_ref` publishes `Some(true)`. A failed or timed-out scan is not stored and publishes no `did_work` verdict.

`crates/rimz/src/worktree.rs::read_marker_from_checkout_metadata` reads markers directly from the checkout's `.git` file so sidebar projection stays off `git rev-parse`, sharing successful parses across threads in `MARKER_PARSES` (revalidated by device, inode, size, and mtime on every call; missing files and errors are never cached). That cache is sound only because every marker writer uses `write_marker`'s temp-then-rename rather than an in-place rewrite; the read-modify-write source, `crates/rimz/src/worktree.rs::read_marker_for_worktree`, stays uncached.

## Landing on the comparison branch

The preconditions, prompts, and refusals live in [cli/worktree.md § Land a worktree on its base](../../reference/cli/worktree.md#land-a-worktree-on-its-base).

When `comparison_ref` is a remote-tracking ref, `crates/rimz/src/worktree.rs::landing_plan` maps it to the local branch whose upstream is that ref (else the trunk's local branch), while status comparison stays remote-tracking so `worktree list` reads `unlanded` until the commits reach that remote-tracking ref.

`crates/rimz/src/worktree.rs::land` rebases onto `refs/heads/<target>` with `-c rebase.updateRefs=false`, `-c advice.mergeConflict=false`, and `--quiet` so stacked refs are not rewritten silently and same-named tags cannot shadow the target branch, aborts best-effort and cleans Git progress rewrites and `hint:` lines from `RebaseFailed` when the rebase fails, rechecks worktree cleanliness and target state before advancing with `git merge --ff-only`, and never creates a merge commit or forces. The tree stays marked afterwards so `sweep` or `gc` reclaims it once the landed proof passes.

## Removing a worktree

### Protection facts

Git state alone cannot make removal safe: a clean, landed tree can still hold an open shell, a booked loop task, a team board short of `Done`, or an unended workflow run. `crates/rimz/src/worktree.rs::ProtectionSet` takes paths only and never reads boards, loop configs, or workflow runs; `crates/rimz/src/cli/worktree_protection.rs` and `crates/rimz/src/launcher/worktree_entry.rs` fix each caller's occupancy, own-pane, and strictness policy.

`crates/rimz/src/worktree.rs::Occupancy` separates unattended from user-directed decisions: unattended reclamation uses `Unproven` so an agent RimZ cannot prove dead still holds its tree, whereas explicit `remove` and `merge` use `ProvenLive` so an `Unknown` record never blocks a person naming one tree. `crates/rimz/src/worktree.rs::protection_set_from_runtime` excludes sidebar chrome (which inherits its view's cwd without working in that tree) and keeps `AgentLiveness::ForeignNamespace` holding its recorded path under both occupancies without a process cwd.

| Caller | Occupancy | Own pane exempt | Loop tasks | Team boards | Workflow runs | Missing facts |
| --- | --- | --- | --- | --- | --- | --- |
| `worktree remove` (`for_explicit_removal`) | `ProvenLive` | Yes | Ignored | Ignored | Best-effort, every room | An unreadable roster, mux, or run source protects nothing. Readable runs still hold. |
| `worktree merge` (`for_merge`) | `ProvenLive` | Yes | Ignored | Ignored | Not gathered | Roster and mux best-effort. Merge leaves the checkout in place and can run inside its own workflow. |
| Wrapper cleanup, `worktree cleanup PATH`, supervised retry (`for_wrapper_cleanup`) | `Unproven` | Yes | Required | Read at PATH | Required, every room | Roster and mux best-effort. A task-source or run-source failure keeps the tree. No tree enumeration. |
| `worktree list` (`for_listing`) | `Unproven` | No | Best-effort | Read at every owned tree | Best-effort, every room | An unreadable roster, mux, task, or run source contributes no holders. Readable runs still hold. |
| `worktree sweep`, `rimz gc` (`for_automatic_gc`) | `Unproven` | No | Required | Read at every owned tree | Required, every room | A roster, task-source, run-source, or owned-tree listing failure fails the gather. `gc` skips its worktree area, and `worktree sweep` exits 1 under its protection-facts context. |

`crates/rimz/src/harness/schedule/catalog.rs::load_worktree_pins` reads machine `loop.toml`, `tasks.json` (`crates/rimz/src/harness/schedule/arming.rs::load`), and every workspace's instance file strictly, plus granted project roots (`crates/rimz/src/trust.rs::granted_roots_with_roots`, skipping unreadable project task files with a debug log). Missing files read as empty (where `ArmState::resolve` defaults machine and instance tasks to live and project tasks to disabled), while any unreadable machine, instance, workspace-listing, or arming source fails the whole pin read because another room's task can pin this room's tree.

`crates/rimz/src/store/workflow_run.rs::unended` scans `owned/workflow-runs/` across every recorded room under the RimZ home because a run can start from another room, ignoring legacy table-format runs. A strict read (`list_strict`) fails the whole gather on any room whose directory cannot be listed or holds an unreadable record; a best-effort read skips unreadable rooms and warns on unreadable records, protecting nothing for those entries.

`crates/rimz/src/harness/scratch.rs::holding_team` treats a `.rimz` that is itself a symlink (shared through `.worktreelink`) as holding nothing, because the board behind it belongs to the checkout it shares; `crates/rimz/src/harness/team_notes.rs::register` enforces the same rule by refusing to register a team there.

Sweeping takes one protection snapshot up front, so a task booked, a board reopened, or a workflow run started during the pass can still lose its tree, the same window an arriving agent has.

### The assessment

Refusal wording, CLI reports, and JSON schemas live in [cli/worktree.md § Remove a worktree](../../reference/cli/worktree.md#remove-a-worktree) and [Sweep landed worktrees](../../reference/cli/worktree.md#sweep-landed-worktrees). Cohort relaunch reconciliation never removes worktrees ([fleet.md § Cohort relaunch reconciliation](./fleet.md#cohort-relaunch-reconciliation)).

Unforced removal (`crates/rimz/src/worktree.rs::remove`, `crates/rimz/src/worktree.rs::sweep_owned`, and `crates/rimz/src/cli/worktree.rs::cleanup_worktree`) shares `crates/rimz/src/worktree.rs::WorktreeState::keep_reasons` (`InUse`, `Dirty`, then `Unlanded` or `Unknown`; empty means removable); a command must not decide removal safety outside `keep_reasons` and `ProtectionSet`, leaving the CLI to render holders, in-use warnings, workflow-cancel remedies, and the wrapper's interactive prompt.

Four paths force removal: `rimz worktree remove --force`, the `remove` choice at the wrapper's dirty prompt, `created` hook rollback in `crates/rimz/src/worktree.rs::add_worktree`, and `crates/rimz/src/launcher/checkout.rs::discard_created_tree`.

`crates/rimz/src/cli/worktree.rs::remove_worktree` captures the candidate's canonical spelling before `worktree remove --force` deletes the directory so `crates/rimz/src/cli/worktree.rs::cancel_removed_workflow_runs` can still match both lexical and canonical paths when it re-reads unended runs across every recorded room and cancels those inside the tree in their own rooms through `crates/rimz/src/launcher/workflow_start.rs::cancel`.

`crates/rimz/src/worktree.rs::retire_removal` returns a `#[must_use]` `RemovalRetirement` holding both session retirement and message archival results and always runs archival even when session retirement fails, because Git removal is already irreversible and one failure must not hide the other. Callers handle retirement errors differently: `remove_worktree` fails the command, `remove_for_cleanup` debug-logs both (and a store that does not open), and `sweep_owned` warns on session retirement while reporting archival failures per tree.

## Who triggers removal

Six paths reach `crates/rimz/src/worktree.rs::remove_checkout`:

| Caller | Entry | Notes |
| --- | --- | --- |
| `rimz worktree remove <name>` | `crates/rimz/src/cli/worktree.rs::remove_worktree` -> `crates/rimz/src/worktree.rs::remove` | Explicit-removal facts, retires sessions and messages. |
| `rimz worktree sweep`, `rimz gc` | `crates/rimz/src/worktree.rs::sweep_owned` | Automatic-gc facts; retires each removed tree and prunes metadata if anything was removed. |
| The exec wrapper | `crates/rimz/src/cli/agents_cmd/exec.rs::cleanup_worktree_via_ondisk` -> `rimz worktree cleanup` | Wrapper-cleanup facts; retires sessions and messages. |
| Supervised retry cleanup | `crates/rimz/src/cli/supervised/run.rs` -> `crates/rimz/src/cli/worktree.rs::cleanup_worktree` | Defers wrapper cleanup while retries remain, then runs `cleanup_worktree` (loading machine config so retry teardown runs the same hooks as wrapper cleanup). |
| `created` hook rollback | `crates/rimz/src/worktree.rs::add_worktree` | Forced removal (`remove_marked_worktree` for a new branch, `remove_checkout` for an adopted existing branch); no retirement, no `worktree.removed` signal. |
| Refused generated-name launch | `crates/rimz/src/launcher/checkout.rs::discard_created_tree` (called from `crates/rimz/src/launcher/supervised.rs::prepare`) | Forced removal when `prepare` refuses or fails after creating a generated-name tree so repeated refusals leak no trees (named trees stay for trust and reuse); no retirement, no `worktree.removed` signal. |

Before launching, `crates/rimz/src/cli/agents_cmd/exec.rs::enter_worktree` refuses to start the agent if the marker has vanished since the launch decision, instead of silently running it in the project root. When the exit calls for cleanup ([fleet.md § Reclaiming a pane](./fleet.md#reclaiming-a-pane) owns the exit-shape rules and deliberate-close probe), `crates/rimz/src/cli/agents_cmd/exec.rs::cleanup_worktree_via_ondisk` runs `rimz worktree cleanup <path>` through `crates/rimz/src/reload.rs::current_reexec_target` so a binary swapped in place while the agent ran executes the replacement cleanup code, falling back in-process when no target resolves or a foreground spawn fails (a failed detached spawn reports on stderr).

In non-interactive mode, `crates/rimz/src/cli/worktree.rs::cleanup_worktree` waits `CLEANUP_SIGNAL_ROSTER_GRACE` so the store roster settles before gathering `for_wrapper_cleanup` protection facts (a loop-task or workflow-run source failure keeps the tree silently). Runtime occupancy, session retirement, and message archival use the room resolved from `--root`, else the verified environment room pin, else `marker.repo_root`; task and workflow pins scan every room; and Git removal always runs against `marker.repo_root`.
