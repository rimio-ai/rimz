Launch a persistent agent: a peer in its own context and background tab that the user can watch and talk to. It keeps its context, takes follow-ups until stopped, and sends no report by default (pass `report: true` for an `AGENT_REPORT` when it settles). Use it for work that wants its own worktree, a specialist profile's craft, or a mind that outlives one brief. For a multi-seat team, use `team`.

For one task that reports by default and closes once its turn ends, pass `stay: false` (add `report: false` to drop its report); for an agent that takes follow-ups and closes once it has rested a while after its first turn, pass a duration such as `stay: "10m"`. Give a `schema` when you need a structured answer: the agent is told how to hand it in, and `join` (and any report) return it.

Give a repo-changing agent its own `worktree` (whatever it must see must already be on that base branch); run a review, plan, or question in this checkout.

When `report` says an `AGENT_REPORT` comes, one report lands once every reporting agent you launched has settled; otherwise `join` is the way to its answers. Send follow-ups to `@<handle>`, or `@<handle>#<worktree>` in a worktree. Before a first launch, call `guide` with `rimz-agents/launching`.
