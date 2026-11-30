Launch a configured multi-seat team in its own task-named `worktree` (e.g. `fix-tokens`) for changes planned, built, and reviewed by separate seats. Whatever the team must see must already be on its base branch before launch.

Write `prompt` for the team's leader (who asks the user about open choices): state the goal, files/entry points, constraints, and done criteria; cite plans, PRs, or issues by path or URL and note when they are reference rather than orders.

Tell the user the team, worktree, and brief, then end your turn (runs usually take hours). Send follow-ups to `@<role>#<worktree>`, targeting the leader unless you mean one seat. When `report: true`, `TEAM_REPORT` lands each time the board reaches `Done`; otherwise use `join`. Panes stay open after `Done`: `stop` closes every seat while keeping the checkout when its answer was all the user asked for, or leave it running if the user will keep working with it.
