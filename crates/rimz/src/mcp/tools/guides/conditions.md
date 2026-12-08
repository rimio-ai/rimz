# `when` expressions

- `ci`: `passed`, `failed`, `pending`, `none`
- `pr`: `open`, `merged`, `closed`, `none`
- `pr.queue`: `queued`, `dequeued` (removed from the queue without merging), `armed` (auto-merge on, not yet queued), `none`; GitHub only
- `pr.review`: `draft`, `changes_requested`, `required` (a required review not yet given), `approved`, `none`; GitHub only
- `pr.mergeable`: `mergeable`, `conflicting`, `none`; GitHub only
- `team.stage`: a stage your team defines (case-sensitive), or `Done`
- `window.5h.left`, `window.7d.left`: the remaining percentage (0 to 100) of the usage window of the room's current account for your provider kind, which can differ from the account your own session runs on; compared with `>=`, `<=`, `>`, or `<`, never `=`

Each key but the two `window` keys also takes a branch, as `pr[<branch>]`. The forge keys (`ci`, `pr`, `pr.<field>`) read that branch on the forge and take whatever pull request they find there, so a reused branch name can read an old PR as `merged`; `team.stage[<branch>]` reads the board of the local checkout on that branch. For your own PR, arm from its checkout with bare `pr`.

For a `schedule` booking, `window` terms read the provider of the agent the booking launches; for `workflow` and `shell` bookings, `arguments.cwd` is also where bare keys are read (unlike `agent`, which reads in the booking checkout), so use `pr[<branch>]` or `ci[<branch>]` to watch another checkout's branch.

`none` means the probe found nothing to read: no PR, no CI, an open PR outside the queue, a merged or closed PR for the `pr.<field>` terms, or no review decision. GitHub may report no decision when the base branch requires no review, so `pr.review=approved` may never fire there. A PR in the merge queue still reads `pr=open`, so pair a queue term with it: `pr=open && pr.queue=dequeued`.

A window term fires at the window's reset when it is spent, and at once when enough is left. Use 50 to 80, not 100, which a spend before the check can miss.

`key=a,b` matches either value, and `key!=a,b` matches a known reading outside them. Terms combine with `!`, `&&`, `||`, and parentheses. Each line below is one `watch` call's arguments:

    {"when": "pr[feat-a]=merged && pr[feat-b]=merged", "label": "start the integration"}
    {"when": "pr.review=approved,changes_requested", "label": "merge or answer the review"}
    {"when": "window.5h.left>=60", "label": "start the storage refactor"}

On GitHub, `ci` reads the PR's check rollup when the branch has an open or merged PR, and otherwise the commit's check rollup, falling back to the newest GitHub Actions run of each workflow on the commit only when that rollup is null. A manually dispatched run on a commit that already has a rollup is not counted (a failed dispatch beside a passing PR run reads `passed`), so wait on it with `gh run watch <id> --exit-status` in `shell`.

On Gitea, `pr.queue` always reads `none`, and `pr.review` and `pr.mergeable` stay unknown while the PR is open, so a watch that needs one of them never fires before the PR closes. A manually dispatched Gitea Actions run can also read `none` on servers that post no commit status for `workflow_dispatch`.

For a state no term reads, poll the forge's own CLI in a loop inside `shell`.

The forge terms (`ci`, `pr`, `pr.<field>`) come from the room's forge poll, so a wake can trail the forge by up to five minutes, and a PR already merged when you arm fires only after the next poll.
