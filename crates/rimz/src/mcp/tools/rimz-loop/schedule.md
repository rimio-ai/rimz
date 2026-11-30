Book a future, cron, or condition-triggered `agent`, `team`, `workflow`, or `shell` run in your room and go on at once. Use `watch` to wake yourself instead, and `rimz loop add` for project-wide tasks. Because bookings spend unattended and booked commands run outside your sandbox, book only what the user asked for and state the trigger and target back to them.

`at` fires once (firing late if the room was closed) and removes itself; repeating clocks never replay missed fires. Call `guide` with `conditions` for `when` beyond `ci=passed,failed` or `pr=merged`.

Required `arguments` by `tool`: `agent` (`profile`, `prompt`; no `report`), `team` (`team`, `prompt`, plus top-level `worktree`; no `report`), `workflow` (`name`; no `detach`), `shell` (`command`; pass `on` top-level).

Give file-writing fires a `worktree` (a fire whose checkout is gone fails) and ensure any files named in `arguments.prompt` exist at fire time. Write `arguments.prompt` as a self-contained handoff; on repeating bookings, say when the session ends or set `overlap`, since an idle agent holds the fire live. Each fire reports back to you while you live. Call `guide` with `rimz-loop/managing` to inspect, pause, test-fire, or debug bookings.
